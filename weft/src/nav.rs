//! Navigation over the whole project, for the language server: references,
//! rename, signature help, document and workspace symbols, designators shown
//! inline. `ide.rs` resolves a single name; this file runs it over files.
//!
//! Identity of a name = where it is declared: two names are the same symbol
//! when go-to-definition takes both to the same place. References are the
//! names of the project's own files (from their syntax trees) that resolve
//! there. Generated files (std, converted libraries) are never searched nor
//! edited.

use crate::compile::{self, Options};
use crate::elab::{self, Defs, Kind, SourceFile};
use crate::ide::{self, Ctx, Place, Role};
use crate::parse::{self, Elem, Item, Name, Stmt};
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
    crate::home::generated(p)
}

/// Loads the project from its main source (else the file alone), with the
/// editor's buffers, and calls `f` with the index of ctx's file.
fn with_project<R>(ctx: &Ctx, f: impl FnOnce(&Defs, &[SourceFile], usize) -> R) -> Option<R> {
    if let Some(files) = ctx.loaded
        && let Some(fi) = files.iter().position(|f| f.canon == ctx.path)
        && let Ok(defs) = elab::collect(files)
    {
        return Some(f(&defs, files, fi));
    }
    let mut starts: Vec<PathBuf> = ctx.main.iter().cloned().collect();
    starts.push(ctx.path.to_path_buf());
    let mut overlays = vec![ctx.opts.overlay.clone()];
    if let Some(g) = ctx.last_good {
        let mut o = ctx.opts.overlay.clone();
        o.insert(ctx.path.to_path_buf(), g.to_string());
        overlays.push(o);
    }
    for overlay in overlays {
        for start in &starts {
            let opts = Options {
                libs: ctx.opts.libs.clone(),
                cache: ctx.opts.cache.clone(),
                overlay: overlay.clone(),
                bom: ctx.opts.bom.clone(),
                ..Default::default()
            };
            let Ok(files) = compile::load(start, &opts) else { continue };
            let Some(fi) = files.iter().position(|f| f.canon == ctx.path) else { continue };
            let Ok(defs) = elab::collect(&files) else { continue };
            return Some(f(&defs, &files, fi));
        }
    }
    None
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
    let items = ide::parse(ctx.path, ctx.text);
    let o = ide::name_at(&items, ctx.text, ctx.line, ctx.col)?;
    with_project(ctx, |defs, files, fi| {
        // A file-local `use ... as Alias` is scoped to this file (and can be
        // renamed even when its target lives in a generated library). Namespace
        // aliases (`use a as X;`) and item aliases (`use a::Foo as X;`) occupy
        // separate lookup tables, so match on `is_ns`.
        let target = ide::resolve(&o, defs, files, fi)?;
        let decl = ide::declaration(&target, defs, files, fi)?;
        let target_def = ide::place(files, decl.0, decl.1.as_ref());
        let mut texts: HashMap<PathBuf, (String, crate::diag::LineIndex)> = HashMap::new();

        let is_ns_target = matches!(target, ide::Target::File(_));
        let is_alias_occ = |x: &ide::Occ, is_ns: bool| match x.role {
            Role::UseAlias(..) => true,
            Role::Path(p, 0, _) => (p.len() > 1) == is_ns,
            _ => false,
        };
        let local_item = !is_ns_target
            && items.iter().any(|it| match it {
                Item::Part(p) => p.name == o.name.text,
                Item::Interface(i) => i.name == o.name.text,
                Item::Module(m) => m.name == o.name.text,
                Item::Netclass(nc) => nc.name == o.name.text,
                Item::Use { .. } | Item::Bom(_) => false,
            });
        if is_alias_occ(&o, is_ns_target)
            && !local_item
            && let Some(alias_name) = ide::alias_decl(&items, files, &o.name.text, is_ns_target)
        {
            let path = ide::file_path(files, fi);
            let def = ide::place(files, fi, Some(alias_name));
            let (src, idx) = file_text(&mut texts, ctx, &path);
            let at_def = span_in(&path, alias_name, src, idx);
            let mut spans: Vec<Span> = ide::names(&items)
                .iter()
                .filter(|x| x.name.text == o.name.text && is_alias_occ(x, is_ns_target))
                .filter(|x| {
                    let d = ide::resolve(x, defs, files, fi).and_then(|t| ide::declaration(&t, defs, files, fi));
                    d.is_some_and(|(f, n)| ide::place(files, f, n.as_ref()) == target_def)
                })
                .map(|x| span_in(&path, x.name, src, idx))
                .collect();
            spans.sort_by_key(|s| (s.line, s.s));
            spans.retain(|x| include_decl || *x != at_def);
            if include_decl && !spans.contains(&at_def) {
                spans.insert(0, at_def);
            }
            return Some(Refs { def, name: o.name.text.clone(), spans });
        }

        let def = target_def;
        let mut spans = Vec::new();
        for i in 0..files.len() {
            let path = ide::file_path(files, i);
            if generated(&path) {
                continue;
            }
            // this file as in the editor, even when the project loaded with its last good text
            let names = ide::names(if i == fi { &items } else { &files[i].items });
            let (src, idx) = file_text(&mut texts, ctx, &path);
            let mut found: Vec<Span> = names
                .iter()
                .filter(|x| x.name.text == o.name.text)
                .filter(|x| {
                    let d = ide::resolve(x, defs, files, i).and_then(|t| ide::declaration(&t, defs, files, i));
                    d.is_some_and(|(f, n)| ide::place(files, f, n.as_ref()) == def)
                })
                .map(|x| span_in(&path, x.name, src, idx))
                .collect();
            found.sort_by_key(|s| (s.line, s.s));
            spans.extend(found);
        }
        // the declaration (not found above when it is in a library), only if it
        // actually names this symbol (not a fallback to a part name for an unnamed pin)
        let at_def = decl.1.as_ref().filter(|n| n.text == o.name.text).map(|n| {
            let (src, idx) = file_text(&mut texts, ctx, &def.path);
            span_in(&def.path, n, src, idx)
        });
        spans.retain(|x| include_decl || at_def.as_ref().is_none_or(|d| x != d));
        if let Some(d) = at_def.filter(|_| include_decl)
            && !spans.contains(&d)
        {
            spans.insert(0, d);
        }
        Some(Refs { def, name: o.name.text.clone(), spans })
    })
    .flatten()
}

fn file_text<'a>(
    texts: &'a mut HashMap<PathBuf, (String, crate::diag::LineIndex)>,
    ctx: &Ctx,
    p: &Path,
) -> &'a (String, crate::diag::LineIndex) {
    texts.entry(p.to_path_buf()).or_insert_with(|| {
        let t = if p == ctx.path {
            ctx.text.to_string()
        } else {
            ctx.opts.overlay.get(p).cloned().unwrap_or_else(|| std::fs::read_to_string(p).unwrap_or_default())
        };
        let idx = crate::diag::LineIndex::new(&t);
        (t, idx)
    })
}

fn span_in(path: &Path, n: &Name, src: &str, idx: &crate::diag::LineIndex) -> Span {
    let (s, e) = n.span_in(src, idx);
    Span { path: path.to_path_buf(), line: n.loc.line - 1, s, e, quoted: n.quoted }
}

// ---------------------------------------------------------------- rename

pub enum FileEdit {
    /// Replace these spans with the new name.
    Spans(Vec<Span>, String),
    /// Replace the whole file (weft.lock).
    Whole(String),
}

/// What can be renamed at the cursor: the span of the name, or why not.
pub fn prepare_rename(ctx: &Ctx) -> Result<Span, String> {
    let r = references(ctx, true).ok_or("nothing to rename here")?;
    check_renamable(&r)?;
    r.spans
        .into_iter()
        .find(|s| s.path == ctx.path && s.line == ctx.line && s.s <= ctx.col && ctx.col <= s.e)
        .ok_or_else(|| "nothing to rename here".into())
}

fn check_renamable(r: &Refs) -> Result<(), String> {
    if generated(&r.def.path) {
        return Err(format!(
            "`{}` is defined in a generated file (standard library or converted KiCad library): it cannot be renamed",
            r.name
        ));
    }
    if !r.spans.iter().any(|s| s.path == r.def.path && s.line == r.def.line && s.s == r.def.col) {
        return Err(format!("`{}` cannot be renamed (not a named declaration)", r.name));
    }
    Ok(())
}

/// Renames the name under the cursor everywhere in the project. With a
/// project, the result is checked by elaborating it (it must still compile,
/// with the same components and nets: a rename must not merge two nets), and
/// weft.lock follows, so designators are kept. The BOM file is a source file:
/// its part names are references like any other.
pub fn rename(ctx: &Ctx, new: &str) -> Result<Vec<(PathBuf, FileEdit)>, String> {
    let r = references(ctx, true).ok_or("nothing to rename here")?;
    check_renamable(&r)?;
    if new == r.name {
        return Ok(Vec::new());
    }
    if new.is_empty() || new.chars().any(|c| c == '"' || c == '\\' || c.is_whitespace()) {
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

    // check the result, and carry designators over
    let Some(main) = &ctx.main else { return Ok(edits) };
    let targets: Vec<Option<&str>> =
        if ctx.opts.tops.is_empty() { vec![None] } else { ctx.opts.tops.iter().map(|t| t.as_deref()).collect() };
    let mut before_designs = Vec::new();
    for top in &targets {
        let o = ctx.opts.for_target(*top, false);
        let Ok(d) = compile::design(main, *top, &o) else {
            return Ok(edits); // nothing to compare with: a plain textual rename
        };
        before_designs.push((*top, d));
    }
    let mut after_base = ctx.opts.clone();
    after_base.overlay = overlay;
    after_base.entries = None;
    let mut ids: HashMap<String, String> = HashMap::new();
    for (top, before) in &before_designs {
        let after_opts = after_base.for_target(*top, false);
        let after = compile::design(main, *top, &after_opts)
            .map_err(|e| format!("renaming `{}` to `{new}` would break the design: {}", r.name, e.msg))?;
        if !same_circuit(before, &after) {
            return Err(format!("renaming `{}` to `{new}` would change the circuit: is `{new}` already used there?", r.name));
        }
        // components come out in the same order: pair them (lock applies to Root)
        if top.is_none() {
            for (a, b) in before.comps.iter().zip(&after.comps) {
                if a.path != b.path {
                    ids.insert(a.path.clone(), b.path.clone());
                }
            }
        }
    }
    if !ids.is_empty()
        && let Some(lock) = &ctx.opts.lock
    {
        let text = read(&lock.path);
        let mut changed = false;
        let mut out = String::new();
        for l in text.lines() {
            match l.trim_start().split_once(char::is_whitespace) {
                Some((r, k)) if !l.trim_start().starts_with('#') && ids.contains_key(k.trim()) => {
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
            if s.s <= s.e && s.e <= c.len() {
                *l = format!("{}{new}{}", c[..s.s].iter().collect::<String>(), c[s.e..].iter().collect::<String>());
            }
        }
    }
    lines.join("\n")
}

// ---------------------------------------------------------------- signature help

pub struct Signature {
    pub label: String,
    /// Parameters as (start, end) in characters of the label.
    pub params: Vec<(usize, usize)>,
    pub active: Option<usize>,
    pub doc: Option<String>,
}

/// Inside `Module(...)` or `Part(...)` (single- or multi-line): the ports or
/// the fields, with the one being written.
pub fn signature(ctx: &Ctx) -> Option<Signature> {
    let (callee, args_str) = ide::open_call_context(ctx)?;
    let args: Vec<char> = args_str.chars().collect();
    // top-level commas before the cursor, and the argument being written
    let (mut depth, mut commas, mut start, mut quoted, mut escape) = (0i32, 0usize, 0usize, false, false);
    for (i, &c) in args.iter().enumerate() {
        if escape {
            escape = false;
            continue;
        }
        match c {
            '\\' if quoted => escape = true,
            '"' => quoted = !quoted,
            '\n' => quoted = false,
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
        let (name, params, is_part, doc): (String, Vec<String>, bool, Option<String>) = match defs.lookup(0, &path) {
            Some((id, Kind::Module)) => {
                let m = defs.module(&id)?;
                let ps = m.ports.iter().map(|p| p.display()).collect();
                (m.name.to_string(), ps, false, None)
            }
            Some((id, Kind::Part)) => {
                let p = defs.part(&id)?;
                let mut fields: Vec<String> = elab::INSTANCE_FIELDS.iter().map(|s| s.to_string()).collect();
                for (f, _) in &p.fields {
                    if !fields.contains(f) && f != "prefix" {
                        fields.push(f.clone());
                    }
                }
                let ps = fields.iter().enumerate().map(|(i, f)| if i == 0 { f.clone() } else { format!("{f} = …") }).collect();
                let value = p.field("value").filter(|v| !v.is_empty()).map(|v| format!(", default value `{v}`")).unwrap_or_default();
                (p.name.clone(), ps, true, Some(format!("part, symbol `{}`{value}", p.lib_id)))
            }
            Some((_, Kind::Interface | Kind::Netclass)) => return None,
            None if path.len() == 1 => {
                let (ps, d): (&[&str], &str) = match path[0].as_str() {
                    "near" => (&["subject", "target", "max = 3.0mm"], "placement proximity constraint"),
                    "match" => (&["signals...", "tol = 1.0mm", "name = \"...\""], "length/delay match group"),
                    "keep_away" => (&["aggressor", "victim", "gap"], "crosstalk/noise clearance gap"),
                    "flow" => (&["stage1", "stage2...", "name = \"...\""], "ordered flow-through chain"),
                    "kelvin" => (&["sense_pin", "target"], "dedicated Kelvin sense path"),
                    "swappable" => (&["pins_or_diffpairs...", "name = \"...\""], "pin or DiffPair polarity swap group"),
                    _ => return None,
                };
                (path[0].clone(), ps.iter().map(|s| (*s).to_string()).collect(), false, Some(d.to_string()))
            }
            None => return None,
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
        let word = |p: &String| {
            let p = p.strip_prefix("const ").unwrap_or(p);
            p.split([':', ' ', '[', '.']).next().unwrap_or("").to_string()
        };
        let active = match &named {
            Some(n) => params.iter().position(|p| word(p) == *n),
            // a part takes one positional argument, its value
            None if is_part => (commas == 0).then_some(0),
            None => (commas < params.len()).then_some(commas),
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

fn sym(name: &Name, kind: SymKind, detail: Option<String>) -> Symbol {
    let (s, e) = name.span();
    let line = name.loc.line - 1;
    Symbol { name: name.text.clone(), kind, detail, first: line, last: line, line, s, e, children: Vec::new() }
}

/// The outline of a file (parsed with recovery, so it works while editing).
pub fn document_symbols(path: &Path, text: &str) -> Vec<Symbol> {
    let items = ide::parse(path, text);
    let mut out = Vec::new();
    for it in &items {
        if let Item::Bom(b) = it {
            // one entry per line: `C(100nF)`
            for e in &b.entries {
                let Some(n) = e.part.names.last() else { continue };
                let fields: Vec<String> = e.fields.iter().map(|(k, v)| format!("{k} = {v}")).collect();
                let mut s = sym(n, SymKind::Part, Some(fields.join(", ")));
                let mut args = Vec::new();
                if let Some(v) = &e.value {
                    args.push(v.clone());
                }
                for (k, v) in &e.selectors {
                    args.push(format!("{k} = {v}"));
                }
                if !args.is_empty() {
                    s.name = format!("{}({})", e.part.join("::"), args.join(", "));
                }
                out.push(s);
            }
            continue;
        }
        let (name, kind, loc, end, detail) = match it {
            Item::Part(p) => {
                let base = match &p.base {
                    parse::PartBase::Kicad(s) => format!("kicad \"{s}\""),
                    parse::PartBase::Part(b) => b.join("::"),
                };
                (&p.name, SymKind::Part, &p.loc, &p.end, Some(base))
            }
            Item::Interface(i) => (&i.name, SymKind::Interface, &i.loc, &i.end, None),
            Item::Netclass(nc) => (&nc.name, SymKind::Interface, &nc.loc, &nc.end, Some("netclass".into())),
            Item::Module(m) => (&m.name, SymKind::Module, &m.loc, &m.end, Some(ide::module_signature(m))),
            Item::Use { .. } | Item::Bom(_) => continue,
        };
        let mut s = sym(name, kind, detail);
        s.first = loc.line - 1;
        s.last = (end.line - 1).max(s.first);
        match it {
            Item::Part(p) => s.children.extend(p.ifaces.iter().map(|d| {
                let mut detail = d.ty.as_ref().map_or_else(|| "net".into(), |t| t.join("::"));
                if let Some(n) = &d.len {
                    detail = format!("{detail}[{}]", n.show());
                }
                sym(&d.name, SymKind::Iface, Some(detail))
            })),
            Item::Interface(i) => s.children.extend(i.signals.iter().map(|sig| {
                let mut detail = sig.ty.as_ref().map(|t| t.join("::"));
                if let Some(n) = &sig.len {
                    let base = detail.unwrap_or_else(|| "net".into());
                    detail = Some(format!("{base}[{}]", n.show()));
                }
                sym(&sig.name, SymKind::Signal, detail)
            })),
            Item::Module(m) => {
                for pd in &m.ports {
                    s.children.push(sym(&pd.name, SymKind::Port, Some(pd.detail())));
                }
                let mut named: Vec<(&Name, String, SymKind)> = Vec::new();
                for st in &m.body {
                    match st {
                        Stmt::Net { decls, ty, ty_len } => {
                            let base = ty.as_ref().map_or_else(|| "net".into(), |t| t.join("::"));
                            for d in decls {
                                let detail = match d.len.as_ref().or(ty_len.as_ref()) {
                                    Some(n) => format!("{base}[{}]", n.show()),
                                    None => base.clone(),
                                };
                                named.push((&d.name, detail, SymKind::Net));
                            }
                        }
                        Stmt::Bind { name, len, call, .. } => {
                            let base = call.callee.join("::");
                            let detail = match len {
                                Some(n) => format!("{base}[{}]", n.show()),
                                None => base,
                            };
                            named.push((name, detail, SymKind::Component));
                        }
                        Stmt::Chain(c) => c.walk(&mut |e| {
                            if let Elem::Call(Some(n), call) = e {
                                named.push((n, call.callee.join("::"), SymKind::Component));
                            }
                        }),
                        Stmt::Nc(_) => {}
                    }
                }
                let mut seen: Vec<&str> = Vec::new();
                for (n, ty, mut kind) in named {
                    if seen.contains(&n.as_str()) {
                        continue;
                    }
                    seen.push(n);
                    let base_ty = ty.split('[').next().unwrap_or(&ty);
                    if kind == SymKind::Component && module_called(&items, base_ty) {
                        kind = SymKind::Instance;
                    }
                    s.children.push(sym(n, kind, Some(ty)));
                }
            }
            Item::Use { .. } | Item::Bom(_) | Item::Netclass(_) => {}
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
    let Ok(files) = compile::load(main, opts) else { return Vec::new() };
    workspace_symbols_from(&files, query)
}

pub fn workspace_symbols_from(files: &[SourceFile], query: &str) -> Vec<WsSymbol> {
    const MAX: usize = 300;
    let q = query.to_lowercase();
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&i| generated(&ide::file_path(files, i)));
    let mut out = Vec::new();
    for i in order {
        for it in files[i].items.iter() {
            let (name, kind) = match it {
                Item::Part(p) => (&p.name, SymKind::Part),
                Item::Interface(x) => (&x.name, SymKind::Interface),
                Item::Netclass(nc) => (&nc.name, SymKind::Interface),
                Item::Module(m) => (&m.name, SymKind::Module),
                Item::Use { .. } | Item::Bom(_) => continue,
            };
            if !name.to_lowercase().contains(&q) {
                continue;
            }
            out.push(WsSymbol {
                name: name.text.clone(),
                kind,
                container: files[i].label.clone(),
                place: ide::place(files, i, Some(name)),
            });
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
pub fn designators(main: &Path, opts: &Options) -> HashMap<PathBuf, Vec<Hint>> {
    let targets: Vec<Option<&str>> = if opts.tops.is_empty() { vec![None] } else { opts.tops.iter().map(|t| t.as_deref()).collect() };
    let mut designs = Vec::new();
    for top in targets {
        let o = opts.for_target(top, false);
        if let Ok(d) = compile::design(main, top, &o) {
            designs.push(d);
        }
    }
    designators_from(&designs)
}

/// Designator and BOM-hit inlay hints from already-elaborated designs.
pub fn designators_from(designs: &[elab::Design]) -> HashMap<PathBuf, Vec<Hint>> {
    let mut out: HashMap<PathBuf, Vec<Hint>> = HashMap::new();
    let mut at: BTreeMap<(PathBuf, usize, usize), Vec<String>> = BTreeMap::new();
    let mut bom_at: BTreeMap<(PathBuf, usize, usize), Vec<String>> = BTreeMap::new();
    for d in designs {
        // after the `)` (or `]` for `[A, K]`) of the call
        for c in &d.comps {
            at.entry((canon(&c.end.file), c.end.line - 1, c.end.col)).or_default().push(c.ref_.clone());
        }
        for (end, refs) in &d.bom_hits {
            bom_at.entry((canon(&end.file), end.line - 1, end.col)).or_default().extend(refs.iter().cloned());
        }
    }
    const SHOWN: usize = 4;
    let cut = |refs: &[String]| {
        if refs.len() > SHOWN {
            (format!("{} +{}", refs[..SHOWN - 1].join(" "), refs.len() - (SHOWN - 1)), Some(refs.join(" ")))
        } else {
            (refs.join(" "), None)
        }
    };
    for ((path, line, col), mut refs) in at {
        refs.sort_by_key(|r| crate::bom::ref_order(r));
        let (label, tooltip) = cut(&refs);
        out.entry(path).or_default().push(Hint { is_type: false, line, col, label, tooltip });
    }
    // BOM entries: how many components they match, and which
    for ((path, line, col), mut refs) in bom_at {
        refs.sort_by_key(|r| crate::bom::ref_order(r));
        let (label, tooltip) = cut(&refs);
        let label = format!("{}× {label}", refs.len());
        out.entry(path).or_default().push(Hint { is_type: false, line, col, label, tooltip });
    }
    out
}

/// Types of the members used in a file's modules: the direction of a pin
/// (`u.VIN: PowerIn`), the interface of a part interface (`u.i2c: I2c`).
pub fn member_types(ctx: &Ctx) -> Vec<Hint> {
    let items = ide::parse(ctx.path, ctx.text);
    let idx = crate::diag::LineIndex::new(ctx.text);
    ide::with_defs_at(ctx, true, |defs, _, fi| {
        let mut out = Vec::new();
        for it in &items {
            let Item::Module(m) = it else { continue };
            let locals = ide::module_locals(defs, fi, m);
            for o in ide::module_names(m) {
                // `u.i2c.scl`: a signal, no type to show
                let Role::Member(_, node, 0) = o.role else { continue };
                if node.subs.len() != 1 {
                    continue;
                }
                let Some(ide::Local::Comp(id) | ide::Local::CompArray(id, _)) = locals.get(node.base.as_str()) else { continue };
                let Some(p) = defs.part(id) else { continue };
                let member = &o.name.text;
                let label = match p.ifaces.iter().find(|f| f.name == *member) {
                    Some(f) => Some(defs.shape_name(&f.shape)),
                    None => p.lookup(member).first().and_then(|num| p.pins.iter().find(|x| &x.number == num)).map(|x| x.dir.clone()),
                };
                if let Some(l) = label {
                    // after `.name`, or after `["name"]` on the same line (using real byte spans)
                    let col = if o.name.quoted && !o.name.loc.span.is_empty() {
                        let after = o.name.loc.span.end as usize;
                        let line_rest = ctx.text.get(after..).map_or("", |s| s.split('\n').next().unwrap_or(""));
                        let close_br = line_rest.find(']').map_or(after, |i| after + i + 1);
                        idx.line_col(ctx.text, close_br as u32).1
                    } else {
                        o.name.span_in(ctx.text, &idx).1 + if o.name.quoted { 2 } else { 0 }
                    };
                    out.push(Hint { is_type: true, line: o.name.loc.line - 1, col, label: format!(": {l}"), tooltip: None });
                }
            }
        }
        out
    })
    .unwrap_or_default()
}
