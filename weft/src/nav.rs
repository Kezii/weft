//! Navigation over the whole project, for the language server: references,
//! rename, signature help, document and workspace symbols, designators shown
//! inline. `ide.rs` resolves a single name; this file runs it over files.
//!
//! Identity of a name = where it is defined: two occurrences are the same
//! symbol when go-to-definition takes both to the same place. References are
//! the occurrences of the same word, in the project's own files, that resolve
//! there. Generated files (std, converted libraries) are never searched nor
//! edited.

use crate::compile::{self, Options};
use crate::elab::{self, Defs, Kind, SourceFile};
use crate::ide::{self, Ctx, Place, Texts};
use crate::parse::{self, Chain, Elem, Item, Stmt};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

/// A range on one line, columns in characters.
#[derive(Clone, PartialEq, Debug)]
pub struct Span {
    pub path: PathBuf,
    pub line: usize,
    pub s: usize,
    pub e: usize,
    /// Inside quotes (`u["D+"]`, `("D+", "D-")`).
    pub quoted: bool,
}

fn canon(p: &str) -> PathBuf {
    let p = PathBuf::from(p);
    p.canonicalize().unwrap_or(p)
}

/// Files under WEFT_HOME (std, converted libraries) are generated.
pub fn generated(p: &Path) -> bool {
    let home = crate::home::home();
    p.starts_with(home.canonicalize().unwrap_or(home))
}

/// Loads the project from its main source (else the file alone), with the
/// editor's buffers, and calls `f` with the index of ctx's file.
fn with_project<R>(ctx: &Ctx, f: impl FnOnce(&Defs, &[SourceFile], usize) -> R) -> Option<R> {
    let mut starts: Vec<PathBuf> = ctx.main.iter().map(|(m, _)| m.clone()).collect();
    starts.push(ctx.path.to_path_buf());
    let mut overlays = vec![ctx.opts.overlay.clone()];
    if let Some(g) = ctx.last_good {
        let mut o = ctx.opts.overlay.clone();
        o.insert(ctx.path.to_path_buf(), g.to_string());
        overlays.push(o);
    }
    for overlay in overlays {
        for start in &starts {
            let opts = Options { libs: ctx.opts.libs.clone(), overlay: overlay.clone(), ..Default::default() };
            let Ok(files) = compile::load(start, &opts) else { continue };
            let Some(fi) = files.iter().position(|f| canon(&f.path) == ctx.path) else { continue };
            let Ok(defs) = elab::collect(&files) else { continue };
            return Some(f(&defs, &files, fi));
        }
    }
    None
}

/// Occurrences of `name` in a text: as a word, or as a whole quoted string.
/// Comments are skipped. (line, start, end, quoted), columns in characters.
fn occurrences(text: &str, name: &str) -> Vec<(usize, usize, usize, bool)> {
    let mut out = Vec::new();
    let n: Vec<char> = name.chars().collect();
    for (li, l) in text.lines().enumerate() {
        if !l.contains(name) {
            continue;
        }
        let c: Vec<char> = l.chars().collect();
        let mut i = 0;
        while i < c.len() {
            if c[i] == '/' && c.get(i + 1) == Some(&'/') {
                break;
            }
            if c[i] == '"' {
                let mut j = i + 1;
                while j < c.len() && c[j] != '"' {
                    j += if c[j] == '\\' { 2 } else { 1 };
                }
                if j <= c.len() && c[i + 1..j.min(c.len())] == n[..] {
                    out.push((li, i + 1, j, true));
                }
                i = j + 1;
                continue;
            }
            if ide::is_word(c[i]) {
                let s = i;
                while i < c.len() && ide::is_word(c[i]) {
                    i += 1;
                }
                if c[s..i] == n[..] && !c[s].is_ascii_digit() {
                    out.push((li, s, i, false));
                }
                continue;
            }
            i += 1;
        }
    }
    out
}

pub struct Refs {
    /// The definition.
    pub def: Place,
    /// The word.
    pub name: String,
    pub spans: Vec<Span>,
}

/// Every occurrence of the name under the cursor, in the project's files.
pub fn references(ctx: &Ctx, include_decl: bool) -> Option<Refs> {
    let u = ide::under_cursor(ctx)?;
    with_project(ctx, |defs, files, fi| {
        let texts = Texts::new(ctx.opts, files);
        let def = ide::place_of(ctx, &u, defs, files, fi, &texts)?;
        let mut spans = Vec::new();
        for i in 0..files.len() {
            let path = texts.path(i);
            if generated(&path) {
                continue;
            }
            let text = texts.get(i);
            for (line, s, e, quoted) in occurrences(&text, &u.word) {
                let c = ctx.at(&path, &text, line, s);
                let Some(u2) = ide::under_cursor(&c) else { continue };
                if ide::place_of(&c, &u2, defs, files, i, &texts).as_ref() == Some(&def) {
                    spans.push(Span { path: path.clone(), line, s, e, quoted });
                }
            }
        }
        // the declaration (not found above when it is in a library)
        let at_def = def_span(&def, &u.word, &texts, files);
        spans.retain(|x| include_decl || at_def.as_ref().is_none_or(|d| !same_start(x, d)));
        if let Some(d) = at_def.filter(|_| include_decl) {
            if !spans.iter().any(|x| same_start(x, &d)) {
                spans.insert(0, d);
            }
        }
        Some(Refs { def, name: u.word.clone(), spans })
    })
    .flatten()
}

fn same_start(a: &Span, b: &Span) -> bool {
    a.path == b.path && a.line == b.line && a.s == b.s
}

/// The span of the name at its definition, if the name is written there (it
/// is not for a whole file, `use kicad::Device`).
fn def_span(def: &Place, name: &str, texts: &Texts, files: &[SourceFile]) -> Option<Span> {
    let i = (0..files.len()).find(|&i| texts.path(i) == def.path)?;
    let text = texts.get(i);
    let c: Vec<char> = ide::line_of(&text, def.line).chars().collect();
    let n = name.chars().count();
    let found: String = c.get(def.col..def.col + n)?.iter().collect();
    (found == name).then(|| Span {
        path: def.path.clone(),
        line: def.line,
        s: def.col,
        e: def.col + n,
        quoted: def.col > 0 && c[def.col - 1] == '"',
    })
}

// ---------------------------------------------------------------- rename

pub enum FileEdit {
    /// Replace these spans with the new name.
    Spans(Vec<Span>, String),
    /// Replace the whole file (weft.lock, bom.csv).
    Whole(String),
}

/// What can be renamed at the cursor: the span of the name, or why not.
pub fn prepare_rename(ctx: &Ctx) -> Result<Span, String> {
    let r = references(ctx, true).ok_or("nothing to rename here")?;
    check_renamable(&r)?;
    r.spans.into_iter().find(|s| s.path == ctx.path && s.line == ctx.line && s.s <= ctx.col && ctx.col <= s.e).ok_or_else(|| "nothing to rename here".into())
}

fn check_renamable(r: &Refs) -> Result<(), String> {
    if generated(&r.def.path) {
        return Err(format!("`{}` is defined in a generated file (standard library or converted KiCad library): it cannot be renamed", r.name));
    }
    if !r.spans.iter().any(|s| s.path == r.def.path && s.line == r.def.line && s.s == r.def.col) {
        return Err(format!("`{}` names a file: rename the file instead", r.name));
    }
    Ok(())
}

/// Renames the name under the cursor everywhere in the project. With a
/// project, the result is checked by elaborating it (it must still compile,
/// with the same components and nets: a rename must not merge two nets), and
/// weft.lock and bom.csv follow, so designators and BOM rows are kept.
pub fn rename(ctx: &Ctx, new: &str) -> Result<Vec<(PathBuf, FileEdit)>, String> {
    let r = references(ctx, true).ok_or("nothing to rename here")?;
    check_renamable(&r)?;
    if new == r.name {
        return Ok(Vec::new());
    }
    if new.is_empty() || new.chars().any(|c| c == '"' || c.is_whitespace()) {
        return Err(format!("`{new}` is not a valid name"));
    }
    if !ide::is_ident(new) && r.spans.iter().any(|s| !s.quoted) {
        return Err(format!("`{new}` is not an identifier: only a quoted pin name can be one"));
    }
    let mut by_file: BTreeMap<PathBuf, Vec<Span>> = BTreeMap::new();
    for s in &r.spans {
        by_file.entry(s.path.clone()).or_default().push(s.clone());
    }
    let read = |p: &Path| ctx.opts.overlay.get(p).cloned().unwrap_or_else(|| std::fs::read_to_string(p).unwrap_or_default());
    let mut edits: Vec<(PathBuf, FileEdit)> = Vec::new();
    let mut overlay = ctx.opts.overlay.clone();
    for (path, spans) in by_file {
        overlay.insert(path.clone(), apply(&read(&path), &spans, new));
        edits.push((path, FileEdit::Spans(spans, new.to_string())));
    }

    // check the result, and carry designators and BOM rows over
    let Some((main, top)) = &ctx.main else { return Ok(edits) };
    let Ok(before) = compile::design(main, top.as_deref(), ctx.opts) else {
        return Ok(edits); // nothing to compare with: a plain textual rename
    };
    let after_opts = Options {
        libs: ctx.opts.libs.clone(),
        ref_base: ctx.opts.ref_base,
        lock: ctx.opts.lock.as_ref().map(|l| crate::lock::Config { path: l.path.clone(), write: false }),
        overlay,
        ..Default::default()
    };
    let after = compile::design(main, top.as_deref(), &after_opts)
        .map_err(|e| format!("renaming `{}` to `{new}` would break the design: {}", r.name, e.msg))?;
    if !same_circuit(&before, &after) {
        return Err(format!("renaming `{}` to `{new}` would change the circuit: is `{new}` already used there?", r.name));
    }
    // components come out in the same order: pair them
    let mut ids: HashMap<&str, &str> = HashMap::new();
    let mut parts: BTreeMap<String, String> = BTreeMap::new();
    for (a, b) in before.comps.iter().zip(&after.comps) {
        if a.path != b.path {
            ids.insert(&a.path, &b.path);
        }
        if a.part != b.part {
            parts.insert(a.part.clone(), b.part.clone());
        }
    }
    if let Some(lock) = &ctx.opts.lock {
        let text = read(&lock.path);
        let mut changed = false;
        let mut out = String::new();
        for l in text.lines() {
            match l.split_once(char::is_whitespace) {
                Some((r, k)) if !l.starts_with('#') && ids.contains_key(k.trim()) => {
                    out.push_str(&format!("{r} {}\n", ids[k.trim()]));
                    changed = true;
                }
                _ => out.push_str(&format!("{l}\n")),
            }
        }
        if changed {
            edits.push((lock.path.clone(), FileEdit::Whole(out)));
        }
    }
    if let Some(bom) = &ctx.opts.bom {
        if let Some(out) = crate::bom::rename_parts(&read(&bom.path), &parts) {
            edits.push((bom.path.clone(), FileEdit::Whole(out)));
        }
    }
    Ok(edits)
}

/// The same components (in order) connected the same way: the nets of the
/// two designs pair one to one.
fn same_circuit(a: &elab::Design, b: &elab::Design) -> bool {
    if a.comps.len() != b.comps.len() || a.nets.len() != b.nets.len() {
        return false;
    }
    let mut fwd: HashMap<&str, &str> = HashMap::new();
    let mut back: HashMap<&str, &str> = HashMap::new();
    for (x, y) in a.comps.iter().zip(&b.comps) {
        if x.pins.len() != y.pins.len() || x.nc != y.nc {
            return false;
        }
        for ((px, nx), (py, ny)) in x.pins.iter().zip(&y.pins) {
            if px != py || *fwd.entry(nx).or_insert(ny) != ny.as_str() || *back.entry(ny).or_insert(nx) != nx.as_str() {
                return false;
            }
        }
    }
    true
}

/// The text with the spans replaced.
fn apply(text: &str, spans: &[Span], new: &str) -> String {
    let mut lines: Vec<String> = text.split('\n').map(str::to_string).collect();
    let mut sorted = spans.to_vec();
    sorted.sort_by_key(|s| std::cmp::Reverse((s.line, s.s)));
    for s in sorted {
        if let Some(l) = lines.get_mut(s.line) {
            let c: Vec<char> = l.chars().collect();
            *l = format!("{}{new}{}", c[..s.s].iter().collect::<String>(), c[s.e..].iter().collect::<String>());
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------- signature help

pub struct Signature {
    pub label: String,
    /// Parameters as (start, end) in characters of the label.
    pub params: Vec<(usize, usize)>,
    pub active: usize,
    pub doc: Option<String>,
}

/// Inside `Module(...)` or `Part(...)`: the ports or the fields, with the one
/// being written.
pub fn signature(ctx: &Ctx) -> Option<Signature> {
    let pre = ide::prefix(ctx);
    let (callee, open) = ide::open_call_at(&pre)?;
    let args: Vec<char> = pre.chars().skip(open + 1).collect();
    // top-level commas before the cursor, and the argument being written
    let (mut depth, mut commas, mut start, mut quoted) = (0i32, 0usize, 0usize, false);
    for (i, &c) in args.iter().enumerate() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' => depth += 1,
            ')' | ']' => depth -= 1,
            ',' if depth == 0 => {
                commas += 1;
                start = i + 1;
            }
            _ => {}
        }
    }
    let current: String = args[start..].iter().collect();
    let named = current.split_once('=').map(|(k, _)| k.trim().to_string()).filter(|k| ide::is_ident(k));
    let path: Vec<String> = callee.split("::").map(str::to_string).collect();
    ide::with_defs(ctx, |defs, _| {
        let (id, kind) = defs.lookup(0, &path)?;
        let (name, params, doc): (String, Vec<String>, Option<String>) = match kind {
            Kind::Module => {
                let m = defs.module(&id)?;
                let ps = m.ports.iter().map(|(p, t)| t.as_ref().map_or(p.clone(), |t| format!("{p}: {}", t.join("::")))).collect();
                (m.name.clone(), ps, None)
            }
            Kind::Part => {
                let p = defs.part(&id)?;
                let mut fields: Vec<String> = elab::INSTANCE_FIELDS.iter().map(|s| s.to_string()).collect();
                for (f, _) in &p.fields {
                    if !fields.contains(f) && f != "prefix" {
                        fields.push(f.clone());
                    }
                }
                let ps = fields.iter().enumerate().map(|(i, f)| if i == 0 { f.clone() } else { format!("{f} = …") }).collect();
                let value = p.field("value").filter(|v| !v.is_empty()).map(|v| format!(", default value `{v}`")).unwrap_or_default();
                (p.name.clone(), ps, Some(format!("part, symbol `{}`{value}", p.lib_id)))
            }
            Kind::Interface => return None,
        };
        let mut label = format!("{name}(");
        let mut offsets = Vec::new();
        for (i, p) in params.iter().enumerate() {
            if i > 0 {
                label.push_str(", ");
            }
            let s = label.chars().count();
            label.push_str(p);
            offsets.push((s, label.chars().count()));
        }
        label.push(')');
        let word = |p: &String| p.split([':', ' ']).next().unwrap_or("").to_string();
        let active = match &named {
            Some(n) => params.iter().position(|p| word(p) == *n).unwrap_or(params.len()),
            // a part takes one positional argument, its value
            None if kind == Kind::Part => if commas == 0 { 0 } else { params.len() },
            None => commas,
        };
        Some(Signature { label, params: offsets, active, doc })
    })
    .flatten()
}

// ---------------------------------------------------------------- symbols

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SymKind {
    Part,
    Interface,
    Module,
    Port,
    Net,
    Component,
    Instance,
    Signal,
    Iface,
}

pub struct Symbol {
    pub name: String,
    pub kind: SymKind,
    pub detail: Option<String>,
    /// The whole definition: lines, inclusive.
    pub first: usize,
    pub last: usize,
    /// The name: line and columns.
    pub line: usize,
    pub s: usize,
    pub e: usize,
    pub children: Vec<Symbol>,
}

fn sym(name: &str, kind: SymKind, detail: Option<String>, line: usize, s: usize) -> Symbol {
    let e = s + name.chars().count();
    Symbol { name: name.to_string(), kind, detail, first: line, last: line, line, s, e, children: Vec::new() }
}

/// The last line of the item starting at `line`: its closing `}` or `;`.
fn item_end(text: &str, line: usize) -> usize {
    let mut depth = 0i32;
    let mut opened = false;
    for (i, l) in text.lines().enumerate().skip(line) {
        let mut quoted = false;
        let c: Vec<char> = l.chars().collect();
        for (k, &ch) in c.iter().enumerate() {
            match ch {
                '"' => quoted = !quoted,
                _ if quoted => {}
                '/' if c.get(k + 1) == Some(&'/') => break,
                '{' | '(' => {
                    depth += 1;
                    opened |= ch == '{';
                }
                '}' | ')' => {
                    depth -= 1;
                    if depth == 0 && opened {
                        return i;
                    }
                }
                ';' if depth == 0 => return i,
                _ => {}
            }
        }
    }
    text.lines().count().saturating_sub(1)
}

/// The outline of a file (parsed with recovery, so it works while editing).
pub fn document_symbols(path: &Path, text: &str) -> Vec<Symbol> {
    let (items, _) = parse::parse_partial(text, &path.display().to_string());
    let line_of = |l: usize| ide::line_of(text, l);
    let at = |l: usize, name: &str, from: usize| -> usize {
        let line: String = line_of(l).chars().skip(from).collect();
        from + ide::find_word(&line, name).unwrap_or(0)
    };
    let mut out = Vec::new();
    for it in &items {
        let (name, kind, loc, detail) = match it {
            Item::Part(p) => {
                let base = match &p.base {
                    parse::PartBase::Kicad(s) => format!("kicad \"{s}\""),
                    parse::PartBase::Part(b) => b.join("::"),
                };
                (&p.name, SymKind::Part, &p.loc, Some(base))
            }
            Item::Interface(i) => (&i.name, SymKind::Interface, &i.loc, None),
            Item::Module(m) => (&m.name, SymKind::Module, &m.loc, Some(ide::module_signature(m))),
            Item::Use { .. } => continue,
        };
        let l = loc.line - 1;
        let mut s = sym(name, kind, detail, l, at(l, name, 0));
        s.last = item_end(text, l).max(l);
        let block_find = |name: &str| -> Option<(usize, usize)> {
            (l..=s.last).find_map(|i| {
                let skip = if i == l { s.e } else { 0 };
                let rest: String = line_of(i).chars().skip(skip).collect();
                ide::find_word(&rest, name).map(|c| (i, skip + c))
            })
        };
        match it {
            Item::Part(p) => {
                for d in &p.ifaces {
                    let li = d.loc.line - 1;
                    s.children.push(sym(&d.name, SymKind::Iface, Some(d.ty.join("::")), li, at(li, &d.name, 0)));
                }
            }
            Item::Interface(i) => {
                for (sig, _) in &i.signals {
                    if let Some((li, c)) = block_find(sig) {
                        s.children.push(sym(sig, SymKind::Signal, None, li, c));
                    }
                }
            }
            Item::Module(m) => {
                for (p, t) in &m.ports {
                    if let Some((li, c)) = ide::port_place(text, m, p) {
                        s.children.push(sym(p, SymKind::Port, t.as_ref().map(|t| t.join("::")), li, c));
                    }
                }
                let mut seen: Vec<String> = Vec::new();
                fn chain(c: &Chain, out: &mut Vec<(String, parse::Loc, String)>) {
                    for e in &c.elems {
                        match e {
                            Elem::Call(Some(n), call) => out.push((n.clone(), call.loc.clone(), call.callee.join("::"))),
                            Elem::Branch(b) => chain(b, out),
                            _ => {}
                        }
                    }
                }
                for st in &m.body {
                    let mut named: Vec<(String, parse::Loc, String, SymKind)> = Vec::new();
                    match st {
                        Stmt::Net(names, ty) => {
                            for (n, loc) in names {
                                named.push((n.clone(), loc.clone(), ty.as_ref().map_or("net".into(), |t| t.join("::")), SymKind::Net));
                            }
                        }
                        Stmt::Bind(n, call, loc) => named.push((n.clone(), loc.clone(), call.callee.join("::"), SymKind::Component)),
                        Stmt::Chain(c) => {
                            let mut v = Vec::new();
                            chain(c, &mut v);
                            named.extend(v.into_iter().map(|(n, l, t)| (n, l, t, SymKind::Component)));
                        }
                        Stmt::Nc(_) => {}
                    }
                    for (n, loc, ty, mut kind) in named {
                        if seen.contains(&n) {
                            continue;
                        }
                        seen.push(n.clone());
                        if kind == SymKind::Component && module_called(&items, &ty) {
                            kind = SymKind::Instance;
                        }
                        let li = loc.line - 1;
                        s.children.push(sym(&n, kind, Some(ty), li, at(li, &n, 0)));
                    }
                }
            }
            Item::Use { .. } => {}
        }
        out.push(s);
    }
    out
}

/// A module of this file (a guess for names from other files: modules are
/// capitalized like parts, so only local ones are told apart).
fn module_called(items: &[Item], callee: &str) -> bool {
    items.iter().any(|i| matches!(i, Item::Module(m) if m.name == callee))
}

pub struct WsSymbol {
    pub name: String,
    pub kind: SymKind,
    /// The namespace it is in.
    pub container: String,
    pub place: Place,
}

/// Parts, interfaces and modules whose name contains `query` (ignoring case):
/// the project's own first, then the libraries it uses.
pub fn workspace_symbols(main: &Path, opts: &Options, query: &str) -> Vec<WsSymbol> {
    const MAX: usize = 300;
    let Ok(files) = compile::load(main, opts) else { return Vec::new() };
    let texts = Texts::new(opts, &files);
    let q = query.to_lowercase();
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&i| generated(&texts.path(i)));
    let mut out = Vec::new();
    for i in order {
        for it in &files[i].items {
            let (name, kind, loc) = match it {
                Item::Part(p) => (&p.name, SymKind::Part, &p.loc),
                Item::Interface(x) => (&x.name, SymKind::Interface, &x.loc),
                Item::Module(m) => (&m.name, SymKind::Module, &m.loc),
                Item::Use { .. } => continue,
            };
            if !name.to_lowercase().contains(&q) {
                continue;
            }
            let text = texts.get(i);
            let l = loc.line - 1;
            let col = ide::find_word(ide::line_of(&text, l), name).unwrap_or(0);
            out.push(WsSymbol { name: name.clone(), kind, container: files[i].label.clone(), place: Place { path: texts.path(i), line: l, col } });
            if out.len() == MAX {
                return out;
            }
        }
    }
    out
}

// ---------------------------------------------------------------- designators

/// An inline hint: a designator after the call that creates the component(s),
/// or a type after a member (`u.VIN: PowerIn`, `u.i2c: I2c`).
pub struct Hint {
    pub is_type: bool,
    pub line: usize,
    pub col: usize,
    pub label: String,
    /// Every designator, when the label is cut.
    pub tooltip: Option<String>,
}

/// Designators per file, as the next build assigns them (weft.lock read, not
/// written). A call inside a module used n times creates n components.
pub fn designators(main: &Path, top: Option<&str>, opts: &Options) -> HashMap<PathBuf, Vec<Hint>> {
    let mut out: HashMap<PathBuf, Vec<Hint>> = HashMap::new();
    let Ok(d) = compile::design(main, top, opts) else { return out };
    let mut at: BTreeMap<(PathBuf, usize, usize), Vec<String>> = BTreeMap::new();
    for c in &d.comps {
        at.entry((canon(&c.loc.file), c.loc.line - 1, c.loc.col - 1)).or_default().push(c.ref_.clone());
    }
    let mut texts: HashMap<PathBuf, String> = HashMap::new();
    for ((path, line, col), mut refs) in at {
        let text = texts
            .entry(path.clone())
            .or_insert_with(|| opts.overlay.get(&path).cloned().unwrap_or_else(|| std::fs::read_to_string(&path).unwrap_or_default()));
        let (line, col) = call_end(text, line, col);
        refs.sort_by_key(|r| crate::bom::ref_order(r));
        const SHOWN: usize = 4;
        let (label, tooltip) = if refs.len() > SHOWN {
            (format!("{} +{}", refs[..SHOWN - 1].join(" "), refs.len() - (SHOWN - 1)), Some(refs.join(" ")))
        } else {
            (refs.join(" "), None)
        };
        out.entry(path).or_default().push(Hint { is_type: false, line, col, label, tooltip });
    }
    out
}

/// After the call starting at (line, col): its closing `)`, or the callee.
fn call_end(text: &str, line: usize, col: usize) -> (usize, usize) {
    let lines: Vec<Vec<char>> = text.lines().map(|l| l.chars().collect()).collect();
    let Some(first) = lines.get(line) else { return (line, col) };
    let mut c = col;
    while c < first.len() && (ide::is_word(first[c]) || first[c] == ':') {
        c += 1;
    }
    let mut k = c;
    while k < first.len() && first[k] == ' ' {
        k += 1;
    }
    if first.get(k) != Some(&'(') {
        return (line, c);
    }
    let (mut depth, mut quoted) = (0i32, false);
    let mut l = line;
    while l < lines.len() {
        let start = if l == line { k } else { 0 };
        for (i, &ch) in lines[l].iter().enumerate().skip(start) {
            match ch {
                '"' => quoted = !quoted,
                _ if quoted => {}
                '(' => depth += 1,
                ')' => {
                    depth -= 1;
                    if depth == 0 {
                        return (l, i + 1);
                    }
                }
                _ => {}
            }
        }
        l += 1;
    }
    (line, c)
}

/// Types of the members used in a file's modules: the direction of a pin
/// (`u.VIN: PowerIn`), the interface of a part interface (`u.i2c: I2c`).
pub fn member_types(ctx: &Ctx) -> Vec<Hint> {
    ide::with_defs(ctx, |defs, files| {
        let mut out = Vec::new();
        for it in &files[0].items {
            let Item::Module(m) = it else { continue };
            let locals = ide::module_locals(defs, 0, m);
            let first = m.loc.line - 1;
            for li in first..=item_end(ctx.text, first) {
                let c: Vec<char> = ide::line_of(ctx.text, li).chars().collect();
                let mut i = 0;
                while i < c.len() {
                    if c[i] == '/' && c.get(i + 1) == Some(&'/') {
                        break;
                    }
                    if c[i] == '"' {
                        i += 1;
                        while i < c.len() && c[i] != '"' {
                            i += 1;
                        }
                        i += 1;
                        continue;
                    }
                    if !ide::is_word(c[i]) || (i > 0 && (ide::is_word(c[i - 1]) || c[i - 1] == '.')) {
                        i += 1;
                        continue;
                    }
                    // a base name, then `.member` or `["member"]`
                    let s = i;
                    while i < c.len() && ide::is_word(c[i]) {
                        i += 1;
                    }
                    let base: String = c[s..i].iter().collect();
                    let (member, end) = if c.get(i) == Some(&'.') {
                        let ms = i + 1;
                        let mut e = ms;
                        while e < c.len() && ide::is_word(c[e]) {
                            e += 1;
                        }
                        (c[ms..e].iter().collect::<String>(), e)
                    } else if c.get(i) == Some(&'[') && c.get(i + 1) == Some(&'"') {
                        let ms = i + 2;
                        let Some(q) = c[ms..].iter().position(|&x| x == '"') else { continue };
                        let e = ms + q + 2; // past `"]`
                        (c[ms..ms + q].iter().collect::<String>(), e.min(c.len()))
                    } else {
                        continue;
                    };
                    i = end;
                    // `u.i2c.scl`: a signal, no type to show
                    if c.get(end) == Some(&'.') || member.is_empty() {
                        continue;
                    }
                    let Some(ide::Local::Comp(id)) = locals.get(&base) else { continue };
                    let Some(p) = defs.part(id) else { continue };
                    let label = if let Some(f) = p.ifaces.iter().find(|f| f.name == member) {
                        defs.iface(&f.iface).map(|x| x.name.clone())
                    } else {
                        p.pins.iter().find(|x| x.name.as_deref() == Some(&member) || x.number == member).map(|x| x.dir.clone())
                    };
                    if let Some(l) = label {
                        out.push(Hint { is_type: true, line: li, col: end, label: format!(": {l}"), tooltip: None });
                    }
                }
            }
        }
        out
    })
    .unwrap_or_default()
}
