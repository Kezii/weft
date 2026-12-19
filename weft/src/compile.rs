//! .weft -> IR JSON: loading files and their `use`s, then elaboration.
//!
//! Every file is a namespace. A `use` path names a file (and optionally an item
//! in it):
//!   kicad::<Lib>[::Item]   converted KiCad library (project-local or global)
//!   std::<file>[::Item]    standard library embedded in the binary
//!   a::b[::Item]           a/b.weft next to the main file

use crate::diag::{Error, Loc};
use crate::elab::{self, Import, SourceFile};
use crate::home;
use crate::parse::{self, InterfaceDef, Item, ModuleDef, NetclassDef, PartDef, UseKind, show};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Parsed files under WEFT_HOME (converted libraries, std). They are
/// read-only for the session, so the language server parses each of them
/// once and shares the result between keystrokes: without this, every edit
/// re-parses the converted libraries (over a megabyte for a real project).
///
/// Only successful parses are cached, and a file that changed on disk
/// (mtime and size) is parsed again, so a re-run of the converter is
/// picked up too.
#[derive(Clone, Default)]
pub struct ParseCache(Arc<Mutex<HashMap<PathBuf, Parsed>>>);

struct Parsed {
    modified: SystemTime,
    len: u64,
    items: Arc<Vec<Item>>,
}

impl ParseCache {
    /// Reads and parses a file from disk, reusing the cached parse of a
    /// generated file that did not change. `path` is canonical, `display` the
    /// name to show in errors.
    fn read(&self, path: &Path, display: &str) -> Result<Arc<Vec<Item>>, Error> {
        // the stamp is taken before the read, so a file that changes while it
        // is read is parsed again next time, never cached as it was
        let md = std::fs::metadata(path).ok().filter(|_| home::generated(path));
        let fresh = md.as_ref().and_then(|m| m.modified().ok().map(|t| (t, m.len())));
        if let Some((modified, len)) = fresh
            && let Some(c) = self.0.lock().unwrap_or_else(|e| e.into_inner()).get(path)
            && (c.modified, c.len) == (modified, len)
        {
            return Ok(c.items.clone());
        }
        let src = std::fs::read_to_string(path).map_err(|e| Error::bare(format!("{display}: {e}")))?;
        let items = Arc::new(parse::parse_file(&src, display)?);
        if let Some((modified, len)) = fresh {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(path.to_path_buf(), Parsed { modified, len, items: items.clone() });
        }
        Ok(items)
    }
}

/// Compile options that come from the project.
#[derive(Clone)]
pub struct Options {
    /// Local KiCad libraries: nickname -> .kicad_sym. They win over global
    /// libraries with the same nickname.
    pub libs: BTreeMap<String, PathBuf>,
    /// Designators start at ref_base + 1.
    pub ref_base: usize,
    /// The project's BOM file, applied after elaboration.
    pub bom: Option<crate::bom::Config>,
    /// The project lock file (designators).
    pub lock: Option<crate::lock::Config>,
    /// Text that replaces a file on disk (canonical path): the editor's
    /// unsaved buffers, for the language server.
    pub overlay: HashMap<PathBuf, String>,
    /// Parsed generated files, shared between the compilations of a session:
    /// the language server keeps one across keystrokes.
    pub cache: ParseCache,
    /// The project's other entry points: the modules `[sheets]` writes. Modules
    /// no entry point reaches are dead code, and this is how they are warned:
    /// `None` does not warn (the per-sheet compilations of a project, so that
    /// each dead module is reported once).
    pub entries: Option<Vec<String>>,
    /// Entry targets for multi-target project checks in the language server:
    /// `None` means `Root`, `Some(m)` means a `[sheets]` module.
    pub tops: Vec<Option<String>>,
    /// Passive voltage derating factor from `[erc] voltage_derating` (default 1.0).
    pub voltage_derating: f64,
    /// Missing layout-hint diagnostic level from `[erc] layout_hints` (default `Warn`).
    pub layout_hints: crate::manifest::HintLevel,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            libs: BTreeMap::new(),
            ref_base: 0,
            bom: None,
            lock: None,
            overlay: HashMap::new(),
            cache: ParseCache::default(),
            entries: Some(Vec::new()),
            tops: vec![None],
            voltage_derating: 1.0,
            layout_hints: crate::manifest::HintLevel::Warn,
        }
    }
}

impl Options {
    /// Options adjusted for elaborating one entry target (`None` = `Root`,
    /// `Some(m)` = a `[sheets]` module). Sheets do not use `weft.lock`, and
    /// dead-code warnings are emitted only when `report_dead` is true.
    pub fn for_target(&self, top: Option<&str>, report_dead: bool) -> Options {
        let mut o = self.clone();
        if top.is_some() {
            o.lock = None;
        }
        if !report_dead {
            o.entries = None;
        }
        o
    }
}

struct Loader<'a> {
    root: PathBuf,
    opts: &'a Options,
    files: Vec<SourceFile>,
    by_path: HashMap<PathBuf, usize>,
    /// Every file it tried to load (canonical), parsed or not.
    seen: Vec<PathBuf>,
}

impl Loader<'_> {
    /// Splits a use path into (file, label, item path).
    fn locate(&self, path: &[String], loc: &Loc) -> Result<(PathBuf, String, Vec<String>), Error> {
        match path {
            [k, lib, rest @ ..] if k == "kicad" => {
                let f = match self.opts.libs.get(lib) {
                    Some(sym) => home::local_lib(lib, sym),
                    None => home::kicad_lib(lib, false),
                }
                .map_err(|e| Error::at(loc, e.msg))?;
                Ok((f, format!("kicad::{lib}"), rest.to_vec()))
            }
            [s, name, rest @ ..] if s == "std" => {
                let f = home::std_file(name).map_err(|e| Error::at(loc, e.msg))?;
                Ok((f, format!("std::{name}"), rest.to_vec()))
            }
            _ => {
                for seg in path {
                    if seg.is_empty() || seg == "." || seg == ".." || seg.contains('/') || seg.contains('\\') || seg.contains('\0') {
                        return Err(Error::at(loc, format!("`use {}`: invalid path segment `{seg}`", show(path))));
                    }
                }
                let with_weft = |segs: &[String]| -> PathBuf {
                    let mut rel: PathBuf = segs.iter().collect();
                    let mut os = rel.into_os_string();
                    os.push(".weft");
                    rel = PathBuf::from(os);
                    rel
                };
                for k in (1..=path.len()).rev() {
                    let rel = with_weft(&path[..k]);
                    let f = self.root.join(&rel);
                    if f.is_file() {
                        return Ok((f, show(&path[..k]), path[k..].to_vec()));
                    }
                }
                let rel = with_weft(path);
                Err(Error::at(loc, format!("`use {}`: file {} not found", show(path), rel.display())))
            }
        }
    }

    fn load(&mut self, path: &Path, label: String) -> Result<usize, Error> {
        let canon = path.canonicalize().map_err(|e| Error::bare(format!("{}: {e}", path.display())))?;
        if let Some(&i) = self.by_path.get(&canon) {
            return Ok(i);
        }
        if !self.seen.contains(&canon) {
            self.seen.push(canon.clone());
        }
        let display = path.display().to_string();
        let items = match self.opts.overlay.get(&canon) {
            // the editor's buffer is parsed every time
            Some(text) => Arc::new(parse::parse_file(text, &display)?),
            None => self.opts.cache.read(&canon, &display)?,
        };
        let idx = self.files.len();
        self.by_path.insert(canon.clone(), idx);
        self.files.push(SourceFile { path: display, canon, label, items: Arc::new(Vec::new()), imports: Vec::new() });

        let mut imports = Vec::new();
        for it in items.iter() {
            let Item::Use { path: p, kind, loc, .. } = it else { continue };
            let (file, label, rest) = self.locate(p, loc)?;
            let f = self.load(&file, label)?;
            match (kind, rest.as_slice()) {
                (UseKind::Name(alias), []) => imports.push(Import::Namespace { alias: alias.to_string(), file: f }),
                (UseKind::Name(alias), [name]) => {
                    let item_loc = p.names.last().map_or(loc, |n| &n.loc);
                    imports.push(Import::Item { alias: alias.to_string(), file: f, name: name.clone(), loc: item_loc.clone() })
                }
                (UseKind::Glob, []) => imports.push(Import::Glob { file: f }),
                (UseKind::Names(names), []) => {
                    for (n, a) in names {
                        imports.push(Import::Item { alias: a.to_string(), file: f, name: n.to_string(), loc: n.loc.clone() });
                    }
                }
                _ => return Err(Error::at(loc, format!("`use {}`: no such file or item", show(p)))),
            }
        }
        self.files[idx].items = items;
        self.files[idx].imports = imports;
        Ok(idx)
    }
}

/// Compiles `file`: elaborates the design and updates `weft.lock` if writable.
/// Warnings (`d.warnings`, `d.bom_missing`) and `d.lock_notes` are left on the
/// returned `Design` for the caller (CLI or library consumer) to report.
pub fn compile(file: &Path, top: Option<&str>, opts: &Options) -> Result<elab::Design, Error> {
    let d = elaborate(file, top, opts, &mut Vec::new())?;
    if let Some(cfg) = &opts.lock {
        crate::lock::write(&d, cfg)?;
    }
    Ok(d)
}

/// Loads `file`, the project's BOM file and everything they use, without
/// elaborating: what the language server needs to resolve names. The BOM
/// file is left out when it does not load.
pub fn load(file: &Path, opts: &Options) -> Result<Vec<SourceFile>, Error> {
    let mut loader = Loader::new(file, opts);
    let label = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    loader.load(file, label)?;
    let files = loader.files.len();
    if loader.load_bom().is_err() {
        loader.files.truncate(files);
    }
    Ok(loader.files)
}

/// Runs every check without writing anything. Returns the files it loaded
/// (canonical paths, also when the result is an error) and the result: the
/// warnings, or the errors.
pub fn check(file: &Path, top: Option<&str>, opts: &Options) -> (Vec<PathBuf>, Result<Vec<Error>, Error>) {
    let mut seen = Vec::new();
    let r = elaborate(file, top, opts, &mut seen).map(|d| d.warnings.into_iter().chain(d.bom_missing).collect());
    (seen, r)
}

/// Elaborates every entry target in `opts.tops` (`Root` when built, plus each
/// `[sheets]` module) without writing anything. Returns `(seen, loaded_files,
/// result)` so the language server can reuse the loaded files and elaborated
/// designs for inlay hints, hover, and workspace symbols without re-compiling.
pub fn check_all_designs(file: &Path, opts: &Options) -> (Vec<PathBuf>, Vec<SourceFile>, Result<Vec<elab::Design>, Error>) {
    let targets: Vec<Option<&str>> = if opts.tops.is_empty() { vec![None] } else { opts.tops.iter().map(|t| t.as_deref()).collect() };
    let mut loader = Loader::new(file, opts);
    let label = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let loaded = loader.load(file, label).and_then(|_| loader.load_bom());
    let seen = std::mem::take(&mut loader.seen);
    let bom_file = match loaded {
        Ok(b) => b,
        Err(e) => return (seen, Vec::new(), Err(e)),
    };
    let files = loader.files;
    if let Err(e) = check_bom_placement(&files, bom_file) {
        return (seen, files, Err(e));
    }
    let defs = match elab::collect(&files) {
        Ok(d) => d,
        Err(e) => return (seen, files, Err(e)),
    };
    if let Err(e) = defs.validate_imports() {
        return (seen, files, Err(e));
    }
    let mut designs = Vec::new();
    let mut errors = Vec::new();
    for (i, top) in targets.into_iter().enumerate() {
        let o = opts.for_target(top, i == 0);
        match elaborate_with_defs(&files, &defs, bom_file, top, &o) {
            Ok(d) => designs.push(d),
            Err(mut e) => {
                let also = std::mem::take(&mut e.also);
                errors.push(e);
                errors.extend(also);
            }
        }
    }
    if errors.is_empty() { (seen, files, Ok(designs)) } else { (seen, files, Err(Error::many(errors))) }
}

/// Checks every entry target in `opts.tops` (`Root` when built, plus each
/// `[sheets]` module) without writing anything, merging seen files and
/// diagnostics.
pub fn check_all(file: &Path, opts: &Options) -> (Vec<PathBuf>, Result<Vec<Error>, Error>) {
    let (seen, _, r) = check_all_designs(file, opts);
    match r {
        Ok(designs) => (seen, Ok(collect_warnings(&designs))),
        Err(e) => (seen, Err(e)),
    }
}

/// Deduplicated warnings and missing-BOM diagnostics across elaborated designs.
pub fn collect_warnings(designs: &[elab::Design]) -> Vec<Error> {
    let mut warnings = Vec::new();
    let mut seen_warn = Vec::new();
    for d in designs {
        for w in d.warnings.iter().chain(&d.bom_missing) {
            let key = (w.loc.as_ref().map(|l| (l.file.to_string(), l.line, l.col)), w.msg.clone());
            if !seen_warn.contains(&key) {
                seen_warn.push(key);
                warnings.push(Error { loc: w.loc.clone(), msg: w.msg.clone(), also: Vec::new(), fix: w.fix.clone() });
            }
        }
    }
    warnings
}

/// Elaborates without writing anything (the lock is read, not updated):
/// designators as the next build would assign them.
pub fn design(file: &Path, top: Option<&str>, opts: &Options) -> Result<elab::Design, Error> {
    elaborate(file, top, opts, &mut Vec::new())
}

impl<'a> Loader<'a> {
    fn new(file: &Path, opts: &'a Options) -> Self {
        let root = match file.parent() {
            Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
            _ => PathBuf::from("."),
        };
        Loader { root, opts, files: Vec::new(), by_path: HashMap::new(), seen: Vec::new() }
    }

    /// Loads the project's BOM file, if there is one: its index.
    fn load_bom(&mut self) -> Result<Option<usize>, Error> {
        let Some(cfg) = &self.opts.bom else { return Ok(None) };
        let canon = cfg.path.canonicalize().ok();
        if !cfg.path.exists() && !canon.is_some_and(|c| self.opts.overlay.contains_key(&c)) {
            return Ok(None);
        }
        let label = cfg.path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let path = cfg.path.clone();
        self.load(&path, label).map(Some)
    }
}

fn elaborate(file: &Path, top: Option<&str>, opts: &Options, seen: &mut Vec<PathBuf>) -> Result<elab::Design, Error> {
    let mut loader = Loader::new(file, opts);
    let label = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let loaded = loader.load(file, label).and_then(|_| loader.load_bom());
    *seen = std::mem::take(&mut loader.seen);
    let bom_file = loaded?;
    elaborate_loaded(&loader.files, bom_file, top, opts)
}

fn check_bom_placement(files: &[SourceFile], bom_file: Option<usize>) -> Result<(), Error> {
    // A dedicated BOM file (`[bom] file`, default `bom.weft`) holds only `use`
    // and `bom`; source `.weft` files may also carry module-scoped `bom` blocks.
    let Some(bf) = bom_file else { return Ok(()) };
    if bf == 0 {
        return Ok(());
    }
    let mut errs = Vec::new();
    for it in files[bf].items.iter() {
        if let Item::Part(PartDef { loc, .. })
        | Item::Interface(InterfaceDef { loc, .. })
        | Item::Module(ModuleDef { loc, .. })
        | Item::Netclass(NetclassDef { loc, .. }) = it
        {
            errs.push(Error::at(loc, "the BOM file holds only `use` and `bom`: define this in a source file"));
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(Error::many(errs)) }
}

fn elaborate_loaded(files: &[SourceFile], bom_file: Option<usize>, top: Option<&str>, opts: &Options) -> Result<elab::Design, Error> {
    check_bom_placement(files, bom_file)?;
    let defs = elab::collect(files)?;
    defs.validate_imports()?;
    elaborate_with_defs(files, &defs, bom_file, top, opts)
}

fn elaborate_with_defs(
    files: &[SourceFile],
    defs: &elab::Defs,
    bom_file: Option<usize>,
    top: Option<&str>,
    opts: &Options,
) -> Result<elab::Design, Error> {
    // The top module is `Root`: named, never guessed.
    let (top, given) = match top {
        Some(t) => (t.to_string(), true),
        None => ("Root".to_string(), false),
    };
    let top_id = match defs.top(&top) {
        Ok(id) => id,
        Err(e) if given => return Err(e),
        Err(_) => return Err(defs.no_top()),
    };
    let mut e = elab::Elab::new(defs);
    e.ref_base = opts.ref_base;
    if let Some(cfg) = &opts.lock {
        e.lock = crate::lock::read(cfg)?;
    }
    e.top(&top_id)?;
    let mut d = e.finish(&top)?;
    // Modules no entry point reaches: dead code, and a warning each. Silent
    // when `entries` is `None`: a project's per-sheet compilations would
    // report the same list once per sheet.
    if let Some(entries) = &opts.entries {
        let mut roots = vec![top_id.clone()];
        roots.extend(entries.iter().filter_map(|n| defs.entry(n)));
        for m in defs.dead_modules(&roots) {
            d.warnings.push(Error::at(&m.loc, format!("module `{}` is dead code: nothing calls it", m.name)));
        }
    }
    let has_inline_bom = files.iter().any(|f| f.items.iter().any(|it| matches!(it, Item::Bom(_))));
    if let Some(cfg) = &opts.bom {
        crate::bom::apply(&mut d, defs, files, bom_file, cfg)?;
    } else if has_inline_bom {
        let default_cfg = crate::bom::Config { path: PathBuf::new(), required: Vec::new() };
        crate::bom::apply(&mut d, defs, files, None, &default_cfg)?;
    }
    elab::erc::check_component_ratings(&mut d, opts.voltage_derating)?;
    elab::erc::check_layout_hints(&mut d, opts.layout_hints)?;
    Ok(d)
}
