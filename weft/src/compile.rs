//! .weft -> IR JSON: loading files and their `use`s, then elaboration.
//!
//! Every file is a namespace. A `use` path names a file (and optionally an item
//! in it):
//!   kicad::<Lib>[::Item]   converted KiCad library (project-local or global)
//!   std::<file>[::Item]    standard library embedded in the binary
//!   a::b[::Item]           a/b.weft next to the main file

use crate::elab::{self, Import, SourceFile};
use crate::home;
use crate::parse::{self, Error, Item, Loc, UseKind, show};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// Compile options that come from the project.
#[derive(Default)]
pub struct Options {
    /// Local KiCad libraries: nickname -> .kicad_sym. They win over global
    /// libraries with the same nickname.
    pub libs: BTreeMap<String, PathBuf>,
    /// Designators start at ref_base + 1.
    pub ref_base: usize,
    /// The project BOM file, merged after elaboration.
    pub bom: Option<crate::bom::Config>,
    /// The project lock file (designators).
    pub lock: Option<crate::lock::Config>,
    /// Text that replaces a file on disk (canonical path): the editor's
    /// unsaved buffers, for the language server.
    pub overlay: HashMap<PathBuf, String>,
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
                for k in (1..=path.len()).rev() {
                    let rel: PathBuf = path[..k].iter().collect::<PathBuf>().with_extension("weft");
                    let f = self.root.join(&rel);
                    if f.exists() {
                        return Ok((f, show(&path[..k]), path[k..].to_vec()));
                    }
                }
                let rel: PathBuf = path.iter().collect::<PathBuf>().with_extension("weft");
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
        let src = match self.opts.overlay.get(&canon) {
            Some(text) => text.clone(),
            None => std::fs::read_to_string(path).map_err(|e| Error::bare(format!("{}: {e}", path.display())))?,
        };
        let display = path.display().to_string();
        let items = parse::parse_file(&src, &display)?;
        let idx = self.files.len();
        self.by_path.insert(canon, idx);
        self.files.push(SourceFile { path: display, label, items: Vec::new(), imports: Vec::new() });

        let mut imports = Vec::new();
        for it in &items {
            let Item::Use { path: p, kind, loc } = it else { continue };
            let (file, label, rest) = self.locate(p, loc)?;
            let f = self.load(&file, label)?;
            match (kind, rest.as_slice()) {
                (UseKind::Name(alias), []) => imports.push(Import::Namespace { alias: alias.to_string(), file: f }),
                (UseKind::Name(alias), [name]) => {
                    imports.push(Import::Item { alias: alias.to_string(), file: f, name: name.clone(), loc: loc.clone() })
                }
                (UseKind::Glob, []) => imports.push(Import::Glob { file: f }),
                (UseKind::Names(names), []) => {
                    for (n, a) in names {
                        imports.push(Import::Item { alias: a.to_string(), file: f, name: n.to_string(), loc: loc.clone() });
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

/// Compiles `file` and returns the IR as JSON.
pub fn compile(file: &Path, top: Option<&str>, opts: &Options) -> Result<String, Error> {
    let mut d = elaborate(file, top, opts, &mut Vec::new())?;
    if let Some(cfg) = &opts.lock {
        crate::lock::write(&d, cfg)?;
    }
    if let Some(cfg) = &opts.bom {
        crate::bom::apply(&mut d, cfg)?;
    }
    Ok(d.to_json())
}

/// Loads `file` and everything it uses, without elaborating: what the
/// language server needs to resolve names.
pub fn load(file: &Path, opts: &Options) -> Result<Vec<SourceFile>, Error> {
    let root = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut loader = Loader { root, opts, files: Vec::new(), by_path: HashMap::new(), seen: Vec::new() };
    let label = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    loader.load(file, label)?;
    Ok(loader.files)
}

/// Runs every check without writing anything. Returns the files it loaded
/// (canonical paths, also when the result is an error) and the result.
pub fn check(file: &Path, top: Option<&str>, opts: &Options) -> (Vec<PathBuf>, Result<(), Error>) {
    let mut seen = Vec::new();
    let r = elaborate(file, top, opts, &mut seen).map(|_| ());
    (seen, r)
}

/// Elaborates without writing anything (the lock is read, not updated, and
/// bom.csv is not merged): designators as the next build would assign them.
pub fn design(file: &Path, top: Option<&str>, opts: &Options) -> Result<elab::Design, Error> {
    elaborate(file, top, opts, &mut Vec::new())
}

fn elaborate(file: &Path, top: Option<&str>, opts: &Options, seen: &mut Vec<PathBuf>) -> Result<elab::Design, Error> {
    let root = match file.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let mut loader = Loader { root, opts, files: Vec::new(), by_path: HashMap::new(), seen: Vec::new() };
    let label = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let loaded = loader.load(file, label);
    *seen = std::mem::take(&mut loader.seen);
    loaded?;
    let files = loader.files;
    let defs = elab::collect(&files)?;
    let top = match top {
        Some(t) => t.to_string(),
        None if defs.has_local_module("Main") => "Main".to_string(),
        None => files[0]
            .items
            .iter()
            .rev()
            .find_map(|i| match i {
                Item::Module(m) => Some(m.name.clone()),
                _ => None,
            })
            .ok_or_else(|| Error::bare("no module to compile (set `top`)"))?
            .to_string(),
    };
    let top_id = defs.top(&top)?;
    let mut e = elab::Elab::new(&defs);
    e.ref_base = opts.ref_base;
    if let Some(cfg) = &opts.lock {
        e.lock = crate::lock::read(cfg)?;
    }
    e.top(&top_id)?;
    e.finish(&top)
}
