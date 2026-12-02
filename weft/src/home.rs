//! The global weft directory (like ~/.cargo): embedded Python scripts and the
//! converted KiCad library. Currently /tmp/weft; `WEFT_HOME` overrides it.

use crate::parse::Error;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn home() -> PathBuf {
    std::env::var_os("WEFT_HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp/weft"))
}

/// Python scripts embedded in the binary: all KiCad I/O.
const SCRIPTS: &[(&str, &str)] = &[
    ("sexpr.py", include_str!("../py/sexpr.py")),
    ("symlib.py", include_str!("../py/symlib.py")),
    ("netlist.py", include_str!("../py/netlist.py")),
    ("kicad2weft.py", include_str!("../py/kicad2weft.py")),
    ("ir2sch.py", include_str!("../py/ir2sch.py")),
    ("netdiff.py", include_str!("../py/netdiff.py")),
];

fn fnv(bytes: impl Iterator<Item = u8>) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in bytes {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    h
}

fn mkdir(p: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(p).map_err(|e| Error::bare(format!("{}: {e}", p.display())))
}

/// Writes the scripts to WEFT_HOME/py/<fingerprint>/ (once per version).
fn script_dir() -> Result<PathBuf, Error> {
    let h = fnv(SCRIPTS.iter().flat_map(|(n, s)| n.bytes().chain(s.bytes())));
    let dir = home().join("py").join(format!("{h:016x}"));
    if !dir.join(".ok").exists() {
        mkdir(&dir)?;
        for (n, s) in SCRIPTS {
            std::fs::write(dir.join(n), s).map_err(|e| Error::bare(format!("{n}: {e}")))?;
        }
        std::fs::write(dir.join(".ok"), "").ok();
    }
    Ok(dir)
}

/// Runs an embedded script; returns whether it succeeded.
pub fn python(script: &str, args: &[String]) -> Result<bool, Error> {
    let dir = script_dir()?;
    let py = std::env::var("WEFT_PYTHON").unwrap_or_else(|_| "python3".into());
    let status = Command::new(&py)
        .arg("-B")
        .arg(dir.join(script))
        .args(args)
        .status()
        .map_err(|e| Error::bare(format!("cannot run {py}: {e}")))?;
    Ok(status.success())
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
                if p.extension().is_some_and(|x| x == "pretty") {
                    if let Some(s) = p.file_stem() {
                        v.push((s.to_string_lossy().into_owned(), p.clone()));
                    }
                }
            }
        }
    }
    v.sort();
    v
}

const KICAD_SHARE: [&str; 2] = ["/usr/share/kicad", "/usr/local/share/kicad"];

fn stock(sub: &str, ext: &str) -> Vec<String> {
    let mut v = Vec::new();
    for d in KICAD_SHARE {
        if let Ok(rd) = std::fs::read_dir(Path::new(d).join(sub)) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == ext) {
                    if let Some(s) = p.file_stem() {
                        v.push(s.to_string_lossy().into_owned());
                    }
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
        std::fs::write(&file, text).map_err(|e| Error::bare(format!("{}: {e}", file.display())))?;
    }
    Ok(file)
}

/// `use kicad::Lib;` -> WEFT_HOME/kicad/Lib.weft, converted on first use.
pub fn kicad_lib(nick: &str, force: bool) -> Result<PathBuf, Error> {
    let dir = home().join("kicad");
    let file = dir.join(format!("{nick}.weft"));
    if force || !file.exists() {
        mkdir(&dir)?;
        eprintln!("   converting KiCad library `{nick}` -> {}", file.display());
        let ok = python("kicad2weft.py", &["--lib".into(), nick.into(), "-o".into(), file.display().to_string()])?;
        if !ok {
            return Err(Error::bare(format!("converting library `{nick}` failed")));
        }
    }
    Ok(file)
}

/// Project-local library ([libs] in Weft.toml, project sym-lib-table): converted
/// into WEFT_HOME/kicad/local/<path fingerprint>/ and re-converted whenever the
/// .kicad_sym is newer than the conversion.
pub fn local_lib(nick: &str, sym: &Path) -> Result<PathBuf, Error> {
    let abs = sym.canonicalize().map_err(|e| Error::bare(format!("library `{nick}`: {}: {e}", sym.display())))?;
    let h = fnv(abs.to_string_lossy().bytes());
    let dir = home().join("kicad").join("local").join(format!("{h:016x}"));
    let file = dir.join(format!("{nick}.weft"));
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified());
    let stale = match (modified(&file), modified(&abs)) {
        (Ok(out), Ok(src)) => src > out,
        _ => true,
    };
    if stale {
        mkdir(&dir)?;
        eprintln!("   converting local library `{nick}` ({})", abs.display());
        let args = [
            "-s".into(),
            format!("{nick}={}", abs.display()),
            "--lib".into(),
            nick.into(),
            "-o".into(),
            file.display().to_string(),
        ];
        if !python("kicad2weft.py", &args)? {
            return Err(Error::bare(format!("converting local library `{nick}` failed")));
        }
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
