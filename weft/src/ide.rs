//! Completion, hover and go to definition, for the language server (`lsp.rs`
//! speaks the protocol, this file knows the language).
//!
//! Completion works on a line being typed, which rarely parses: its context
//! comes from the text before the cursor (`use kicad::`, `u.`, `footprint = "`,
//! inside a part body, ...). Everything else works on names: the parser keeps
//! where each one is written (`parse::Name`), `names` lists them with their
//! role, `resolve` says what one refers to and `declaration` where that is
//! declared. A statement that does not parse has no names until it does.
//!
//! The meaning comes from the compiler's own name resolution, run on the
//! buffer with the cursor's line blanked, or else on the last version of the
//! file that loaded.

use crate::compile::{self, Options};
use crate::elab::{self, DefId, Defs, Kind, Part, SourceFile};
use crate::home;
use crate::parse::{self, Arg, Call, Chain, Elem, IfaceMap, InterfaceDef, Item, ModuleDef, Name, Node, PartDef, Stmt, UseKind, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub struct Ctx<'a> {
    /// Canonical path of the file.
    pub path: &'a Path,
    pub text: &'a str,
    /// Cursor: line (0-based) and column in characters.
    pub line: usize,
    pub col: usize,
    /// Project libraries and the editor's buffers.
    pub opts: &'a Options,
    /// The last text of this file that loaded, if any.
    pub last_good: Option<&'a str>,
    /// The project's main source, if any.
    pub main: Option<PathBuf>,
    /// Cached loaded project files from the current LSP generation, if fresh.
    pub loaded: Option<&'a [SourceFile]>,
    /// Cached elaborated designs from the current LSP generation, if fresh.
    pub designs: Option<&'a [elab::Design]>,
}

#[derive(Clone, Copy, PartialEq)]
pub enum CKind {
    Keyword,
    Module,
    Part,
    Interface,
    Namespace,
    Net,
    Field,
    Pin,
    File,
    Footprint,
}

pub struct CItem {
    pub label: String,
    pub kind: CKind,
    pub detail: Option<String>,
    /// Text to insert instead of the label.
    pub insert: Option<String>,
    /// Replace from this column (characters) to the cursor, instead of the
    /// editor's idea of the current word (for `:` in footprints, `["D+"]`).
    pub replace_from: Option<usize>,
    /// Text the editor matches against what was typed in the replaced range.
    pub filter: Option<String>,
}

impl CItem {
    fn new(label: impl Into<String>, kind: CKind) -> Self {
        CItem { label: label.into(), kind, detail: None, insert: None, replace_from: None, filter: None }
    }
    fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }
    fn insert(mut self, t: impl Into<String>) -> Self {
        self.insert = Some(t.into());
        self
    }
    fn replace_from(mut self, c: usize) -> Self {
        self.replace_from = Some(c);
        self
    }
}

pub struct Completion {
    pub items: Vec<CItem>,
    /// The list was cut: the editor should ask again as the user types.
    pub incomplete: bool,
}

/// Footprints ("Lib:Name"), built once by the server.
pub type Footprints = Vec<String>;

// ---------------------------------------------------------------- text helpers

pub(crate) fn line_of(text: &str, line: usize) -> &str {
    text.lines().nth(line).unwrap_or("")
}

pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The text before the cursor on its line.
pub(crate) fn prefix(ctx: &Ctx) -> String {
    line_of(ctx.text, ctx.line).chars().take(ctx.col).collect()
}

/// Brace depth at the cursor and the top-level item it is in: (keyword, name).
fn enclosing(ctx: &Ctx) -> (usize, Option<(String, String)>) {
    let mut depth = 0usize;
    let mut item: Option<(String, String)> = None;
    for (li, l) in ctx.text.lines().enumerate().take(ctx.line + 1) {
        let chars: Vec<char> = l.chars().collect();
        let end = if li == ctx.line { ctx.col.min(chars.len()) } else { chars.len() };
        if depth == 0 {
            let t = l.trim_start();
            for kw in ["module", "part", "interface", "bom"] {
                if let Some(rest) = t.strip_prefix(kw).filter(|r| r.starts_with(char::is_whitespace)) {
                    let name: String = rest.trim_start().chars().take_while(|c| is_word(*c)).collect();
                    item = Some((kw.to_string(), name));
                }
            }
        }
        let mut i = 0;
        let mut in_str = false;
        while i < end {
            let c = chars[i];
            if in_str {
                if c == '\\' {
                    i += 1;
                } else if c == '"' {
                    in_str = false;
                }
            } else if c == '"' {
                in_str = true;
            } else if c == '/' && chars.get(i + 1) == Some(&'/') {
                break;
            } else if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth = depth.saturating_sub(1);
            }
            i += 1;
        }
    }
    (depth, if depth > 0 { item } else { None })
}

/// `u.tx1.`, `u["D+"].`: the node before a trailing `.partial`.
/// Returns (segments, base first; partial; column of the dot).
fn member_chain(prefix: &str) -> Option<(Vec<String>, String, usize)> {
    let c: Vec<char> = prefix.chars().collect();
    let mut i = c.len();
    while i > 0 && is_word(c[i - 1]) {
        i -= 1;
    }
    let partial: String = c[i..].iter().collect();
    if i == 0 || c[i - 1] != '.' {
        return None;
    }
    let dot = i - 1;
    i = dot;
    let mut segs: Vec<String> = Vec::new();
    loop {
        if i >= 2 && c[i - 1] == ']' && c[i - 2] == '"' {
            // ["..."]
            let mut j = i - 2;
            while j > 0 && c[j - 1] != '"' {
                j -= 1;
            }
            if j < 2 || c[j - 2] != '[' {
                return None;
            }
            segs.push(c[j..i - 2].iter().collect());
            i = j - 2;
            continue; // a bracket follows a word or another bracket directly
        }
        let end = i;
        while i > 0 && is_word(c[i - 1]) {
            i -= 1;
        }
        if i == end {
            return None;
        }
        segs.push(c[i..end].iter().collect());
        if i > 0 && c[i - 1] == '.' {
            i -= 1;
            continue;
        }
        break;
    }
    segs.reverse();
    if !segs[0].starts_with(|ch: char| ch.is_alphabetic() || ch == '_') {
        return None;
    }
    Some((segs, partial, dot))
}

/// Inside a string literal that starts after `key = "` (or `key "`)?
/// Returns (typed text, column where it starts).
fn string_after(prefix: &str, key: &str) -> Option<(String, usize)> {
    let c: Vec<char> = prefix.chars().collect();
    let quotes = c.iter().filter(|&&x| x == '"').count();
    if quotes % 2 == 0 {
        return None;
    }
    let q = c.iter().rposition(|&x| x == '"')?;
    let before: String = c[..q].iter().collect();
    let before = before.trim_end();
    let before = before.strip_suffix('=').unwrap_or(before).trim_end();
    let word: String = before.chars().rev().take_while(|x| is_word(*x)).collect::<Vec<_>>().into_iter().rev().collect();
    (word == key).then(|| (c[q + 1..].iter().collect(), q + 1))
}

// ---------------------------------------------------------------- snapshot

/// Loads the file (reusing the cached project snapshot when `reuse_loaded` is
/// true and `ctx.path` is in it; otherwise blanking the cursor line or falling
/// back to `last_good`) and calls `f` with `(defs, files, fi)` where `fi` is
/// the index of `ctx.path`.
pub(crate) fn with_defs_at<R>(ctx: &Ctx, reuse_loaded: bool, f: impl FnOnce(&Defs, &[SourceFile], usize) -> R) -> Option<R> {
    if reuse_loaded
        && let Some(files) = ctx.loaded
        && let Some(fi) = (0..files.len()).find(|&i| file_path(files, i) == ctx.path)
        && let Ok(defs) = elab::collect(files)
    {
        return Some(f(&defs, files, fi));
    }
    let blank: String = ctx.text.lines().enumerate().map(|(i, l)| if i == ctx.line { "" } else { l }).collect::<Vec<_>>().join("\n");
    let mut texts = vec![blank];
    if let Some(g) = ctx.last_good {
        texts.push(g.to_string());
    }
    for t in texts {
        let mut overlay = ctx.opts.overlay.clone();
        overlay.insert(ctx.path.to_path_buf(), t);
        let opts = Options { libs: ctx.opts.libs.clone(), cache: ctx.opts.cache.clone(), overlay, ..Default::default() };
        let Ok(files) = compile::load(ctx.path, &opts) else { continue };
        let Ok(defs) = elab::collect(&files) else { continue };
        return Some(f(&defs, &files, 0));
    }
    None
}

/// Loads the file (cursor line blanked, else the last good text) and calls
/// `f` with the resolved definitions; file 0 is this file.
pub(crate) fn with_defs<R>(ctx: &Ctx, f: impl FnOnce(&Defs, &[SourceFile]) -> R) -> Option<R> {
    with_defs_at(ctx, false, |defs, files, _| f(defs, files))
}

/// What a name means inside a module.
#[derive(Clone)]
pub(crate) enum Local {
    Net,
    Bundle(DefId),
    Comp(DefId),
    Mod(DefId),
}

pub(crate) fn module_locals(defs: &Defs, fi: usize, m: &ModuleDef) -> BTreeMap<String, Local> {
    let mut out = BTreeMap::new();
    let typed = |ty: &Option<parse::Path>| match ty {
        None => Some(Local::Net),
        Some(t) => match defs.lookup(fi, t) {
            Some((id, Kind::Interface)) => Some(Local::Bundle(id)),
            Some((id, Kind::Part)) => Some(Local::Comp(id)),
            _ => None,
        },
    };
    for (p, ty) in &m.ports {
        if let Some(l) = typed(ty) {
            out.insert(p.to_string(), l);
        }
    }
    let call_kind = |c: &Call| match defs.lookup(fi, &c.callee) {
        Some((id, Kind::Part)) => Some(Local::Comp(id)),
        Some((id, Kind::Module)) => Some(Local::Mod(id)),
        _ => None,
    };
    fn chain(c: &Chain, out: &mut BTreeMap<String, Local>, call_kind: &dyn Fn(&Call) -> Option<Local>) {
        for e in &c.elems {
            match e {
                Elem::Call(Some(n), call) => {
                    if let Some(l) = call_kind(call) {
                        out.insert(n.to_string(), l);
                    }
                }
                Elem::Node(n) if n.subs.is_empty() => {
                    out.entry(n.base.to_string()).or_insert(Local::Net);
                }
                Elem::Branch(b) => chain(b, out, call_kind),
                _ => {}
            }
        }
    }
    for st in &m.body {
        match st {
            Stmt::Net(names, ty) => {
                for n in names {
                    if let Some(l) = typed(ty) {
                        out.insert(n.to_string(), l);
                    }
                }
            }
            Stmt::Bind(n, call, _) => {
                if let Some(l) = call_kind(call) {
                    out.insert(n.to_string(), l);
                }
            }
            Stmt::Chain(c) => chain(c, &mut out, &call_kind),
            Stmt::Nc(_) => {}
        }
    }
    out
}

pub(crate) fn module_def<'d>(files: &'d [SourceFile], fi: usize, name: &str) -> Option<&'d ModuleDef> {
    files[fi].items.iter().find_map(|i| match i {
        Item::Module(m) if m.name == name => Some(m),
        _ => None,
    })
}

pub(crate) use crate::lex::is_ident;

/// Pins grouped by name: (label, numbers, direction).
pub(crate) fn pin_groups(p: &Part) -> Vec<(String, Vec<String>, String)> {
    let mut v: Vec<(String, Vec<String>, String)> = Vec::new();
    for pin in &p.pins {
        let label = pin.name.clone().unwrap_or_else(|| pin.number.clone());
        match v.iter_mut().find(|(l, ..)| *l == label) {
            Some(g) => g.1.push(pin.number.clone()),
            None => v.push((label, vec![pin.number.clone()], pin.dir.clone())),
        }
    }
    v
}

// ---------------------------------------------------------------- completion

pub fn complete(ctx: &Ctx, footprints: &dyn Fn() -> Footprints) -> Completion {
    let pre = prefix(ctx);
    let done = |items| Completion { items, incomplete: false };

    // ---- inside strings
    if let Some((typed, start)) = string_after(&pre, "footprint") {
        return complete_footprint(&typed, start, &footprints());
    }
    if let Some((typed, start)) = string_after(&pre, "kicad") {
        return done(complete_symbol(&typed, start));
    }
    if pre.chars().filter(|&c| c == '"').count() % 2 == 1 {
        return done(Vec::new());
    }

    // ---- use
    let t = pre.trim_start();
    if let Some(rest) = t.strip_prefix("use ") {
        return done(complete_use(ctx, rest.trim_start()));
    }

    let (depth, item) = enclosing(ctx);
    if depth == 0 {
        if let Some(rest) = t.strip_prefix("part ").and_then(|r| r.split_once('=')).map(|(_, b)| b.trim_start()) {
            let mut v = with_defs(ctx, |defs, _| callables(defs, rest, &[Kind::Part])).unwrap_or_default();
            if !rest.contains("::") {
                v.push(CItem::new("kicad", CKind::Keyword).detail("a KiCad symbol: kicad \"Lib:Symbol\"").insert("kicad \""));
            }
            return done(v);
        }
        // Inside `module Foo(a: |)` or `module Foo(a: Ns::|)`: port type completion
        if t.starts_with("module ")
            && let Some(inside) = t.split_once('(').map(|(_, r)| r)
            && !inside.contains(')')
            && let Some((_, after_colon)) = inside.rsplit_once(':')
            && !inside.ends_with("::")
            && !after_colon.contains(',')
        {
            let v = with_defs(ctx, |defs, _| callables(defs, after_colon.trim_start(), &[Kind::Interface, Kind::Part])).unwrap_or_default();
            return done(v);
        }
        return done(["use", "part", "interface", "module", "bom"].iter().map(|k| CItem::new(*k, CKind::Keyword)).collect());
    }
    let Some((kw, name)) = item else { return done(Vec::new()) };

    // ---- after a single `:`: a type (`port: T`, `net x: T`, `net x: Ns::T`,
    // `iface x: T`, `name: Part(...)`) or, in a pin declaration, a direction
    let before_word = pre.trim_end_matches(is_word).trim_end();
    let type_prefix = if before_word.ends_with(':') && !before_word.ends_with("::") {
        Some("")
    } else if before_word.ends_with("::") {
        // Check whether this qualified path follows a single `:` type annotation
        let head = before_word.trim_end_matches(|c: char| is_word(c) || c == ':').trim_end();
        let raw_path = before_word.strip_prefix(head).unwrap_or("").trim_start();
        let colon_pos = before_word.rfind("::").unwrap_or(0);
        let before_ns = before_word[..colon_pos].trim_end_matches(is_word).trim_end();
        (before_ns.ends_with(':') && !before_ns.ends_with("::")).then_some(raw_path.trim_start_matches(':').trim_start())
    } else {
        None
    };
    let type_pos = type_prefix.is_some();
    if type_pos && kw == "part" && (t.starts_with("pin ") || t.starts_with("pins ")) {
        return done(elab::DIRS.iter().map(|d| CItem::new(*d, CKind::Keyword).detail("pin direction")).collect());
    }

    let r = with_defs(ctx, |defs, files| {
        if let Some(tp) = type_prefix {
            let kinds: &[Kind] = if kw == "part" { &[Kind::Interface] } else { &[Kind::Interface, Kind::Part] };
            return callables(defs, tp, kinds);
        }
        match kw.as_str() {
            "part" => part_body(defs, files, &name),
            // BOM file: parts, then their fields
            "bom" if depth == 1 => callables(defs, &pre, &[Kind::Part]),
            "bom" => {
                let required = ctx.opts.bom.as_ref().map(|b| b.required.clone()).unwrap_or_default();
                let mut fields: Vec<String> = vec!["footprint".into(), "datasheet".into(), "fitted".into()];
                for r in required {
                    if !fields.contains(&r) {
                        fields.push(r);
                    }
                }
                fields.into_iter().map(|f| CItem::new(f.clone(), CKind::Field).insert(format!("{f} = "))).collect()
            }
            "module" => {
                let Some(m) = module_def(files, 0, &name) else { return callables(defs, &pre, &[Kind::Part, Kind::Module]) };
                let locals = module_locals(defs, 0, m);
                if let Some((segs, _, dot)) = member_chain(&pre) {
                    return members(defs, &locals, &segs, dot);
                }
                in_module(defs, &locals, &pre)
            }
            _ => Vec::new(),
        }
    });
    done(r.unwrap_or_default())
}

fn complete_footprint(typed: &str, start: usize, all: &[String]) -> Completion {
    const MAX: usize = 300;
    let lower = typed.to_lowercase();
    let mut items = Vec::new();
    let mut incomplete = false;
    if !typed.contains(':') && typed.len() < 3 {
        let mut libs: Vec<&str> = all.iter().filter_map(|f| f.split(':').next()).collect();
        libs.dedup();
        for l in libs.into_iter().filter(|l| l.to_lowercase().starts_with(&lower)) {
            items.push(CItem::new(format!("{l}:"), CKind::Footprint).detail("footprint library").replace_from(start));
        }
        return Completion { items, incomplete: true };
    }
    for f in all.iter().filter(|f| f.to_lowercase().contains(&lower)) {
        if items.len() == MAX {
            incomplete = true;
            break;
        }
        items.push(CItem::new(f.clone(), CKind::Footprint).replace_from(start));
    }
    Completion { items, incomplete: incomplete || !typed.contains(':') }
}

/// `kicad "Lib:Symbol"`: libraries, then the symbols of the chosen one.
fn complete_symbol(typed: &str, start: usize) -> Vec<CItem> {
    match typed.split_once(':') {
        None => home::stock_symbol_libs()
            .into_iter()
            .map(|l| CItem::new(format!("{l}:"), CKind::Namespace).detail("KiCad symbol library").replace_from(start))
            .collect(),
        Some((lib, _)) => {
            stock_symbols(lib).into_iter().map(|s| CItem::new(format!("{lib}:{s}"), CKind::Part).replace_from(start)).collect()
        }
    }
}

/// Top-level symbol names of a stock .kicad_sym (without converting it).
fn stock_symbols(lib: &str) -> Vec<String> {
    for d in ["/usr/share/kicad/symbols", "/usr/local/share/kicad/symbols"] {
        if let Ok(text) = std::fs::read_to_string(Path::new(d).join(format!("{lib}.kicad_sym"))) {
            return text
                .lines()
                .filter_map(|l| l.strip_prefix("\t(symbol \"").or_else(|| l.strip_prefix("  (symbol \"")))
                .filter_map(|r| r.split('"').next())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

/// Definitions in a .weft file, by a line scan: (keyword, name).
pub(crate) fn file_items(path: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut v = Vec::new();
    for l in text.lines() {
        for kw in ["part", "interface", "module"] {
            if let Some(r) = l.strip_prefix(kw).filter(|r| r.starts_with(' ')) {
                let n: String = r.trim_start().chars().take_while(|c| is_word(*c)).collect();
                if !n.is_empty() {
                    v.push((kw.to_string(), n));
                }
            }
        }
    }
    v
}

fn item_kind(kw: &str) -> CKind {
    match kw {
        "part" => CKind::Part,
        "interface" => CKind::Interface,
        _ => CKind::Module,
    }
}

fn complete_use(ctx: &Ctx, rest: &str) -> Vec<CItem> {
    // the path up to the segment being typed; inside `{...}` the path before `{`
    let head = match rest.rfind('{') {
        Some(b) => &rest[..b],
        None => &rest[..rest.rfind("::").map_or(0, |i| i + 2)],
    };
    let segs: Vec<String> = head.split("::").map(|s| s.trim().trim_matches('"').to_string()).filter(|s| !s.is_empty()).collect();
    let dir = ctx.path.parent().unwrap_or(Path::new("."));
    let segs_ref: Vec<&str> = segs.iter().map(String::as_str).collect();
    match segs_ref.as_slice() {
        [] => {
            let mut v = vec![
                CItem::new("kicad", CKind::Namespace).detail("KiCad symbol libraries"),
                CItem::new("std", CKind::Namespace).detail("weft standard library"),
            ];
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().is_some_and(|x| x == "weft")
                        && p != ctx.path
                        && let Some(s) = p.file_stem()
                    {
                        v.push(CItem::new(s.to_string_lossy(), CKind::File).detail("file in this directory"));
                    }
                }
            }
            v
        }
        ["kicad"] => {
            let mut libs: Vec<(String, &str)> = ctx.opts.libs.keys().map(|k| (k.clone(), "project library")).collect();
            for l in home::stock_symbol_libs() {
                if !libs.iter().any(|(n, _)| *n == l) {
                    libs.push((l, "KiCad library"));
                }
            }
            libs.into_iter()
                .map(|(l, d)| {
                    let label = if is_ident(&l) { l.clone() } else { format!("\"{l}\"") };
                    CItem::new(label, CKind::Namespace).detail(d)
                })
                .collect()
        }
        ["kicad", lib] => {
            let file = match ctx.opts.libs.get(*lib) {
                Some(sym) => home::local_lib(lib, sym),
                None => home::kicad_lib(lib, false),
            };
            file.map(|f| {
                file_items(&f).into_iter().map(|(k, n)| CItem::new(n, item_kind(&k)).detail(format!("{k} in kicad::{lib}"))).collect()
            })
            .unwrap_or_default()
        }
        ["std"] => home::std_names().into_iter().map(|n| CItem::new(n, CKind::Namespace)).collect(),
        ["std", name] => home::std_file(name)
            .map(|f| file_items(&f).into_iter().map(|(k, n)| CItem::new(n, item_kind(&k)).detail(format!("{k} in std::{name}"))).collect())
            .unwrap_or_default(),
        local => {
            let f = local.iter().collect::<PathBuf>().with_extension("weft");
            file_items(&dir.join(f)).into_iter().map(|(k, n)| CItem::new(n, item_kind(&k)).detail(k)).collect()
        }
    }
}

/// Parts / modules / interfaces visible here; after `Ns::`, the ones of that namespace.
fn callables(defs: &Defs, pre: &str, kinds: &[Kind]) -> Vec<CItem> {
    let word_start: String = pre.chars().rev().take_while(|c| is_word(*c) || *c == ':').collect::<Vec<_>>().into_iter().rev().collect();
    if let Some((ns, _)) = word_start.rsplit_once("::") {
        return defs
            .namespaces(0)
            .into_iter()
            .filter(|(a, _)| a == ns)
            .flat_map(|(_, f)| defs.items_of(f).into_iter().map(move |(n, k)| (n, k, f)))
            .filter(|(_, k, _)| kinds.contains(k))
            .map(|(n, k, f)| def_item(defs, &(f, n.clone()), &n, k))
            .collect();
    }
    let mut v: Vec<CItem> =
        defs.visible(0).into_iter().filter(|(_, k, _)| kinds.contains(k)).map(|(n, k, id)| def_item(defs, &id, &n, k)).collect();
    for (a, f) in defs.namespaces(0) {
        v.push(CItem::new(format!("{a}::"), CKind::Namespace).detail(defs.file_label(f).to_string()));
    }
    v
}

fn def_item(defs: &Defs, id: &DefId, name: &str, k: Kind) -> CItem {
    let detail = match k {
        Kind::Part => defs.part(id).map(|p| p.lib_id.clone()).unwrap_or_default(),
        Kind::Module => defs.module(id).map(module_signature).unwrap_or_default(),
        Kind::Interface => defs.iface(id).map(|i| format!("{{ {} }}", i.signals.join(", "))).unwrap_or_default(),
    };
    let kind = match k {
        Kind::Part => CKind::Part,
        Kind::Module => CKind::Module,
        Kind::Interface => CKind::Interface,
    };
    CItem::new(name, kind).detail(detail)
}

pub(crate) fn module_signature(m: &ModuleDef) -> String {
    let ports: Vec<String> = m
        .ports
        .iter()
        .map(|(p, t)| match t {
            Some(t) => format!("{p}: {}", t.join("::")),
            None => p.to_string(),
        })
        .collect();
    format!("module {}({})", m.name, ports.join(", "))
}

fn part_body(defs: &Defs, _files: &[SourceFile], name: &str) -> Vec<CItem> {
    let mut v: Vec<CItem> = ["pin", "pins", "iface", "ends", "polarized"].iter().map(|k| CItem::new(*k, CKind::Keyword)).collect();
    let mut fields: Vec<String> = elab::INSTANCE_FIELDS.iter().filter(|&&f| f != "ref").map(|s| s.to_string()).collect();
    if let Some(p) = defs.part(&(0, name.to_string())) {
        for (f, _) in &p.fields {
            if !fields.contains(f) && f != "prefix" {
                fields.push(f.clone());
            }
        }
    }
    v.extend(fields.into_iter().map(|f| CItem::new(f.clone(), CKind::Field).insert(format!("{f} = "))));
    v
}

/// Statement or argument position inside a module.
fn in_module(defs: &Defs, locals: &BTreeMap<String, Local>, pre: &str) -> Vec<CItem> {
    // inside the arguments of a call: fields of a part, ports of a module
    if let Some(callee) = open_call(pre) {
        let path: Vec<String> = callee.split("::").map(str::to_string).collect();
        match defs.lookup(0, &path) {
            Some((id, Kind::Part)) => {
                let p = defs.part(&id);
                let mut fields: Vec<String> = elab::INSTANCE_FIELDS.iter().map(|s| s.to_string()).collect();
                if let Some(p) = p {
                    for (f, _) in &p.fields {
                        if !fields.contains(f) && f != "prefix" {
                            fields.push(f.clone());
                        }
                    }
                }
                return fields.into_iter().map(|f| CItem::new(f.clone(), CKind::Field).insert(format!("{f} = "))).collect();
            }
            Some((id, Kind::Module)) => {
                let mut v = local_items(defs, locals);
                if let Some(m) = defs.module(&id) {
                    for (p, t) in &m.ports {
                        let d = t.as_ref().map(|t| t.join("::")).unwrap_or_else(|| "net".into());
                        v.push(CItem::new(format!("{p} ="), CKind::Field).detail(format!("port: {d}")).insert(format!("{p} = ")));
                    }
                }
                return v;
            }
            _ => {}
        }
    }
    let mut v = local_items(defs, locals);
    v.extend(callables(defs, pre, &[Kind::Part, Kind::Module]));
    v.extend(["net", "nc"].iter().map(|k| CItem::new(*k, CKind::Keyword)));
    v
}

/// The callee of the innermost unclosed `(` on the line, if any.
pub(crate) fn open_call(pre: &str) -> Option<String> {
    open_call_at(pre).map(|(c, _)| c)
}

/// `open_call`, with the index (in characters) of its `(`.
pub(crate) fn open_call_at(pre: &str) -> Option<(String, usize)> {
    let c: Vec<char> = pre.chars().collect();
    let mut depth = 0i32;
    for i in (0..c.len()).rev() {
        match c[i] {
            ')' => depth += 1,
            '(' if depth > 0 => depth -= 1,
            '(' => {
                let callee: String =
                    c[..i].iter().rev().take_while(|x| is_word(**x) || **x == ':').collect::<Vec<_>>().into_iter().rev().collect();
                return (!callee.is_empty()).then_some((callee, i));
            }
            _ => {}
        }
    }
    None
}

fn local_items(defs: &Defs, locals: &BTreeMap<String, Local>) -> Vec<CItem> {
    locals
        .iter()
        .map(|(n, l)| match l {
            Local::Net => CItem::new(n.clone(), CKind::Net).detail("net"),
            Local::Bundle(i) => CItem::new(n.clone(), CKind::Net).detail(defs.iface(i).map_or(String::new(), |i| i.name.clone())),
            Local::Comp(p) => CItem::new(n.clone(), CKind::Net).detail(defs.part(p).map_or(String::new(), |p| p.name.clone())),
            Local::Mod(m) => CItem::new(n.clone(), CKind::Net).detail(defs.module(m).map_or(String::new(), |m| m.name.to_string())),
        })
        .collect()
}

/// After `u.`: pins and interfaces of a part, signals of a bundle, ports of a module.
fn members(defs: &Defs, locals: &BTreeMap<String, Local>, segs: &[String], dot: usize) -> Vec<CItem> {
    let pin_item = |label: &str, detail: String| {
        if is_ident(label) {
            CItem::new(label, CKind::Pin).detail(detail)
        } else {
            // replaces the `.` just typed: the editor matches `.NAME` against it
            let mut i = CItem::new(format!("[\"{label}\"]"), CKind::Pin).detail(detail).insert(format!("[\"{label}\"]")).replace_from(dot);
            i.filter = Some(format!(".{label}"));
            i
        }
    };
    let signals = |i: &DefId| -> Vec<CItem> {
        defs.iface(i).map_or(Vec::new(), |f| {
            f.signals.iter().map(|s| CItem::new(s.clone(), CKind::Pin).detail(format!("signal of {}", f.name))).collect()
        })
    };
    match (locals.get(&segs[0]), &segs[1..]) {
        (Some(Local::Comp(id)), []) => {
            let Some(p) = defs.part(id) else { return Vec::new() };
            let mut v: Vec<CItem> = pin_groups(&p)
                .into_iter()
                .map(|(l, nums, dir)| {
                    pin_item(
                        &l,
                        format!("{} {dir}", if nums.len() > 1 { format!("pins {}", nums.join(", ")) } else { format!("pin {}", nums[0]) }),
                    )
                })
                .collect();
            for i in &p.ifaces {
                let ty = defs.iface(&i.iface).map_or(String::new(), |f| f.name.clone());
                v.push(CItem::new(i.name.clone(), CKind::Interface).detail(format!("{ty} ({})", i.pins.join(", "))));
            }
            v
        }
        (Some(Local::Comp(id)), [iface]) => {
            defs.part(id).and_then(|p| p.ifaces.iter().find(|i| &i.name == iface).map(|i| signals(&i.iface))).unwrap_or_default()
        }
        (Some(Local::Bundle(i)), []) => signals(i),
        (Some(Local::Mod(m)), []) => defs.module(m).map_or(Vec::new(), |m| {
            m.ports
                .iter()
                .map(|(p, t)| CItem::new(p.as_str(), CKind::Net).detail(t.as_ref().map_or("net".into(), |t| t.join("::"))))
                .collect()
        }),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- names

/// The items of a text, parsed with recovery: a broken statement is left
/// out, the rest of the file is there.
pub(crate) fn parse(path: &Path, text: &str) -> Vec<Item> {
    parse::parse_partial(text, &path.display().to_string()).0
}

/// What a name written in the source is, from the syntax around it.
#[derive(Clone, Copy)]
pub(crate) enum Role<'a> {
    /// The name of a definition.
    Item(Kind),
    /// Segment `i` of a path (callee, type, base of a part), and the call
    /// whose callee it is.
    Path(&'a parse::Path, usize, Option<&'a Call>),
    /// Segment `i` of a `use` path; `i == len`: a name of its `{...}` list.
    Use(&'a parse::Path, usize),
    /// A name local to a module: port, net, component, module instance.
    Local(&'a ModuleDef),
    /// `node.subs[i]`: a member of a local.
    Member(&'a ModuleDef, &'a Node, usize),
    /// `Callee(name = ...)`.
    Arg(&'a parse::Path),
    /// A signal declared in an interface.
    Signal(&'a InterfaceDef),
    /// A pin or an interface of a part, in its body.
    PartMember(&'a PartDef),
    /// `iface x: T = (sig = ...)`: a signal of T.
    MapSignal(&'a parse::Path),
}

pub(crate) struct Occ<'a> {
    pub name: &'a Name,
    pub role: Role<'a>,
}

/// Every name written in the items, with its role.
pub(crate) fn names(items: &[Item]) -> Vec<Occ<'_>> {
    let mut out = Vec::new();
    for it in items {
        match it {
            Item::Use { path, kind, .. } => {
                out.extend(path.names.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Use(path, i) }));
                if let UseKind::Names(v) = kind {
                    out.extend(v.iter().map(|(name, _)| Occ { name, role: Role::Use(path, path.len()) }));
                }
            }
            Item::Part(d) => {
                out.push(Occ { name: &d.name, role: Role::Item(Kind::Part) });
                if let parse::PartBase::Part(b) = &d.base {
                    path_names(&mut out, b, None);
                }
                let member = Role::PartMember(d);
                for p in &d.pins {
                    out.extend(p.name.iter().chain(&p.numbers).map(|name| Occ { name, role: member }));
                }
                for i in &d.ifaces {
                    out.push(Occ { name: &i.name, role: member });
                    path_names(&mut out, &i.ty, None);
                    match &i.map {
                        IfaceMap::Pos(v) => out.extend(v.iter().map(|name| Occ { name, role: member })),
                        IfaceMap::Named(v) => {
                            for (sig, pin) in v {
                                out.push(Occ { name: sig, role: Role::MapSignal(&i.ty) });
                                out.push(Occ { name: pin, role: member });
                            }
                        }
                    }
                }
                if let Some(e) = &d.ends {
                    out.push(Occ { name: &e.left, role: member });
                    out.push(Occ { name: &e.right, role: member });
                }
            }
            Item::Interface(d) => {
                out.push(Occ { name: &d.name, role: Role::Item(Kind::Interface) });
                out.extend(d.signals.iter().map(|(name, _)| Occ { name, role: Role::Signal(d) }));
            }
            Item::Module(m) => {
                out.push(Occ { name: &m.name, role: Role::Item(Kind::Module) });
                out.extend(module_names(m));
            }
            Item::Bom(b) => {
                for e in &b.entries {
                    path_names(&mut out, &e.part, None);
                }
            }
        }
    }
    out
}

fn path_names<'a>(out: &mut Vec<Occ<'a>>, p: &'a parse::Path, call: Option<&'a Call>) {
    out.extend(p.names.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Path(p, i, call) }));
}

/// The names of a module: header and body.
pub(crate) fn module_names(m: &ModuleDef) -> Vec<Occ<'_>> {
    struct W<'a> {
        m: &'a ModuleDef,
        out: Vec<Occ<'a>>,
    }
    impl<'a> W<'a> {
        fn local(&mut self, name: &'a Name) {
            self.out.push(Occ { name, role: Role::Local(self.m) });
        }
        fn node(&mut self, n: &'a Node) {
            self.local(&n.base);
            let m = self.m;
            self.out.extend(n.subs.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Member(m, n, i) }));
        }
        fn value(&mut self, v: &'a Value) {
            match v {
                Value::Node(n) => self.node(n),
                Value::Tuple(ns, _) => ns.iter().for_each(|n| self.node(n)),
                Value::Text(_) => {}
            }
        }
        fn call(&mut self, c: &'a Call) {
            path_names(&mut self.out, &c.callee, Some(c));
            for a in &c.args {
                match a {
                    Arg::Pos(v) => self.value(v),
                    Arg::Named(k, v, _) => {
                        self.out.push(Occ { name: k, role: Role::Arg(&c.callee) });
                        self.value(v);
                    }
                }
            }
        }
        fn chain(&mut self, c: &'a Chain) {
            for e in &c.elems {
                match e {
                    Elem::Node(n) => self.node(n),
                    Elem::Tuple(ns, _) => ns.iter().for_each(|n| self.node(n)),
                    Elem::Call(name, call) => {
                        if let Some(n) = name {
                            self.local(n);
                        }
                        self.call(call);
                    }
                    Elem::Branch(b) => self.chain(b),
                }
            }
        }
    }
    let mut w = W { m, out: Vec::new() };
    for (p, t) in &m.ports {
        w.local(p);
        if let Some(t) = t {
            path_names(&mut w.out, t, None);
        }
    }
    for st in &m.body {
        match st {
            Stmt::Net(ns, ty) => {
                ns.iter().for_each(|n| w.local(n));
                if let Some(t) = ty {
                    path_names(&mut w.out, t, None);
                }
            }
            Stmt::Nc(ns) => ns.iter().for_each(|n| w.node(n)),
            Stmt::Bind(n, call, _) => {
                w.local(n);
                w.call(call);
            }
            Stmt::Chain(c) => w.chain(c),
        }
    }
    w.out
}

/// The name at a position (line 0-based, column in characters).
pub(crate) fn name_at<'a>(items: &'a [Item], text: &str, line: usize, col: usize) -> Option<Occ<'a>> {
    let idx = crate::diag::LineIndex::new(text);
    names(items).into_iter().find(|o| {
        let (s, e) = o.name.span_in(text, &idx);
        o.name.loc.line == line + 1 && s <= col && col <= e
    })
}

/// What a name refers to.
pub(crate) enum Target<'d> {
    Def(DefId, Kind),
    /// A whole file: `use kicad::Device;`.
    File(usize),
    /// A name local to a module: port, net, component, module instance.
    Local(String, &'d ModuleDef, Local),
    /// `base.seg...name`: a member of a local (base empty: of the
    /// definition the name is declared in).
    Member(Local, Vec<String>, String, String),
}

/// What the name `o`, in file `fi`, refers to.
pub(crate) fn resolve<'d>(o: &Occ<'d>, defs: &Defs, files: &[SourceFile], fi: usize) -> Option<Target<'d>> {
    let word = o.name.text.clone();
    let member = |l: Local| Some(Target::Member(l, Vec::new(), o.name.text.clone(), String::new()));
    let def = |path: &[String]| defs.lookup(fi, path).map(|(id, k)| Target::Def(id, k));
    match o.role {
        Role::Item(k) => Some(Target::Def((fi, word), k)),
        Role::Path(p, i, _) => {
            if i == 0 && p.len() > 1 {
                defs.namespaces(fi).into_iter().find(|(a, _)| a == &p[0]).map(|(_, f)| Target::File(f))
            } else {
                def(&p[..=i])
            }
        }
        Role::Use(p, i) => {
            // a file, else an item of the file before it
            let base = p[..i].join("::");
            let full = if base.is_empty() { word.clone() } else { format!("{base}::{word}") };
            if let Some(f) = files.iter().position(|f| f.label == full) {
                return Some(Target::File(f));
            }
            let f = files.iter().position(|f| f.label == base)?;
            let (_, k) = defs.items_of(f).into_iter().find(|(n, _)| *n == word)?;
            Some(Target::Def((f, word), k))
        }
        Role::Local(m) => match module_locals(defs, fi, m).remove(&word) {
            Some(l) => Some(Target::Local(word, m, l)),
            None => def(&[word]),
        },
        Role::Member(m, node, i) => {
            let l = module_locals(defs, fi, m).remove(node.base.as_str())?;
            Some(Target::Member(l, node.subs[..i].iter().map(|s| s.text.clone()).collect(), word, node.base.text.clone()))
        }
        Role::Arg(callee) => match defs.lookup(fi, callee)? {
            (id, Kind::Module) => member(Local::Mod(id)),
            _ => None,
        },
        Role::Signal(d) => member(Local::Bundle((fi, d.name.text.clone()))),
        Role::PartMember(d) => {
            let id = (fi, d.name.text.clone());
            let p = defs.part(&id)?;
            let pin = p.pins.iter().any(|x| x.name.as_deref() == Some(&word) || x.number == word);
            if pin || p.ifaces.iter().any(|i| i.name == word) { member(Local::Comp(id)) } else { def(&[word]) }
        }
        Role::MapSignal(ty) => member(Local::Bundle(defs.lookup(fi, ty)?.0)),
    }
}

// ---------------------------------------------------------------- hover

pub fn hover(ctx: &Ctx) -> Option<String> {
    let items = parse(ctx.path, ctx.text);
    let o = name_at(&items, ctx.text, ctx.line, ctx.col)?;
    with_defs_at(ctx, true, |defs, files, fi| match resolve(&o, defs, files, fi)? {
        Target::File(f) => Some(format!("namespace `{}`: {} definitions", defs.file_label(f), defs.items_of(f).len())),
        Target::Member(l, segs, name, base) => {
            let mut locals = BTreeMap::new();
            locals.insert(base.clone(), l);
            let mut all = vec![base];
            all.extend(segs);
            describe_member(defs, &locals, &all, &name)
        }
        Target::Local(word, m, l) => {
            let what = match l {
                Local::Net => "net".to_string(),
                Local::Bundle(i) => format!("`{}` bundle", defs.iface(&i)?.name),
                Local::Comp(p) => return Some(format!("`{word}`: {}", describe(defs, &p, Kind::Part))),
                Local::Mod(mid) => format!("instance of {}", module_signature(defs.module(&mid)?)),
            };
            let port = m.ports.iter().any(|(p, _)| *p == word);
            Some(format!("`{word}`: {}{what}", if port { "port, " } else { "" }))
        }
        Target::Def(id, k) => {
            let mut text = describe(defs, &id, k);
            if let Role::Path(p, i, Some(call)) = o.role
                && k == Kind::Part
                && i + 1 == p.len()
                && let Some(row) = bom_fields(ctx, call)
            {
                text.push_str(&row);
            }
            Some(text)
        }
    })
    .flatten()
}

/// The fields a part call `Part(value, ...)` gets from the BOM file.
fn bom_fields(ctx: &Ctx, call: &Call) -> Option<String> {
    let bom = ctx.opts.bom.as_ref()?;
    let name = bom.path.file_name()?.to_string_lossy();
    let here = |l: &crate::diag::Loc| PathBuf::from(&*l.file).canonicalize().ok().as_deref() == Some(ctx.path);
    let format_hit = |d: &elab::Design| -> Option<String> {
        let c = d.comps.iter().find(|c| c.end.line == call.end.line && c.end.col == call.end.col && here(&c.end))?;
        if c.bom_fields.is_empty() {
            return Some(format!("\n\n**{name}**: nothing"));
        }
        let shown: Vec<String> = c.bom_fields.iter().map(|k| format!("{k} `{}`", c.field(k).unwrap_or(""))).collect();
        Some(format!("\n\n**{name}**: {}", shown.join(" · ")))
    };
    if let Some(designs) = ctx.designs {
        for d in designs {
            if let Some(s) = format_hit(d) {
                return Some(s);
            }
        }
        return None;
    }
    let main = ctx.main.as_ref()?;
    let targets: Vec<Option<&str>> =
        if ctx.opts.tops.is_empty() { vec![None] } else { ctx.opts.tops.iter().map(|t| t.as_deref()).collect() };
    for top in targets {
        let o = ctx.opts.for_target(top, false);
        let Ok(d) = compile::design(main, top, &o) else { continue };
        if let Some(s) = format_hit(&d) {
            return Some(s);
        }
    }
    None
}

// ---------------------------------------------------------------- definition

/// A place in a file: line (0-based) and column in characters.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
}

/// The canonical path of a loaded file.
pub(crate) fn file_path(files: &[SourceFile], f: usize) -> PathBuf {
    files[f].canon.clone()
}

/// Go to definition: parts, modules and interfaces (in the project, the
/// standard library or a converted KiCad library), pins and interfaces of a
/// part, signals, ports, nets and components of a module, files in `use`.
pub fn definition(ctx: &Ctx) -> Option<Place> {
    let items = parse(ctx.path, ctx.text);
    let o = name_at(&items, ctx.text, ctx.line, ctx.col)?;
    with_defs_at(ctx, true, |defs, files, fi| {
        let (f, name) = declaration(&resolve(&o, defs, files, fi)?, defs, files, fi)?;
        Some(place(files, f, name.as_ref()))
    })
    .flatten()
}

pub(crate) fn place(files: &[SourceFile], f: usize, name: Option<&Name>) -> Place {
    let (line, col) = name.map_or((0, 0), |n| (n.loc.line - 1, n.span().0));
    Place { path: file_path(files, f), line, col }
}

/// Where a target is declared: the file, and the name there (none for a
/// whole file). `fi`: the file the target was found in.
pub(crate) fn declaration(t: &Target, defs: &Defs, files: &[SourceFile], fi: usize) -> Option<(usize, Option<Name>)> {
    let def = |id: &DefId| {
        files[id.0].items.iter().find_map(|i| match i {
            Item::Part(p) if p.name == id.1 => Some(Def::Part(p)),
            Item::Interface(x) if x.name == id.1 => Some(Def::Interface(x)),
            Item::Module(m) if m.name == id.1 => Some(Def::Module(m)),
            _ => None,
        })
    };
    let at = |id: &DefId, n: &Name| Some((id.0, Some(n.clone())));
    let item = |id: &DefId| at(id, def(id)?.name());
    let signal = |id: &DefId, name: &str| match def(id) {
        Some(Def::Interface(i)) => match i.signals.iter().find(|(s, _)| *s == name) {
            Some((s, _)) => at(id, s),
            None => item(id),
        },
        _ => None,
    };
    match t {
        Target::File(f) => Some((*f, None)),
        Target::Def(id, _) => item(id),
        Target::Local(name, m, _) => Some((fi, Some(local_decl(m, name)?.clone()))),
        Target::Member(l, segs, name, _) => match (l, segs.as_slice()) {
            (Local::Comp(id), []) => {
                let p = defs.part(id)?;
                // an interface: where a composition declares it
                for d in p.lineage.iter().rev() {
                    if let Some(Def::Part(x)) = def(d)
                        && let Some(i) = x.ifaces.iter().find(|i| i.name == *name)
                    {
                        return at(d, &i.name);
                    }
                }
                // a pin: in the KiCad part at the root of the composition
                let root = p.lineage.first()?;
                let Some(Def::Part(x)) = def(root) else { return None };
                match x.pins.iter().find_map(|p| p.name.as_ref().filter(|n| *n == name)) {
                    Some(n) => at(root, n),
                    None => item(root),
                }
            }
            (Local::Comp(id), [iface]) => signal(&defs.part(id)?.ifaces.iter().find(|i| i.name == *iface)?.iface, name),
            (Local::Bundle(i), []) => signal(i, name),
            (Local::Mod(mid), []) => match def(mid) {
                Some(Def::Module(m)) => at(mid, &m.ports.iter().find(|(p, _)| p == name)?.0),
                _ => None,
            },
            _ => None,
        },
    }
}

enum Def<'a> {
    Part(&'a PartDef),
    Interface(&'a InterfaceDef),
    Module(&'a ModuleDef),
}

impl Def<'_> {
    fn name(&self) -> &Name {
        match self {
            Def::Part(p) => &p.name,
            Def::Interface(i) => &i.name,
            Def::Module(m) => &m.name,
        }
    }
}

/// Where a module-local name is declared: port, `net`, `x = ...`, `x: Part()`,
/// or the first use of an implicit net.
fn local_decl<'m>(m: &'m ModuleDef, name: &str) -> Option<&'m Name> {
    if let Some((p, _)) = m.ports.iter().find(|(p, _)| p == name) {
        return Some(p);
    }
    fn in_chain<'m>(c: &'m Chain, name: &str) -> Option<&'m Name> {
        c.elems.iter().find_map(|e| match e {
            Elem::Call(Some(n), _) if n == name => Some(n),
            Elem::Node(n) if n.base == name => Some(&n.base),
            Elem::Tuple(nodes, _) => nodes.iter().find(|n| n.base == name).map(|n| &n.base),
            Elem::Branch(b) => in_chain(b, name),
            _ => None,
        })
    }
    m.body.iter().find_map(|st| match st {
        Stmt::Net(names, _) => names.iter().find(|n| *n == name),
        Stmt::Bind(n, _, _) if n == name => Some(n),
        Stmt::Chain(c) => in_chain(c, name),
        _ => None,
    })
}

fn describe(defs: &Defs, id: &DefId, k: Kind) -> String {
    match k {
        Kind::Part => defs.part(id).map(|p| describe_part(defs, &p)).unwrap_or_default(),
        Kind::Module => defs.module(id).map(|m| format!("```weft\n{}\n```", module_signature(m))).unwrap_or_default(),
        Kind::Interface => defs
            .iface(id)
            .map(|i| {
                format!(
                    "```weft\ninterface {} {{ {} }}\n```\nin `{}`",
                    i.name,
                    i.signals.iter().map(|s| format!("{s};")).collect::<Vec<_>>().join(" "),
                    defs.file_label(id.0)
                )
            })
            .unwrap_or_default(),
    }
}

fn describe_part(defs: &Defs, p: &Part) -> String {
    let lineage: Vec<String> = p.lineage.iter().rev().map(|(f, n)| format!("{}::{n}", defs.file_label(*f))).collect();
    let mut s = format!("**{}**: part, symbol `{}`\n\n{}\n", p.name, p.lib_id, lineage.join(" ← "));
    let fields: Vec<String> =
        p.fields.iter().filter(|(k, v)| k != "datasheet" && !v.is_empty()).map(|(k, v)| format!("{k} `{v}`")).collect();
    if !fields.is_empty() {
        s.push_str(&format!("\n{}\n", fields.join(" · ")));
    }
    let groups = pin_groups(p);
    s.push_str(&format!("\n{} pins:\n", p.pins.len()));
    const MAX: usize = 40;
    for (label, nums, dir) in groups.iter().take(MAX) {
        if nums.len() == 1 && nums[0] == *label {
            s.push_str(&format!("- `{label}` *{dir}*\n"));
        } else {
            s.push_str(&format!("- `{label}` {} *{dir}*\n", nums.join(", ")));
        }
    }
    if groups.len() > MAX {
        s.push_str(&format!("- … {} more\n", groups.len() - MAX));
    }
    if !p.ifaces.is_empty() {
        s.push_str("\ninterfaces:\n");
        for i in &p.ifaces {
            let ty = defs.iface(&i.iface).map_or(String::new(), |f| f.name.clone());
            s.push_str(&format!("- `{}`: {ty} ({})\n", i.name, i.pins.join(", ")));
        }
    }
    if let Some(d) = p.field("datasheet").filter(|d| !d.is_empty() && *d != "~") {
        s.push_str(&format!("\n[datasheet]({d})\n"));
    }
    s
}

fn describe_member(defs: &Defs, locals: &BTreeMap<String, Local>, segs: &[String], name: &str) -> Option<String> {
    match (locals.get(&segs[0])?, &segs[1..]) {
        (Local::Comp(id), []) => {
            let p = defs.part(id)?;
            if let Some(i) = p.ifaces.iter().find(|i| i.name == name) {
                let f = defs.iface(&i.iface)?;
                let map: Vec<String> = f.signals.iter().zip(&i.pins).map(|(s, pin)| format!("`{s}` = `{pin}`")).collect();
                return Some(format!("`{}.{name}`: {} of `{}`\n\n{}", segs[0], f.name, p.name, map.join(" · ")));
            }
            let g = pin_groups(&p).into_iter().find(|(l, nums, _)| l == name || nums.iter().any(|n| n == name))?;
            Some(format!("`{}.{name}`: pin {} of `{}`, *{}*", segs[0], g.1.join(", "), p.name, g.2))
        }
        (Local::Comp(id), [iface]) => {
            let p = defs.part(id)?;
            let i = p.ifaces.iter().find(|i| &i.name == iface)?;
            let f = defs.iface(&i.iface)?;
            let k = f.signals.iter().position(|s| s == name)?;
            Some(format!("`{}.{iface}.{name}`: signal of {} = pin `{}` of `{}`", segs[0], f.name, i.pins[k], p.name))
        }
        (Local::Bundle(i), []) => Some(format!("`{}.{name}`: signal of {}", segs[0], defs.iface(i)?.name)),
        (Local::Mod(m), []) => {
            let m = defs.module(m)?;
            let (p, t) = m.ports.iter().find(|(p, _)| p == name)?;
            Some(format!("`{}.{p}`: port of `{}` ({})", segs[0], m.name, t.as_ref().map_or("net".into(), |t| t.join("::"))))
        }
        _ => None,
    }
}
