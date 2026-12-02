//! Completion and hover, for the language server (`lsp.rs` speaks the
//! protocol, this file knows the language).
//!
//! The context comes from the text before the cursor (`use kicad::`, `u.`,
//! `footprint = "`, inside a part body, ...). The meaning comes from the
//! compiler's own name resolution, run on the buffer with the cursor's line
//! blanked (the line being typed rarely parses), or else on the last version
//! of the file that loaded.

use crate::compile::{self, Options};
use crate::elab::{self, DefId, Defs, Kind, Part, SourceFile};
use crate::home;
use crate::parse::{Call, Chain, Elem, Item, ModuleDef, Stmt};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Fields every part instance accepts (besides its own).
pub(crate) const COMMON_FIELDS: [&str; 3] = ["value", "footprint", "datasheet"];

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
    /// The project's bom.csv, if any.
    pub bom: Option<PathBuf>,
    /// The project's main source and top module, if any.
    pub main: Option<(PathBuf, Option<String>)>,
}

impl<'a> Ctx<'a> {
    /// The same context on another file and position.
    pub(crate) fn at<'b>(&'b self, path: &'b Path, text: &'b str, line: usize, col: usize) -> Ctx<'b> {
        Ctx { path, text, line, col, opts: self.opts, last_good: None, bom: None, main: self.main.clone() }
    }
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
    let (depth, item, _) = enclosing_full(ctx);
    (depth, item)
}

/// `enclosing`, plus the module whose header (before its `{`) the cursor is in.
pub(crate) fn enclosing_full(ctx: &Ctx) -> (usize, Option<(String, String)>, Option<String>) {
    let mut depth = 0usize;
    let mut item: Option<(String, String)> = None;
    let mut braced = false;
    for (li, l) in ctx.text.lines().enumerate().take(ctx.line + 1) {
        let chars: Vec<char> = l.chars().collect();
        let end = if li == ctx.line { ctx.col.min(chars.len()) } else { chars.len() };
        if depth == 0 {
            let t = l.trim_start();
            for kw in ["module", "part", "interface"] {
                if let Some(rest) = t.strip_prefix(kw).filter(|r| r.starts_with(char::is_whitespace)) {
                    let name: String = rest.trim_start().chars().take_while(|c| is_word(*c)).collect();
                    item = Some((kw.to_string(), name));
                    braced = false;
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
                braced = true;
            } else if c == '}' {
                depth = depth.saturating_sub(1);
            }
            i += 1;
        }
    }
    let header = match &item {
        Some((kw, name)) if depth == 0 && !braced && kw == "module" => Some(name.clone()),
        _ => None,
    };
    (depth, if depth > 0 { item } else { None }, header)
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

/// Loads the file (cursor line blanked, else the last good text) and calls
/// `f` with the resolved definitions; file 0 is this file.
pub(crate) fn with_defs<R>(ctx: &Ctx, f: impl FnOnce(&Defs, &[SourceFile]) -> R) -> Option<R> {
    let blank: String = ctx
        .text
        .lines()
        .enumerate()
        .map(|(i, l)| if i == ctx.line { "" } else { l })
        .collect::<Vec<_>>()
        .join("\n");
    let mut texts = vec![blank];
    if let Some(g) = ctx.last_good {
        texts.push(g.to_string());
    }
    for t in texts {
        let mut overlay = ctx.opts.overlay.clone();
        overlay.insert(ctx.path.to_path_buf(), t);
        let opts = Options { libs: ctx.opts.libs.clone(), overlay, ..Default::default() };
        let Ok(files) = compile::load(ctx.path, &opts) else { continue };
        let Ok(defs) = elab::collect(&files) else { continue };
        return Some(f(&defs, &files));
    }
    None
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
    let typed = |ty: &Option<Vec<String>>| match ty {
        None => Some(Local::Net),
        Some(t) => match defs.lookup(fi, t) {
            Some((id, Kind::Interface)) => Some(Local::Bundle(id)),
            Some((id, Kind::Part)) => Some(Local::Comp(id)),
            _ => None,
        },
    };
    for (p, ty) in &m.ports {
        if let Some(l) = typed(ty) {
            out.insert(p.clone(), l);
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
                        out.insert(n.clone(), l);
                    }
                }
                Elem::Node(n) if n.subs.is_empty() => {
                    out.entry(n.base.clone()).or_insert(Local::Net);
                }
                Elem::Branch(b) => chain(b, out, call_kind),
                _ => {}
            }
        }
    }
    for st in &m.body {
        match st {
            Stmt::Net(names, ty) => {
                for (n, _) in names {
                    if let Some(l) = typed(&ty.clone()) {
                        out.insert(n.clone(), l);
                    }
                }
            }
            Stmt::Bind(n, call, _) => {
                if let Some(l) = call_kind(call) {
                    out.insert(n.clone(), l);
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

pub(crate) fn is_ident(s: &str) -> bool {
    s.starts_with(|c: char| c.is_alphabetic() || c == '_') && s.chars().all(is_word)
}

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
        return done(
            ["use", "part", "interface", "module"].iter().map(|k| CItem::new(*k, CKind::Keyword)).collect(),
        );
    }
    let Some((kw, name)) = item else { return done(Vec::new()) };

    // ---- after a single `:`: a type (`port: T`, `net x: T`, `iface x: T`,
    // `name: Part(...)`) or, in a pin declaration, a direction
    let before_word = pre.trim_end_matches(is_word).trim_end();
    let type_pos = before_word.ends_with(':') && !before_word.ends_with("::");
    if type_pos && kw == "part" && (t.starts_with("pin ") || t.starts_with("pins ")) {
        return done(elab::DIRS.iter().map(|d| CItem::new(*d, CKind::Keyword).detail("pin direction")).collect());
    }

    let r = with_defs(ctx, |defs, files| {
        if type_pos {
            let kinds: &[Kind] = if kw == "part" { &[Kind::Interface] } else { &[Kind::Interface, Kind::Part] };
            return callables(defs, "", kinds);
        }
        match kw.as_str() {
            "part" => part_body(defs, files, &name),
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
        Some((lib, _)) => stock_symbols(lib)
            .into_iter()
            .map(|s| CItem::new(format!("{lib}:{s}"), CKind::Part).replace_from(start))
            .collect(),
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
fn file_items(path: &Path) -> Vec<(String, String)> {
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
    let segs: Vec<String> =
        head.split("::").map(|s| s.trim().trim_matches('"').to_string()).filter(|s| !s.is_empty()).collect();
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
                    if p.extension().is_some_and(|x| x == "weft") && p != ctx.path {
                        if let Some(s) = p.file_stem() {
                            v.push(CItem::new(s.to_string_lossy(), CKind::File).detail("file in this directory"));
                        }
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
                file_items(&f)
                    .into_iter()
                    .map(|(k, n)| CItem::new(n, item_kind(&k)).detail(format!("{k} in kicad::{lib}")))
                    .collect()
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
    let mut v: Vec<CItem> = defs
        .visible(0)
        .into_iter()
        .filter(|(_, k, _)| kinds.contains(k))
        .map(|(n, k, id)| def_item(defs, &id, &n, k))
        .collect();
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
            None => p.clone(),
        })
        .collect();
    format!("module {}({})", m.name, ports.join(", "))
}

fn part_body(defs: &Defs, _files: &[SourceFile], name: &str) -> Vec<CItem> {
    let mut v: Vec<CItem> = ["pin", "pins", "iface"].iter().map(|k| CItem::new(*k, CKind::Keyword)).collect();
    let mut fields: Vec<String> = COMMON_FIELDS.iter().map(|s| s.to_string()).collect();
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
                let mut fields: Vec<String> = COMMON_FIELDS.iter().map(|s| s.to_string()).collect();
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
            Local::Mod(m) => CItem::new(n.clone(), CKind::Net).detail(defs.module(m).map_or(String::new(), |m| m.name.clone())),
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
        defs.iface(i).map_or(Vec::new(), |f| f.signals.iter().map(|s| CItem::new(s.clone(), CKind::Pin).detail(format!("signal of {}", f.name))).collect())
    };
    match (locals.get(&segs[0]), &segs[1..]) {
        (Some(Local::Comp(id)), []) => {
            let Some(p) = defs.part(id) else { return Vec::new() };
            let mut v: Vec<CItem> = pin_groups(p)
                .into_iter()
                .map(|(l, nums, dir)| pin_item(&l, format!("{} {dir}", if nums.len() > 1 { format!("pins {}", nums.join(", ")) } else { format!("pin {}", nums[0]) })))
                .collect();
            for i in &p.ifaces {
                let ty = defs.iface(&i.iface).map_or(String::new(), |f| f.name.clone());
                v.push(CItem::new(i.name.clone(), CKind::Interface).detail(format!("{ty} ({})", i.pins.join(", "))));
            }
            v
        }
        (Some(Local::Comp(id)), [iface]) => defs
            .part(id)
            .and_then(|p| p.ifaces.iter().find(|i| &i.name == iface))
            .map(|i| signals(&i.iface))
            .unwrap_or_default(),
        (Some(Local::Bundle(i)), []) => signals(i),
        (Some(Local::Mod(m)), []) => defs.module(m).map_or(Vec::new(), |m| {
            m.ports.iter().map(|(p, t)| CItem::new(p.clone(), CKind::Net).detail(t.as_ref().map_or("net".into(), |t| t.join("::")))).collect()
        }),
        _ => Vec::new(),
    }
}

// ---------------------------------------------------------------- hover

/// What is under the cursor.
pub(crate) struct Under {
    pub chars: Vec<char>,
    /// The word: chars[s..e].
    pub s: usize,
    pub e: usize,
    pub word: String,
    /// With any `Ns::` before it.
    pub path: Vec<String>,
    /// Inside `["..."]` (a pin name that is not an identifier), or a quoted
    /// pin in a part's `pin`/`iface` line.
    pub in_brackets: bool,
}

pub(crate) fn under_cursor(ctx: &Ctx) -> Option<Under> {
    let chars: Vec<char> = line_of(ctx.text, ctx.line).chars().collect();
    if ctx.col > chars.len() {
        return None;
    }
    let mut s = ctx.col;
    let mut e = ctx.col;
    // inside a string: `u["D+"]`
    let quotes = chars[..s].iter().filter(|&&c| c == '"').count();
    if quotes % 2 == 1 {
        let open = chars[..s].iter().rposition(|&c| c == '"')?;
        let line: String = chars.iter().collect();
        let t = line.trim_start();
        let pin_line = t.starts_with("iface ") || t.starts_with("pin ") || t.starts_with("pins ");
        if open == 0 || !(chars[open - 1] == '[' || pin_line) {
            return None;
        }
        let close = open + 1 + chars[open + 1..].iter().position(|&c| c == '"')?;
        let word: String = chars[open + 1..close].iter().collect();
        return Some(Under { chars, s: open + 1, e: close, path: vec![word.clone()], word, in_brackets: true });
    }
    while s > 0 && is_word(chars[s - 1]) {
        s -= 1;
    }
    while e < chars.len() && is_word(chars[e]) {
        e += 1;
    }
    if s == e {
        return None;
    }
    let word: String = chars[s..e].iter().collect();
    let mut ps = s;
    while ps >= 2 && chars[ps - 1] == ':' && chars[ps - 2] == ':' {
        let mut j = ps - 2;
        while j > 0 && (is_word(chars[j - 1]) || chars[j - 1] == '"') {
            j -= 1;
        }
        if j == ps - 2 {
            break;
        }
        ps = j;
    }
    let path = chars[ps..e].iter().collect::<String>().split("::").map(|x| x.trim_matches('"').to_string()).collect();
    Some(Under { chars, s, e, word, path, in_brackets: false })
}

/// What a name under the cursor refers to.
pub(crate) enum Target<'d> {
    Def(DefId, Kind),
    /// A whole file: `use kicad::Device;`.
    File(usize),
    /// A name local to a module: port, net, component, module instance.
    Local(String, &'d ModuleDef, Local),
    /// `base.seg...name`: a member of a local.
    Member(Local, Vec<String>, String, String),
}

/// `fi`: the index of ctx's file in `files`.
pub(crate) fn target<'d>(ctx: &Ctx, u: &Under, defs: &Defs, files: &'d [SourceFile], fi: usize) -> Option<Target<'d>> {
    let line: String = u.chars.iter().collect();
    // `use` lines: the path up to the word names a file or an item
    if let Some(rest) = line.trim_start().strip_prefix("use ") {
        let offset = line.len() - rest.len();
        let upto: String = u.chars[..u.e].iter().collect::<String>()[offset..].to_string();
        let (base, last) = match upto.rfind('{') {
            Some(b) => (upto[..b].trim_end_matches(':').to_string(), u.word.clone()),
            None => match upto.rsplit_once("::") {
                Some((a, _)) => (a.to_string(), u.word.clone()),
                None => (String::new(), u.word.clone()),
            },
        };
        let seg = |p: &str| -> Vec<String> { p.split("::").map(|x| x.trim().trim_matches('"').to_string()).filter(|x| !x.is_empty()).collect() };
        let mut full = seg(&base);
        full.push(last.clone());
        if let Some(i) = files.iter().position(|f| f.label == full.join("::")) {
            return Some(Target::File(i));
        }
        let fi = files.iter().position(|f| f.label == seg(&base).join("::"))?;
        let (_, k) = defs.items_of(fi).into_iter().find(|(n, _)| *n == last)?;
        return Some(Target::Def((fi, last), k));
    }
    let (depth, item, header) = enclosing_full(ctx);
    // a port in a module's header
    if let Some(m) = header.as_deref().and_then(|h| module_def(files, fi, h)) {
        if m.ports.iter().any(|(p, _)| *p == u.word) {
            let l = module_locals(defs, fi, m).get(&u.word)?.clone();
            return Some(Target::Local(u.word.clone(), m, l));
        }
    }
    let before: String = u.chars[..u.s].iter().collect();
    let after: String = u.chars[u.e..].iter().collect();
    if let (Some((kw, name)), true) = (&item, depth > 0) {
        // a signal declared in an interface
        if kw == "interface" {
            let id = (fi, name.clone());
            if defs.iface(&id).is_some_and(|i| i.signals.contains(&u.word)) {
                return Some(Target::Member(Local::Bundle(id), Vec::new(), u.word.clone(), String::new()));
            }
        }
        // in a part: its pins and interfaces, and the signals of a named map
        if kw == "part" && u.path.len() == 1 {
            let id = (fi, name.clone());
            if let Some(p) = defs.part(&id) {
                let named_arg = after.trim_start().starts_with('=') && before.trim_end().ends_with(['(', ',']);
                let t = before.trim_start();
                if named_arg && t.starts_with("iface ") {
                    let ty = t.split_once(':').map(|(_, r)| r.split('=').next().unwrap_or("").trim().to_string())?;
                    let path: Vec<String> = ty.split("::").map(str::to_string).collect();
                    let (iid, _) = defs.lookup(fi, &path)?;
                    return Some(Target::Member(Local::Bundle(iid), Vec::new(), u.word.clone(), String::new()));
                }
                let pin = p.pins.iter().any(|x| x.name.as_deref() == Some(&u.word) || x.number == u.word);
                if pin || p.ifaces.iter().any(|i| i.name == u.word) {
                    return Some(Target::Member(Local::Comp(id), Vec::new(), u.word.clone(), String::new()));
                }
            }
        }
    }
    let module = match (&item, depth) {
        (Some((kw, name)), d) if kw == "module" && d > 0 => module_def(files, fi, name),
        _ => None,
    };
    if let Some(m) = module {
        let locals = module_locals(defs, fi, m);
        // `Module(port = ...)`: a port of the module called
        let named_arg = !u.in_brackets
            && after.trim_start().starts_with('=')
            && !after.trim_start().starts_with("==")
            && before.trim_end().ends_with(['(', ',']);
        if named_arg {
            if let Some(callee) = open_call(&before) {
                let path: Vec<String> = callee.split("::").map(str::to_string).collect();
                return match defs.lookup(fi, &path)? {
                    (id, Kind::Module) => Some(Target::Member(Local::Mod(id), Vec::new(), u.word.clone(), String::new())),
                    _ => None,
                };
            }
        }
        let member = if u.in_brackets {
            // `u["D+"]`: the node before the `[`
            before.strip_suffix("[\"").and_then(|b| member_chain(&format!("{b}."))).map(|(segs, _, _)| segs)
        } else {
            member_chain(&format!("{before}{}", u.word)).map(|(segs, _, _)| segs)
        };
        if let Some(segs) = member {
            let l = locals.get(&segs[0])?.clone();
            return Some(Target::Member(l, segs[1..].to_vec(), u.word.clone(), segs[0].clone()));
        }
        if u.path.len() == 1 {
            if let Some(l) = locals.get(&u.word) {
                return Some(Target::Local(u.word.clone(), m, l.clone()));
            }
        }
    }
    let (id, k) = defs.lookup(fi, &u.path)?;
    Some(Target::Def(id, k))
}

pub fn hover(ctx: &Ctx) -> Option<String> {
    let u = under_cursor(ctx)?;
    with_defs(ctx, |defs, files| {
        match target(ctx, &u, defs, files, 0)? {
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
                if k == Kind::Part && u.chars.get(u.e) == Some(&'(') {
                    if let Some(row) = bom_row(ctx, defs, &id, &u) {
                        text.push_str(&row);
                    }
                }
                Some(text)
            }
        }
    })
    .flatten()
}

/// The bom.csv row of a part call `Part(value, ...)` under the cursor.
fn bom_row(ctx: &Ctx, defs: &Defs, id: &DefId, u: &Under) -> Option<String> {
    let arg: String = u.chars[u.e + 1..].iter().take_while(|c| **c != ',' && **c != ')').collect();
    let value = arg.trim().trim_matches('"');
    let value = if value.is_empty() || value.contains('=') {
        defs.part(id).and_then(|p| p.field("value")).unwrap_or("").to_string()
    } else {
        value.to_string()
    };
    let part = defs.part(id)?.name.clone();
    let cells = crate::bom::row(ctx.bom.as_ref()?, &part, &value)?;
    let shown: Vec<String> =
        cells.iter().filter(|(h, c)| !c.is_empty() && h != "part" && h != "value").map(|(h, c)| format!("{h} `{c}`")).collect();
    Some(format!("\n\n**bom.csv** `{part} {value}`: {}", shown.join(" · ")))
}

// ---------------------------------------------------------------- definition

/// A place in a file: line (0-based) and column in characters.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
}

/// File texts by index, read once (the editor's buffer wins over the disk).
pub(crate) struct Texts<'a> {
    opts: &'a Options,
    files: &'a [SourceFile],
    cache: RefCell<HashMap<usize, Rc<String>>>,
}

impl<'a> Texts<'a> {
    pub(crate) fn new(opts: &'a Options, files: &'a [SourceFile]) -> Self {
        Texts { opts, files, cache: RefCell::new(HashMap::new()) }
    }
    pub(crate) fn path(&self, f: usize) -> PathBuf {
        let p = PathBuf::from(&self.files[f].path);
        p.canonicalize().unwrap_or(p)
    }
    pub(crate) fn get(&self, f: usize) -> Rc<String> {
        if let Some(t) = self.cache.borrow().get(&f) {
            return t.clone();
        }
        let p = self.path(f);
        let t = Rc::new(self.opts.overlay.get(&p).cloned().unwrap_or_else(|| std::fs::read_to_string(&p).unwrap_or_default()));
        self.cache.borrow_mut().insert(f, t.clone());
        t
    }
}

/// Go to definition: parts, modules and interfaces (in the project, the
/// standard library or a converted KiCad library), pins and interfaces of a
/// part, signals, ports, nets and components of a module, files in `use`.
pub fn definition(ctx: &Ctx) -> Option<Place> {
    let u = under_cursor(ctx)?;
    with_defs(ctx, |defs, files| place_of(ctx, &u, defs, files, 0, &Texts::new(ctx.opts, files))).flatten()
}

/// Where the name `u` (in ctx's file, index `fi`) is defined.
pub(crate) fn place_of(ctx: &Ctx, u: &Under, defs: &Defs, files: &[SourceFile], fi: usize, texts: &Texts) -> Option<Place> {
    let place = |f: usize, line: usize, col: usize| Place { path: texts.path(f), line, col };
    // the definition of an item, on its name
    let item_place = |id: &DefId| -> Option<Place> {
        let loc = item_loc(files, id)?;
        let text = texts.get(id.0);
        let l = loc.line - 1;
        let col = find_word(line_of(&text, l), &id.1).unwrap_or(loc.col - 1);
        Some(place(id.0, l, col))
    };
    // the first line of an item's block matching `pred` (returns the column)
    let in_item = |id: &DefId, pred: &dyn Fn(&str) -> Option<usize>| -> Option<Place> {
        let loc = item_loc(files, id)?;
        let text = texts.get(id.0);
        for (i, l) in text.lines().enumerate().skip(loc.line - 1) {
            if i > loc.line - 1 && l.starts_with('}') {
                break;
            }
            if let Some(c) = pred(l) {
                return Some(place(id.0, i, c));
            }
        }
        None
    };
    let decl = |kw: &'static str, name: String| {
        move |l: &str| {
            let t = l.trim_start();
            let rest = t.strip_prefix(kw)?.strip_prefix(' ')?.trim_start();
            let (tok, quote): (String, usize) = if let Some(r) = rest.strip_prefix('"') {
                (r.chars().take_while(|c| *c != '"').collect(), 1)
            } else {
                (rest.chars().take_while(|c| is_word(*c)).collect(), 0)
            };
            (tok == name).then(|| l[..l.len() - rest.len()].chars().count() + quote)
        }
    };
    let signal_decl = |name: String| {
        move |l: &str| {
            let t = l.trim_start();
            let tok: String = t.chars().take_while(|c| is_word(*c)).collect();
            (tok == name && t[tok.len()..].trim_start().starts_with([';', ':'])).then(|| l[..l.len() - t.len()].chars().count())
        }
    };
    match target(ctx, u, defs, files, fi)? {
        Target::File(f) => Some(place(f, 0, 0)),
        Target::Def(id, _) => item_place(&id),
        Target::Local(name, m, _) => local_place(ctx, m, &name).map(|(line, col)| Place { path: ctx.path.to_path_buf(), line, col }),
        Target::Member(l, segs, name, _) => match (l, segs.as_slice()) {
            (Local::Comp(id), []) => {
                let p = defs.part(&id)?;
                // an interface: where a composition declares it
                for def in p.lineage.iter().rev() {
                    if let Some(pl) = in_item(def, &decl("iface", name.clone())) {
                        return Some(pl);
                    }
                }
                // a pin: in the KiCad part at the root of the composition
                let root = p.lineage.first()?;
                in_item(root, &decl("pin", name.clone())).or_else(|| item_place(root))
            }
            (Local::Comp(id), [iface]) => {
                let i = defs.part(&id)?.ifaces.iter().find(|i| i.name == *iface)?.iface.clone();
                in_item(&i, &signal_decl(name)).or_else(|| item_place(&i))
            }
            (Local::Bundle(i), []) => in_item(&i, &signal_decl(name)).or_else(|| item_place(&i)),
            (Local::Mod(mid), []) => {
                let m = defs.module(&mid)?;
                let text = texts.get(mid.0);
                port_place(&text, m, &name).map(|(line, col)| place(mid.0, line, col))
            }
            _ => None,
        },
    }
}

pub(crate) fn item_loc<'f>(files: &'f [SourceFile], id: &DefId) -> Option<&'f crate::parse::Loc> {
    files[id.0].items.iter().find_map(|i| match i {
        Item::Part(p) if p.name == id.1 => Some(&p.loc),
        Item::Interface(x) if x.name == id.1 => Some(&x.loc),
        Item::Module(m) if m.name == id.1 => Some(&m.loc),
        _ => None,
    })
}

/// Column of `word` as a whole word in `line`.
pub(crate) fn find_word(line: &str, word: &str) -> Option<usize> {
    let chars: Vec<char> = line.chars().collect();
    let w: Vec<char> = word.chars().collect();
    (0..chars.len().saturating_sub(w.len()) + 1).find(|&i| {
        chars[i..].starts_with(&w)
            && (i == 0 || !is_word(chars[i - 1]))
            && chars.get(i + w.len()).is_none_or(|c| !is_word(*c))
    })
}

/// A port in a module's header (which may span lines, up to its `{`).
pub(crate) fn port_place(text: &str, m: &ModuleDef, name: &str) -> Option<(usize, usize)> {
    for (i, l) in text.lines().enumerate().skip(m.loc.line - 1) {
        let head = l.split('{').next().unwrap_or("");
        let skip = if i == m.loc.line - 1 { head.find('(').map_or(head.len(), |p| p + 1) } else { 0 };
        if let Some(c) = find_word(&head[skip..], name) {
            return Some((i, head[..skip].chars().count() + c));
        }
        if l.contains('{') {
            break;
        }
    }
    None
}

/// Where a module-local name is declared: port, `net`, `x = ...`, `x: Part()`,
/// or the first use of an implicit net.
fn local_place(ctx: &Ctx, m: &ModuleDef, name: &str) -> Option<(usize, usize)> {
    if m.ports.iter().any(|(p, _)| p == name) {
        return port_place(ctx.text, m, name);
    }
    fn in_chain(c: &Chain, name: &str) -> Option<crate::parse::Loc> {
        for e in &c.elems {
            match e {
                Elem::Call(Some(n), call) if n == name => return Some(call.loc.clone()),
                Elem::Node(n) if n.base == name => return Some(n.loc.clone()),
                Elem::Tuple(nodes, _) => {
                    if let Some(n) = nodes.iter().find(|n| n.base == name) {
                        return Some(n.loc.clone());
                    }
                }
                Elem::Branch(b) => {
                    if let Some(l) = in_chain(b, name) {
                        return Some(l);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let loc = m.body.iter().find_map(|st| match st {
        Stmt::Net(names, _) => names.iter().find(|(n, _)| n == name).map(|(_, l)| l.clone()),
        Stmt::Bind(n, _, l) if n == name => Some(l.clone()),
        Stmt::Chain(c) => in_chain(c, name),
        _ => None,
    })?;
    let l = loc.line - 1;
    // `x: Part()` points at the callee: look for the name on that line
    let col = find_word(line_of(ctx.text, l), name).unwrap_or(loc.col - 1);
    Some((l, col))
}

fn describe(defs: &Defs, id: &DefId, k: Kind) -> String {
    match k {
        Kind::Part => defs.part(id).map(|p| describe_part(defs, p)).unwrap_or_default(),
        Kind::Module => defs.module(id).map(|m| format!("```weft\n{}\n```", module_signature(m))).unwrap_or_default(),
        Kind::Interface => defs
            .iface(id)
            .map(|i| format!("```weft\ninterface {} {{ {} }}\n```\nin `{}`", i.name, i.signals.iter().map(|s| format!("{s};")).collect::<Vec<_>>().join(" "), defs.file_label(id.0)))
            .unwrap_or_default(),
    }
}

fn describe_part(defs: &Defs, p: &Part) -> String {
    let lineage: Vec<String> = p.lineage.iter().rev().map(|(f, n)| format!("{}::{n}", defs.file_label(*f))).collect();
    let mut s = format!("**{}**: part, symbol `{}`\n\n{}\n", p.name, p.lib_id, lineage.join(" ← "));
    let fields: Vec<String> = p
        .fields
        .iter()
        .filter(|(k, v)| k != "datasheet" && !v.is_empty())
        .map(|(k, v)| format!("{k} `{v}`"))
        .collect();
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
            let g = pin_groups(p).into_iter().find(|(l, nums, _)| l == name || nums.iter().any(|n| n == name))?;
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
