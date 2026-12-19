//! The global weft directory (like ~/.cargo): embedded Python scripts and the
//! converted KiCad library. Defaults to `/tmp/weft`; `WEFT_HOME` overrides it.

use crate::diag::Error;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::SystemTime;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);
type LocalCache = HashMap<(PathBuf, String, PathBuf), (SystemTime, u64, PathBuf)>;
static LOCAL_LIB_CACHE: OnceLock<Mutex<LocalCache>> = OnceLock::new();
static STOCK_LIB_CACHE: OnceLock<Mutex<HashMap<(PathBuf, String), PathBuf>>> = OnceLock::new();
static HOME_CANON_CACHE: OnceLock<Mutex<Option<(PathBuf, PathBuf)>>> = OnceLock::new();

pub fn home() -> PathBuf {
    std::env::var_os("WEFT_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp/weft"))
}

/// Rejects path separators and traversal components in library nicknames.
pub fn validate_lib_name(nick: &str) -> Result<(), Error> {
    if nick.is_empty() || nick == "." || nick == ".." || nick.contains('/') || nick.contains('\\') || nick.contains('\0') {
        return Err(Error::bare(format!("invalid library name `{nick}`")));
    }
    Ok(())
}

/// Writes `data` to a unique sibling temporary file and atomically renames it
/// onto `path`, optionally marking it read-only first.
pub fn atomic_write(path: &Path, data: &[u8], readonly: bool) -> Result<(), Error> {
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    std::fs::write(&tmp, data).map_err(|e| Error::bare(format!("{}: {e}", path.display())))?;
    if readonly {
        read_only(&tmp);
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(Error::bare(format!("{}: {e}", path.display())));
    }
    Ok(())
}

/// Files under WEFT_HOME (std, converted libraries) are generated: read-only
/// for the session, so their parsed form can be shared between compilations.
pub fn generated(p: &Path) -> bool {
    let raw = home();
    if p.starts_with(&raw) {
        return true;
    }
    let h = {
        let mut cache = HOME_CANON_CACHE.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner());
        match cache.as_ref() {
            Some((r, c)) if *r == raw => Some(c.clone()),
            _ => match raw.canonicalize() {
                Ok(c) => {
                    *cache = Some((raw.clone(), c.clone()));
                    Some(c)
                }
                // Don't poison the cache before WEFT_HOME exists on disk.
                Err(_) => None,
            },
        }
    };
    let Some(h) = h else {
        return false;
    };
    if p.starts_with(&h) {
        return true;
    }
    if p.is_absolute() && h == raw {
        return false;
    }
    p.canonicalize().is_ok_and(|c| c.starts_with(&h))
}

/// Python scripts embedded in the binary: all KiCad I/O.
const SCRIPTS: &[(&str, &str)] = &[
    ("sexpr.py", include_str!("../py/sexpr.py")),
    ("symlib.py", include_str!("../py/symlib.py")),
    ("netlist.py", include_str!("../py/netlist.py")),
    ("kicad2weft.py", include_str!("../py/kicad2weft.py")),
    ("ir2sch.py", include_str!("../py/ir2sch.py")),
    ("ir2layout.py", include_str!("../py/ir2layout.py")),
    ("netdiff.py", include_str!("../py/netdiff.py")),
];

pub(crate) fn fnv(bytes: impl Iterator<Item = u8>) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

fn mkdir(p: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(p).map_err(|e| Error::bare(format!("{}: {e}", p.display())))
}

/// Makes sure the embedded scripts are on disk (call before spawning threads).
pub fn python_dir() -> Result<PathBuf, Error> {
    script_dir()
}

/// Writes the scripts to WEFT_HOME/py/<fingerprint>/ (once per version).
fn script_dir() -> Result<PathBuf, Error> {
    let h = fnv(SCRIPTS.iter().flat_map(|(n, s)| n.bytes().chain(s.bytes())));
    let dir = home().join("py").join(format!("{h:016x}"));
    if !dir.join(".ok").exists() {
        mkdir(&dir)?;
        for (n, s) in SCRIPTS {
            atomic_write(&dir.join(n), s.as_bytes(), false)?;
        }
        atomic_write(&dir.join(".ok"), b"", false).ok();
    }
    Ok(dir)
}

/// Generated files (std, converted libraries) are read-only: go to definition
/// opens them in the editor, and an edit there would silently change what
/// the compiler sees. They are regenerated, never edited.
fn read_only(p: &Path) {
    if let Ok(m) = std::fs::metadata(p) {
        let mut perm = m.permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(p, perm).ok();
    }
}

/// Fingerprint of the converter: a converted library made by another version
/// is stale. Stored next to it as `<Lib>.weft.stamp`.
fn converter_stamp() -> String {
    let conv = ["sexpr.py", "symlib.py", "kicad2weft.py"];
    let h = fnv(SCRIPTS.iter().filter(|(n, _)| conv.contains(n)).flat_map(|(n, s)| n.bytes().chain(s.bytes())));
    format!("{h:016x}")
}

fn stamp_path(file: &Path) -> PathBuf {
    let mut s = file.as_os_str().to_owned();
    s.push(".stamp");
    PathBuf::from(s)
}

fn converted_by_this_version(file: &Path) -> bool {
    std::fs::read_to_string(stamp_path(file)).is_ok_and(|s| s.trim() == converter_stamp())
}

fn mark_converted(file: &Path) {
    read_only(file);
    atomic_write(&stamp_path(file), converter_stamp().as_bytes(), false).ok();
}

fn python_command(script: &str, args: &[String]) -> Result<(Command, String), Error> {
    let dir = script_dir()?;
    let py = std::env::var("WEFT_PYTHON").unwrap_or_else(|_| "python3".into());
    let mut c = Command::new(&py);
    c.arg("-B").arg(dir.join(script)).args(args);
    Ok((c, py))
}

/// Runs an embedded script; returns whether it succeeded.
/// Stdin is always closed so a helper script cannot steal input from a
/// caller such as `weft lsp`.
pub fn python(script: &str, args: &[String]) -> Result<bool, Error> {
    let (mut c, py) = python_command(script, args)?;
    let status = c.stdin(std::process::Stdio::null()).status().map_err(|e| Error::bare(format!("cannot run {py}: {e}")))?;
    Ok(status.success())
}

/// Like `python`, but captures the script's output into `log` instead of
/// letting it interleave with other scripts running at the same time.
fn python_captured(script: &str, args: &[String], log: &mut String) -> Result<bool, Error> {
    let (mut c, py) = python_command(script, args)?;
    let o = c.stdin(std::process::Stdio::null()).output().map_err(|e| Error::bare(format!("cannot run {py}: {e}")))?;
    log.push_str(&String::from_utf8_lossy(&o.stdout));
    log.push_str(&String::from_utf8_lossy(&o.stderr));
    Ok(o.status.success())
}

/// Standard library files embedded in the binary: `use std::<name>::...`.
const STD: &[(&str, &str)] = &[("iface", include_str!("../std/iface.weft"))];

/// Names of the embedded std files.
pub fn std_names() -> Vec<&'static str> {
    STD.iter().map(|(n, _)| *n).collect()
}

/// Stock KiCad symbol libraries (the .kicad_sym file names).
pub fn stock_symbol_libs() -> Vec<String> {
    stock("symbols", "kicad_sym")
}

/// Stock KiCad footprint libraries: (nickname, .pretty directory).
pub fn stock_footprint_libs() -> Vec<(String, PathBuf)> {
    let mut v = Vec::new();
    for d in KICAD_SHARE {
        if let Ok(rd) = std::fs::read_dir(Path::new(d).join("footprints")) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "pretty")
                    && let Some(s) = p.file_stem()
                {
                    v.push((s.to_string_lossy().into_owned(), p.clone()));
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

const KICAD_SHARE: [&str; 2] = ["/usr/share/kicad", "/usr/local/share/kicad"];

fn stock(sub: &str, ext: &str) -> Vec<String> {
    let mut v = Vec::new();
    for d in KICAD_SHARE {
        if let Ok(rd) = std::fs::read_dir(Path::new(d).join(sub)) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == ext)
                    && let Some(s) = p.file_stem()
                {
                    v.push(s.to_string_lossy().into_owned());
                }
            }
        }
    }
    v.sort();
    v.dedup();
    v
}

/// Writes the embedded std file `name` to WEFT_HOME/std/<fingerprint>/ and returns its path.
pub fn std_file(name: &str) -> Result<PathBuf, Error> {
    let Some((_, text)) = STD.iter().find(|(n, _)| *n == name) else {
        let names: Vec<&str> = STD.iter().map(|(n, _)| *n).collect();
        return Err(Error::bare(format!("no `std::{name}`; available: {}", names.join(", "))));
    };
    let h = fnv(STD.iter().flat_map(|(n, s)| n.bytes().chain(s.bytes())));
    let dir = home().join("std").join(format!("{h:016x}"));
    let file = dir.join(format!("{name}.weft"));
    if !file.exists() {
        mkdir(&dir)?;
        atomic_write(&file, text.as_bytes(), true)?;
    }
    Ok(file)
}

/// `use kicad::Lib;` -> WEFT_HOME/kicad/Lib.weft, converted on first use.
pub fn kicad_lib(nick: &str, force: bool) -> Result<PathBuf, Error> {
    let mut log = String::new();
    convert_kicad_lib(nick, force, &mut log)
}

/// Same as `kicad_lib`, but the progress messages and the converter's output
/// are returned (in order) instead of printed, so that several libraries can
/// be converted in parallel and reported one after another. Each library only
/// writes its own files (`<nick>.weft`, its `.stamp` and a temporary file).
pub fn kicad_lib_captured(nick: &str, force: bool) -> (Result<PathBuf, Error>, String) {
    let mut log = String::new();
    let r = convert_kicad_lib(nick, force, &mut log);
    (r, log)
}

fn convert_kicad_lib(nick: &str, force: bool, log: &mut String) -> Result<PathBuf, Error> {
    validate_lib_name(nick)?;
    let root = home();
    if !force {
        let cache = STOCK_LIB_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if let Some(p) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&(root.clone(), nick.to_string())).cloned()
            && p.exists()
        {
            return Ok(p);
        }
    }
    let dir = root.join("kicad");
    let file = dir.join(format!("{nick}.weft"));
    if force || !file.exists() || !converted_by_this_version(&file) {
        mkdir(&dir)?;
        log.push_str(&format!("   converting KiCad library `{nick}` -> {}\n", file.display()));
        let args = ["--lib".into(), nick.into(), "-o".into(), file.display().to_string()];
        // Always capture child stdout/stderr so background library conversions
        // during `weft lsp` or `weft ir` can never write to protocol stdout.
        let mut child_log = String::new();
        let ok = python_captured("kicad2weft.py", &args, &mut child_log)?;
        log.push_str(&child_log);
        if !ok {
            let detail = child_log.trim();
            return Err(Error::bare(if detail.is_empty() {
                format!("converting library `{nick}` failed")
            } else {
                format!("converting library `{nick}` failed: {detail}")
            }));
        }
        mark_converted(&file);
    }
    STOCK_LIB_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert((root, nick.to_string()), file.clone());
    Ok(file)
}

/// Project-local library ([libs] in Weft.toml, project sym-lib-table): converted
/// into WEFT_HOME/kicad/local/<content fingerprint>/. Keyed by content, not by
/// path: copies of a project share one conversion, and an edited .kicad_sym
/// gets a new one.
pub fn local_lib(nick: &str, sym: &Path) -> Result<PathBuf, Error> {
    validate_lib_name(nick)?;
    let abs = sym.canonicalize().map_err(|e| Error::bare(format!("library `{nick}`: {}: {e}", sym.display())))?;
    let root = home();
    let stat = std::fs::metadata(&abs).ok().and_then(|m| m.modified().ok().map(|t| (t, m.len())));
    let cache = LOCAL_LIB_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some((mtime, len)) = stat
        && let Some((cm, cl, out)) =
            cache.lock().unwrap_or_else(|e| e.into_inner()).get(&(root.clone(), nick.to_string(), abs.clone())).cloned()
        && (cm, cl) == (mtime, len)
        && out.exists()
    {
        return Ok(out);
    }
    let bytes = std::fs::read(&abs).map_err(|e| Error::bare(format!("library `{nick}`: {}: {e}", abs.display())))?;
    let h = fnv(nick.bytes().chain(bytes.iter().copied()));
    let dir = root.join("kicad").join("local").join(format!("{h:016x}"));
    let file = dir.join(format!("{nick}.weft"));
    if !file.exists() || !converted_by_this_version(&file) {
        mkdir(&dir)?;
        let args = ["-s".into(), format!("{nick}={}", abs.display()), "--lib".into(), nick.into(), "-o".into(), file.display().to_string()];
        let mut child_log = String::new();
        let ok = python_captured("kicad2weft.py", &args, &mut child_log)?;
        if !ok {
            let detail = child_log.trim();
            return Err(Error::bare(if detail.is_empty() {
                format!("converting local library `{nick}` failed")
            } else {
                format!("converting local library `{nick}` failed: {detail}")
            }));
        }
        mark_converted(&file);
    }
    if let Some((mtime, len)) = stat {
        cache.lock().unwrap_or_else(|e| e.into_inner()).insert((root, nick.to_string(), abs), (mtime, len, file.clone()));
    }
    Ok(file)
}

/// Exports a schematic's netlist with kicad-cli.
pub fn export_net(sch: &Path, out: &Path) -> Result<(), Error> {
    let o = Command::new("kicad-cli")
        .args(["sch", "export", "netlist", "--format", "kicadsexpr", "-o"])
        .arg(out)
        .arg(sch)
        .output()
        .map_err(|e| Error::bare(format!("cannot run kicad-cli: {e}")))?;
    if !o.status.success() {
        return Err(Error::bare(format!(
            "kicad-cli could not export the netlist of {}:\n{}",
            sch.display(),
            String::from_utf8_lossy(&o.stderr)
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_path_traversal_lib_names() {
        assert!(validate_lib_name("Device").is_ok());
        assert!(validate_lib_name("74xx").is_ok());
        assert!(validate_lib_name("PCM_JLCPCB-Resistors").is_ok());
        for bad in ["", ".", "..", "../Device", "a/b", "a\\b", "x\0y"] {
            assert!(validate_lib_name(bad).is_err(), "expected `{bad}` to be rejected");
        }
    }
}
