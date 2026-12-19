//! weft — electrical schematics as code, compiled to KiCad.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use weft::compile::{self, Options};
use weft::diag::Error;
use weft::manifest::Project;
use weft::{bom, home, lock, lsp};

const HELP: &str = "\
weft — electrical schematics as code, compiled to KiCad

USAGE
  weft new NAME                    create a project (NAME/Weft.toml, NAME/main.weft)
  weft build [--locked]            build the project: .kicad_sch and .net
  weft build FILE.weft -o OUT.kicad_sch [-s SYMBOLS]... [--top MODULE]
  weft check [FILE.weft] [--locked]
                                   run all checks
  weft bom [-o OUT.csv] [--format generic|jlcpcb]
                                   export the BOM table; a component without a
                                   field [bom] required asks for is an error.
                                   jlcpcb: Comment,Designator,Footprint,LCSC Part #
                                   (the LCSC field), default <name>.jlcpcb.csv
  weft layout [-o OUT] [--format dru|krt] [FILE.weft]
                                   export KiCad DRC rules (.kicad_dru) or
                                   autorouter/floorplan intent (KiCadRoutingTools JSON)
  weft ir [FILE.weft]              print the intermediate representation (JSON)
  weft test                        project tests: netlist equal to a reference schematic
  weft diff A B [--names] [--strict-pins] [--no-footprint]
                                   compare two netlists (A, B: .kicad_sch or .net)
  weft import SCHEMATIC.kicad_sch [-o FILE.weft]
                                   weft parts from the symbols embedded in a schematic
  weft import LIB:SYMBOL... [-s LIB.kicad_sym]... [-o FILE.weft]
  weft lib sync [LIB...]           convert KiCad libraries into the global directory
  weft lib path                    print the global directory
  weft lsp                         language server (stdio), for editors: see editors/

The module compiled is the one called `Root`, in the project's source file
(nothing is guessed: no `Root`, no build; `--top MODULE` picks another one).
A module nothing calls is dead code: check warns.

In source files, `use kicad::Device;` loads a converted KiCad library and
converts it on first use. Project-local libraries come from [libs] in
Weft.toml and from the project's sym-lib-table.
Manufacturing data (footprint, LCSC, MPN, ...) stays out of the source, in the
project's bom.weft: `bom { C0805(10uF) { LCSC = \"C15850\"; } R { ... } }`.
Designators are kept in weft.lock, keyed by what each component connects, so
reordering the source does not renumber anything; delete it to renumber.
Inside a KiCad project, [sheets] in Weft.toml writes modules as sheets for
KiCad to place and annotate (examples/kicad_project_integration).
Global directory: $WEFT_HOME, default /tmp/weft. Requires python3 and kicad-cli.
";

struct Args {
    v: Vec<String>,
}

impl Args {
    fn flag(&mut self, f: &str) -> bool {
        match self.v.iter().position(|a| a == f) {
            Some(i) => {
                self.v.remove(i);
                true
            }
            None => false,
        }
    }
    fn opt(&mut self, f: &str) -> Result<Option<String>, Error> {
        match self.v.iter().position(|a| a == f) {
            Some(i) if i + 1 < self.v.len() => {
                self.v.remove(i);
                Ok(Some(self.v.remove(i)))
            }
            Some(_) => Err(Error::bare(format!("{f} needs an argument"))),
            None => Ok(None),
        }
    }
    fn opts(&mut self, f: &str) -> Result<Vec<String>, Error> {
        let mut out = Vec::new();
        while let Some(v) = self.opt(f)? {
            out.push(v);
        }
        Ok(out)
    }
    fn pos(&mut self) -> Option<String> {
        if self.v.is_empty() { None } else { Some(self.v.remove(0)) }
    }
    fn done(&self) -> Result<(), Error> {
        match self.v.first() {
            Some(a) => Err(Error::bare(format!("unexpected argument `{a}`"))),
            None => Ok(()),
        }
    }
}

fn mkdir(p: &Path) -> Result<(), Error> {
    std::fs::create_dir_all(p).map_err(|e| Error::bare(format!("{}: {e}", p.display())))
}

fn write(p: &Path, s: &str) -> Result<(), Error> {
    std::fs::write(p, s).map_err(|e| Error::bare(format!("{}: {e}", p.display())))
}

struct Build<'a> {
    src: PathBuf,
    top: Option<String>,
    opts: Options,
    symbols: Vec<String>,
    out: PathBuf,
    /// A sheet for a KiCad project ([sheets]): provisional designators.
    sheet: bool,
    /// Verify `weft.lock` is up to date without modifying it.
    locked: bool,
    /// Where the IR goes (target/), so that `out` can live next to a KiCad project.
    work: &'a Path,
}

/// Compiles `file` for the CLI, writing `weft.lock` when configured (or
/// checking it under `--locked`) and printing warnings / lock updates to stderr.
fn compile_and_report(file: &Path, top: Option<&str>, opts: &Options, locked: bool) -> Result<weft::elab::Design, Error> {
    let mut ro = opts.clone();
    if let Some(cfg) = &mut ro.lock {
        cfg.write = false;
    }
    let d = compile::compile(file, top, &ro)?;
    if let Some(cfg) = &opts.lock {
        if locked {
            lock::check_locked(&d, cfg)?;
        } else if lock::write(&d, cfg)? {
            let cwd = std::env::current_dir().unwrap_or_default();
            let rel = cfg.path.strip_prefix(&cwd).unwrap_or(&cfg.path).display();
            for n in &d.lock_notes {
                eprintln!("warning: {rel}: {n}");
            }
            eprintln!("   updated {rel}");
        }
    }
    for w in d.warnings.iter().chain(&d.bom_missing) {
        match &w.loc {
            Some(l) => eprintln!("{l}: warning: {}", w.msg),
            None => eprintln!("warning: {}", w.msg),
        }
    }
    Ok(d)
}

/// .weft -> IR -> .kicad_sch -> .net (+ .kicad_dru when DRC rules are declared)
fn build(b: &Build) -> Result<Option<PathBuf>, Error> {
    let d = compile_and_report(&b.src, b.top.as_deref(), &b.opts, b.locked)?;
    let emit_dru = !b.sheet && d.layout.has_dru_rules();
    let ir = d.to_json();
    mkdir(b.work)?;
    if let Some(d) = b.out.parent().filter(|d| !d.as_os_str().is_empty()) {
        mkdir(d)?;
    }
    let stem = b.out.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let ir_path = b.work.join(format!("{stem}.ir.json"));
    write(&ir_path, &ir)?;
    let mut a = vec![ir_path.display().to_string(), "-o".into(), b.out.display().to_string()];
    for s in &b.symbols {
        a.push("-s".into());
        a.push(s.clone());
    }
    if b.sheet {
        a.push("--sheet".into());
    }
    if !home::python("ir2sch.py", &a)? {
        return Err(Error::bare("schematic generation failed"));
    }
    if b.sheet {
        return Ok(None); // unannotated: a netlist means nothing before KiCad numbers it
    }
    home::export_net(&b.out, &b.work.join(format!("{stem}.net")))?;
    if emit_dru {
        let dru_out = b.out.with_extension("kicad_dru");
        let la = vec![ir_path.display().to_string(), "--format".into(), "dru".into(), "-o".into(), dru_out.display().to_string()];
        if !home::python("ir2layout.py", &la)? {
            return Err(Error::bare("layout rule generation (.kicad_dru) failed"));
        }
        return Ok(Some(dru_out));
    }
    Ok(None)
}

/// .kicad_sch -> .net (exported into `dir`); a .net is returned as is.
fn as_net(p: &Path, dir: &Path) -> Result<PathBuf, Error> {
    match p.extension().and_then(|e| e.to_str()) {
        Some("net") => Ok(p.to_path_buf()),
        Some("kicad_sch") => {
            mkdir(dir)?;
            let stem = p.file_stem().unwrap_or_default().to_string_lossy();
            let out = dir.join(format!("{stem}.ref.net"));
            home::export_net(p, &out)?;
            Ok(out)
        }
        _ => Err(Error::bare(format!("{}: expected a .kicad_sch or a .net", p.display()))),
    }
}

fn netdiff(a: &Path, b: &Path, extra: &[&str]) -> Result<bool, Error> {
    let mut v = vec![a.display().to_string(), b.display().to_string()];
    v.extend(extra.iter().map(|s| s.to_string()));
    home::python("netdiff.py", &v)
}

/// Options for a module of `[sheets]`: no weft.lock, KiCad annotates.
fn sheet_opts(p: &Project) -> Result<Options, Error> {
    // `entries: None`: the compilation of a project already warned about the
    // modules no sheet (and no top) uses.
    Ok(Options { lock: None, ref_base: 0, entries: None, ..project_opts(p, false)? })
}

/// `write`: update weft.lock (build, check) or only read it.
fn project_opts(p: &Project, write: bool) -> Result<Options, Error> {
    let bom = p.bom();
    let lock = lock::Config { path: p.path("weft.lock"), write };
    let entries: Vec<String> = p.sheets().into_iter().map(|(m, _)| m).collect();
    Ok(Options {
        libs: p.libs()?,
        ref_base: p.m.package.ref_base,
        bom: Some(bom),
        lock: Some(lock),
        entries: Some(entries),
        voltage_derating: p.m.erc.voltage_derating,
        layout_hints: p.m.erc.layout_hints,
        ..Default::default()
    })
}

/// The NAME of `weft new`: it names a directory and is written into Weft.toml
/// as is, so it holds nothing that would need escaping or step outside it
/// (letters, digits, `_` and `-`: no quote, no `/`, no `.`).
fn valid_project_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn run(mut args: Args) -> Result<bool, Error> {
    let Some(cmd) = args.pos() else {
        print!("{HELP}");
        return Ok(true);
    };
    match cmd.as_str() {
        "help" | "-h" | "--help" => print!("{HELP}"),

        "new" => {
            let name = args.pos().ok_or_else(|| Error::bare("usage: weft new NAME"))?;
            args.done()?;
            if !valid_project_name(&name) {
                return Err(Error::bare(format!("invalid project name `{name}`: only letters, digits, `_` and `-`")));
            }
            let dir = PathBuf::from(&name);
            if dir.exists() {
                return Err(Error::bare(format!("{name} already exists")));
            }
            mkdir(&dir)?;
            write(
                &dir.join("Weft.toml"),
                &format!(
                    "[package]\nname = \"{name}\"\nsource = \"main.weft\"\n\
                     # Inside a KiCad project, modules written as sheets for KiCad to place\n\
                     # and annotate (then no top is built unless `out` is set).\n\
                     # [sheets]\n\
                     # Buck = \"../{name}.kicad_sch\"\n\n\
                     # Footprints and other manufacturing fields go in bom.weft; `weft bom`\n\
                     # exports the table and fails if a component lacks a required field.\n\
                     # [bom]\n# required = [\"footprint\", \"LCSC\"]\n\n\
                     # [[test]]\n# name = \"matches-reference\"\n# reference = \"reference.kicad_sch\"\n"
                ),
            )?;
            write(
                &dir.join("main.weft"),
                "use kicad::Device::{R, C};\n\n\
                 module Root(VCC, GND) {\n  VCC -- C(100nF) -- GND;\n  VCC -- R(10k) -- mid -- R(10k) -- GND;\n}\n",
            )?;
            println!("created {name}/ (Weft.toml, main.weft)");
        }

        "build" => {
            let out = args.opt("-o")?;
            let top = args.opt("--top")?;
            let syms = args.opts("-s")?;
            let locked = args.flag("--locked");
            match args.pos() {
                Some(src) => {
                    args.done()?;
                    if locked {
                        return Err(Error::bare("`--locked` only applies to a project build (with Weft.toml and weft.lock)"));
                    }
                    let out = PathBuf::from(out.ok_or_else(|| Error::bare("weft build FILE.weft: missing -o OUT.kicad_sch"))?);
                    let work = home::home().join("target").join("standalone");
                    let dru = build(&Build {
                        src: PathBuf::from(src),
                        top,
                        opts: Options::default(),
                        symbols: syms,
                        out: out.clone(),
                        sheet: false,
                        locked: false,
                        work: &work,
                    })?;
                    println!("   wrote {}", out.display());
                    if let Some(dp) = dru {
                        println!("   wrote {}", dp.display());
                    }
                }
                None => {
                    args.done()?;
                    if locked && top.is_some() {
                        return Err(Error::bare("`--locked` cannot be combined with `--top`"));
                    }
                    let p = Project::find()?;
                    let mut symbols = p.symbol_sources()?;
                    symbols.extend(syms);
                    let target = p.target();
                    let built = p.builds_top() || top.is_some() || out.is_some();
                    if locked && !p.builds_top() {
                        return Err(Error::bare("`--locked` requires a project with a Root build (this project uses [sheets] only)"));
                    }
                    if built {
                        let out = out.map(PathBuf::from).unwrap_or_else(|| p.out());
                        let dru = build(&Build {
                            src: p.path(&p.m.package.source),
                            top: top.clone(),
                            // `--top` builds a single submodule: never overwrite
                            // the full project's weft.lock with a partial design.
                            opts: project_opts(&p, top.is_none() && !locked)?,
                            symbols: symbols.clone(),
                            out: out.clone(),
                            sheet: false,
                            locked: locked && top.is_none(),
                            work: &target,
                        })?;
                        println!("   wrote {}", out.display());
                        if let Some(dp) = dru {
                            println!("   wrote {}", dp.display());
                        }
                    }
                    let sheets = if top.is_none() { p.sheets() } else { Vec::new() };
                    // with [sheets] only, the first sheet reports the dead modules
                    let mut report = !built;
                    for (module, file) in &sheets {
                        let mut opts = sheet_opts(&p)?;
                        if std::mem::take(&mut report) {
                            opts.entries = Some(sheets.iter().map(|(m, _)| m.clone()).collect());
                        }
                        build(&Build {
                            src: p.path(&p.m.package.source),
                            top: Some(module.clone()),
                            opts,
                            symbols: symbols.clone(),
                            out: file.clone(),
                            sheet: true,
                            locked: false,
                            work: &target.join("sheets"),
                        })?;
                        println!("   wrote {} (sheet: annotate it in KiCad)", file.display());
                    }
                }
            }
        }

        "check" | "ir" => {
            let top = args.opt("--top")?;
            let locked = cmd == "check" && args.flag("--locked");
            let (src, project, opts) = match args.pos() {
                Some(s) => {
                    if locked {
                        return Err(Error::bare("`--locked` only applies to a project check (with Weft.toml and weft.lock)"));
                    }
                    (PathBuf::from(s), None, Options::default())
                }
                None => {
                    if locked && top.is_some() {
                        return Err(Error::bare("`--locked` cannot be combined with `--top`"));
                    }
                    let p = Project::find()?;
                    if locked && !p.builds_top() {
                        return Err(Error::bare("`--locked` requires a project with a Root build (this project uses [sheets] only)"));
                    }
                    let opts = project_opts(&p, cmd == "check" && top.is_none() && !locked)?;
                    (p.path(&p.m.package.source), Some(p), opts)
                }
            };
            args.done()?;
            let built = project.as_ref().is_none_or(|p| p.builds_top() || top.is_some() || cmd == "ir");
            if built {
                let d = compile_and_report(&src, top.as_deref(), &opts, locked && top.is_none())?;
                if cmd == "ir" {
                    print!("{}", d.to_json());
                    return Ok(true);
                }
            }
            // the modules of [sheets], each on its own
            if top.is_none()
                && let Some(p) = &project
            {
                let sheets: Vec<String> = p.sheets().into_iter().map(|(m, _)| m).collect();
                // with [sheets] only, the first sheet reports the dead modules
                let mut report = !built;
                for module in &sheets {
                    let mut opts = sheet_opts(p)?;
                    if std::mem::take(&mut report) {
                        opts.entries = Some(sheets.clone());
                    }
                    compile_and_report(&src, Some(module), &opts, false)?;
                }
            }
            println!("   ok {}", src.display());
        }

        "layout" => {
            let out = args.opt("-o")?;
            let format = args.opt("--format")?;
            let top = args.opt("--top")?;
            let fmt = match format.as_deref() {
                None | Some("dru") => "dru",
                Some("krt") => "krt",
                Some(f) => return Err(Error::bare(format!("unknown layout format `{f}` (dru, krt)"))),
            };
            let (src, work, default_out, opts) = match args.pos() {
                Some(s) => {
                    let sp = PathBuf::from(&s);
                    let stem = sp.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                    let w = home::home().join("target").join("standalone");
                    let def_out = if fmt == "dru" { w.join(format!("{stem}.kicad_dru")) } else { w.join("krt") };
                    (sp, w, def_out, Options::default())
                }
                None => {
                    let p = Project::find()?;
                    if !p.builds_top() && top.is_none() {
                        return Err(Error::bare(
                            "with [sheets] only, pass `--top MODULE` to export layout rules for a specific sheet module",
                        ));
                    }
                    let opts = project_opts(&p, false)?;
                    let w = p.target();
                    let def_out = if fmt == "dru" { w.join(format!("{}.kicad_dru", p.m.package.name)) } else { w.join("krt") };
                    (p.path(&p.m.package.source), w, def_out, opts)
                }
            };
            args.done()?;
            let d = compile_and_report(&src, top.as_deref(), &opts, false)?;
            mkdir(&work)?;
            let stem = src.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            let ir_path = work.join(format!("{stem}.layout.ir.json"));
            write(&ir_path, &d.to_json())?;
            let out_path = out.map(PathBuf::from).unwrap_or(default_out);
            let la = vec![ir_path.display().to_string(), "--format".into(), fmt.into(), "-o".into(), out_path.display().to_string()];
            if !home::python("ir2layout.py", &la)? {
                return Err(Error::bare("layout export failed"));
            }
            println!("   wrote {}", out_path.display());
        }

        "bom" => {
            let out = args.opt("-o")?;
            let format = args.opt("--format")?;
            args.done()?;
            let jlcpcb = match format.as_deref() {
                None | Some("generic") => false,
                Some("jlcpcb") => true,
                Some(f) => return Err(Error::bare(format!("unknown BOM format `{f}` (generic, jlcpcb)"))),
            };
            let p = Project::find()?;
            if !p.builds_top() {
                return Err(Error::bare(
                    "with [sheets] only, KiCad owns the project: export the BOM from KiCad (`weft check` checks the required fields)",
                ));
            }
            let opts = project_opts(&p, false)?;
            let d = compile_and_report(&p.path(&p.m.package.source), None, &opts, false)?;
            if !d.bom_missing.is_empty() {
                let n = d.bom_missing.len();
                return Err(Error::bare(format!("BOM not exported: {n} group(s) without a required field (see the warnings above)")));
            }
            let out = out
                .map(PathBuf::from)
                .unwrap_or_else(|| if jlcpcb { p.target().join(format!("{}.jlcpcb.csv", p.m.package.name)) } else { p.bom_out() });
            if let Some(d) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
                mkdir(d)?;
            }
            write(&out, &if jlcpcb { bom::table_jlcpcb(&d) } else { bom::table(&d, &p.bom()) })?;
            println!("   wrote {}", out.display());
        }

        "test" => {
            args.done()?;
            let p = Project::find()?;
            if p.m.test.is_empty() {
                println!("no [[test]] in Weft.toml");
                return Ok(true);
            }
            let dir = p.target().join("test");
            let (mut ok, mut ko) = (0, 0);
            for t in &p.m.test {
                println!("test {} ...", t.name);
                let out = dir.join(format!("{}.kicad_sch", t.name));
                let result = project_opts(&p, false)
                    .and_then(|opts| {
                        build(&Build {
                            src: p.path(t.source.as_deref().unwrap_or(&p.m.package.source)),
                            top: None,
                            opts,
                            symbols: p.symbol_sources()?,
                            out: out.clone(),
                            sheet: false,
                            locked: false,
                            work: &dir,
                        })
                    })
                    .and_then(|_| {
                        let reference = as_net(&p.path(&t.reference), &dir)?;
                        let mut extra = Vec::new();
                        if t.names {
                            extra.push("--names");
                        }
                        if t.strict_pins {
                            extra.push("--strict-pins");
                        }
                        if t.strict_lib {
                            extra.push("--strict-lib");
                        }
                        if !t.footprints {
                            extra.push("--no-footprint");
                        }
                        netdiff(&reference, &dir.join(format!("{}.net", t.name)), &extra)
                    });
                match result {
                    Ok(true) => {
                        ok += 1;
                        println!("   ok");
                    }
                    Ok(false) => {
                        ko += 1;
                        println!("   FAILED");
                    }
                    Err(e) => {
                        ko += 1;
                        println!("   FAILED: {e}");
                    }
                }
            }
            println!("{ok} passed, {ko} failed");
            return Ok(ko == 0);
        }

        "diff" => {
            let mut extra = Vec::new();
            for f in ["--names", "--strict-pins", "--strict-lib", "--no-footprint"] {
                if args.flag(f) {
                    extra.push(f);
                }
            }
            let usage = || Error::bare("usage: weft diff A B");
            let a = args.pos().ok_or_else(usage)?;
            let b = args.pos().ok_or_else(usage)?;
            args.done()?;
            let tmp = home::home().join("tmp").join(std::process::id().to_string());
            let r = (|| netdiff(&as_net(Path::new(&a), &tmp.join("a"))?, &as_net(Path::new(&b), &tmp.join("b"))?, &extra))();
            std::fs::remove_dir_all(&tmp).ok();
            return r;
        }

        "import" => {
            let out = args.opt("-o")?;
            let sources = args.opts("-s")?;
            let mut v: Vec<String> = Vec::new();
            let mut symbols = Vec::new();
            while let Some(a) = args.pos() {
                if a.ends_with(".kicad_sch") || a.ends_with(".kicad_sym") {
                    v.push("-s".into());
                    v.push(a);
                } else {
                    symbols.push(a);
                }
            }
            for s in sources {
                v.push("-s".into());
                v.push(s);
            }
            if symbols.is_empty() {
                v.push("--all".into());
            }
            v.extend(symbols);
            if let Some(o) = out {
                v.push("-o".into());
                v.push(o);
            }
            return home::python("kicad2weft.py", &v);
        }

        "lsp" => {
            args.done()?;
            lsp::run()?;
        }

        "lib" => match args.pos().as_deref() {
            Some("path") => println!("{}", home::home().display()),
            Some("sync") => {
                let mut libs: Vec<String> = std::iter::from_fn(|| args.pos()).collect();
                if libs.is_empty() {
                    libs = home::stock_symbol_libs();
                }
                let failed = sync_libs(&libs);
                println!("{} of {} libraries converted into {}", libs.len() - failed, libs.len(), home::home().join("kicad").display());
                return Ok(failed == 0);
            }
            _ => return Err(Error::bare("usage: weft lib sync [LIB...] | weft lib path")),
        },

        other => return Err(Error::bare(format!("unknown command `{other}` (see weft help)"))),
    }
    Ok(true)
}

/// Converts the libraries in parallel (one worker per core, at most one per
/// library) and reports them in input order. Returns the number of failures.
fn sync_libs(libs: &[String]) -> usize {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // Write the embedded scripts once, before the workers start.
    if let Err(e) = home::python_dir() {
        eprintln!("   {e}");
        return libs.len();
    }
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(libs.len());
    let next = AtomicUsize::new(0);
    let results: Vec<Mutex<Option<(bool, String)>>> = libs.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(l) = libs.get(i) else { break };
                    let (r, mut log) = home::kicad_lib_captured(l, true);
                    let ok = r.is_ok();
                    if let Err(e) = r {
                        log.push_str(&format!("   {e}\n"));
                    }
                    *results[i].lock().unwrap() = Some((ok, log));
                }
            });
        }
    });
    let mut failed = 0;
    for r in results {
        let (ok, log) = r.into_inner().unwrap().unwrap_or((false, String::new()));
        eprint!("{log}");
        if !ok {
            failed += 1;
        }
    }
    failed
}

fn main() -> ExitCode {
    let args = Args { v: std::env::args().skip(1).collect() };
    match run(args) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_names() {
        // the name is a directory and goes into Weft.toml as is: only these
        for good in ["proj", "my-proj_1", "A9", "led-driver"] {
            assert!(valid_project_name(good), "{good}");
        }
        for bad in ["", ".", "..", "a\"b", "a/b", "a b", "a.b", "a\\b", "ä"] {
            assert!(!valid_project_name(bad), "{bad:?}");
        }
        // `weft new` refuses a bad name before writing anything (it used to
        // write a Weft.toml that does not parse)
        let e = run(Args { v: vec!["new".into(), "a\"b".into()] }).expect_err("an invalid name is refused");
        assert!(e.to_string().contains("invalid project name"), "{e}");
    }
}
