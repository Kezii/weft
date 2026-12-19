//! AST name extraction, module-local typing, and semantic resolution for
//! hover, go-to-definition, references, rename, and inlay hints.

use super::Place;
use crate::ast::{self, Arg, Call, Elem, IfaceMap, InterfaceDef, Item, ModuleDef, Name, Node, PartBase, PartDef, Stmt, UseKind};
use crate::diag::LineIndex;
use crate::elab::{DefId, Defs, Kind, SourceFile};
use crate::parse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a name means inside a module.
#[derive(Clone)]
pub(crate) enum Local {
    Net,
    Bundle(DefId),
    Comp(DefId),
    Mod(DefId),
}

/// Every local binding in `m` (ports, explicit nets, named calls, and implicit
/// nets appearing in chains, tuples, `nc`, and call arguments).
pub(crate) fn module_locals(defs: &Defs, fi: usize, m: &ModuleDef) -> BTreeMap<String, Local> {
    let mut out = BTreeMap::new();
    let typed = |ty: &Option<ast::Path>| match ty {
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
    for st in &m.body {
        if let Stmt::Net(names, ty) = st {
            for n in names {
                if let Some(l) = typed(ty) {
                    out.insert(n.to_string(), l);
                }
            }
        }
    }
    let call_kind = |c: &Call| match defs.lookup(fi, &c.callee) {
        Some((id, Kind::Part)) => Some(Local::Comp(id)),
        Some((id, Kind::Module)) => Some(Local::Mod(id)),
        _ => None,
    };
    m.for_each_call(|name, call| {
        if let Some(n) = name
            && let Some(l) = call_kind(call)
        {
            out.insert(n.to_string(), l);
        }
    });
    // Visit implicit nets in chains/tuples/nc and in *module* call arguments
    // (bare-identifier arguments to Part calls are text values like `LED(RED)`, not nets).
    m.for_each_node_where(
        |c| matches!(defs.lookup(fi, &c.callee), Some((_, Kind::Module))),
        |n| {
            if n.subs.is_empty() {
                out.entry(n.base.to_string()).or_insert(Local::Net);
            }
        },
    );
    out
}

pub(crate) fn module_def<'d>(files: &'d [SourceFile], fi: usize, name: &str) -> Option<&'d ModuleDef> {
    files[fi].items.iter().find_map(|i| match i {
        Item::Module(m) if m.name == name => Some(m),
        _ => None,
    })
}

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
    Path(&'a ast::Path, usize, Option<&'a Call>),
    /// Segment `i` of a `use` path; `i == len`: a name of its `{...}` list.
    Use(&'a ast::Path, usize),
    /// Explicit `as <alias>` in a `use` item: `None` for `use a::b as x;`,
    /// `Some(orig)` for `use a::b::{orig as x};`.
    UseAlias(&'a ast::Path, Option<&'a Name>),
    /// A name local to a module: port, net, component, module instance.
    Local(&'a ModuleDef),
    /// `node.subs[i]`: a member of a local.
    Member(&'a ModuleDef, &'a Node, usize),
    /// `Callee(name = ...)`.
    Arg(&'a ast::Path),
    /// Pin name inside `Part(...)[left, right]`.
    CallEnd(&'a Call),
    /// A signal declared in an interface.
    Signal(&'a InterfaceDef),
    /// A pin or an interface of a part, in its body.
    PartMember(&'a PartDef),
    /// `iface x: T = (sig = ...)`: a signal of T.
    MapSignal(&'a ast::Path),
}

pub(crate) struct Occ<'a> {
    pub name: &'a Name,
    pub role: Role<'a>,
}

/// Whether `alias` was explicitly written via `as` (distinct span from `orig`).
fn is_explicit_alias(orig: Option<&Name>, alias: &Name) -> bool {
    orig.is_none_or(|o| alias.loc.span != o.loc.span || alias.loc.line != o.loc.line || alias.loc.col != o.loc.col)
}

/// If `name` is introduced in `items` by an explicit `use ... as <name>`,
/// matching namespace aliases when `is_ns` is true or item aliases when `is_ns`
/// is false, returns that alias declaration `Name`.
pub(crate) fn alias_decl<'a>(items: &'a [Item], files: &[SourceFile], name: &str, is_ns: bool) -> Option<&'a Name> {
    for it in items {
        let Item::Use { path, kind, .. } = it else { continue };
        match kind {
            UseKind::Name(alias) if alias.text == name && is_explicit_alias(path.names.last(), alias) => {
                let full = path.join("::");
                let decl_is_ns = files.iter().any(|f| f.label == full);
                if decl_is_ns == is_ns {
                    return Some(alias);
                }
            }
            UseKind::Names(v) if !is_ns => {
                for (orig, alias) in v {
                    if alias.text == name && is_explicit_alias(Some(orig), alias) {
                        return Some(alias);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// Every name written in the items, with its role.
pub(crate) fn names(items: &[Item]) -> Vec<Occ<'_>> {
    let mut out = Vec::new();
    for it in items {
        match it {
            Item::Use { path, kind, .. } => {
                out.extend(path.names.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Use(path, i) }));
                match kind {
                    UseKind::Name(alias) if is_explicit_alias(path.names.last(), alias) => {
                        out.push(Occ { name: alias, role: Role::UseAlias(path, None) });
                    }
                    UseKind::Names(v) => {
                        for (name, alias) in v {
                            out.push(Occ { name, role: Role::Use(path, path.len()) });
                            if is_explicit_alias(Some(name), alias) {
                                out.push(Occ { name: alias, role: Role::UseAlias(path, Some(name)) });
                            }
                        }
                    }
                    _ => {}
                }
            }
            Item::Part(d) => {
                out.push(Occ { name: &d.name, role: Role::Item(Kind::Part) });
                if let PartBase::Part(b) = &d.base {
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

fn path_names<'a>(out: &mut Vec<Occ<'a>>, p: &'a ast::Path, call: Option<&'a Call>) {
    out.extend(p.names.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Path(p, i, call) }));
}

/// The names of a module: header and body.
pub(crate) fn module_names<'a>(m: &'a ModuleDef) -> Vec<Occ<'a>> {
    let mut out = Vec::new();
    let push_local = |out: &mut Vec<Occ<'a>>, name: &'a Name| out.push(Occ { name, role: Role::Local(m) });
    let push_node = |out: &mut Vec<Occ<'a>>, n: &'a Node| {
        out.push(Occ { name: &n.base, role: Role::Local(m) });
        out.extend(n.subs.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Member(m, n, i) }));
    };
    let push_call = |out: &mut Vec<Occ<'a>>, c: &'a Call| {
        path_names(out, &c.callee, Some(c));
        for a in &c.args {
            match a {
                Arg::Pos(v) => v.for_each_node(&mut |n| push_node(out, n)),
                Arg::Named(k, v, _) => {
                    out.push(Occ { name: k, role: Role::Arg(&c.callee) });
                    v.for_each_node(&mut |n| push_node(out, n));
                }
            }
        }
        if let Some(e) = &c.ends {
            out.push(Occ { name: &e.left, role: Role::CallEnd(c) });
            out.push(Occ { name: &e.right, role: Role::CallEnd(c) });
        }
    };
    for (p, t) in &m.ports {
        push_local(&mut out, p);
        if let Some(t) = t {
            path_names(&mut out, t, None);
        }
    }
    for st in &m.body {
        match st {
            Stmt::Net(ns, ty) => {
                ns.iter().for_each(|n| push_local(&mut out, n));
                if let Some(t) = ty {
                    path_names(&mut out, t, None);
                }
            }
            Stmt::Nc(ns) => ns.iter().for_each(|n| push_node(&mut out, n)),
            Stmt::Bind(n, call, _) => {
                push_local(&mut out, n);
                push_call(&mut out, call);
            }
            Stmt::Chain(c) => c.walk(&mut |e| match e {
                Elem::Node(n) => push_node(&mut out, n),
                Elem::Tuple(ns, _) => ns.iter().for_each(|n| push_node(&mut out, n)),
                Elem::Call(name, call) => {
                    if let Some(n) = name {
                        push_local(&mut out, n);
                    }
                    push_call(&mut out, call);
                }
                Elem::Branch(_) => unreachable!(),
            }),
        }
    }
    out
}

/// The name at a position (line 0-based, column in characters).
pub(crate) fn name_at<'a>(items: &'a [Item], text: &str, line: usize, col: usize) -> Option<Occ<'a>> {
    let idx = LineIndex::new(text);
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

fn resolve_use_target<'d>(defs: &Defs, files: &[SourceFile], path: &[String], item: Option<&str>) -> Option<Target<'d>> {
    if let Some(word) = item {
        let base = path.join("::");
        let f = files.iter().position(|f| f.label == base)?;
        let (_, k) = defs.items_of(f).into_iter().find(|(n, _)| n == word)?;
        return Some(Target::Def((f, word.to_string()), k));
    }
    let full = path.join("::");
    if let Some(f) = files.iter().position(|f| f.label == full) {
        return Some(Target::File(f));
    }
    let (last, rest) = path.split_last()?;
    let base = rest.join("::");
    let f = files.iter().position(|f| f.label == base)?;
    let (_, k) = defs.items_of(f).into_iter().find(|(n, _)| n == last)?;
    Some(Target::Def((f, last.clone()), k))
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
        Role::UseAlias(p, orig) => resolve_use_target(defs, files, p, orig.map(|n| n.text.as_str())),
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
        Role::CallEnd(call) => match defs.lookup(fi, &call.callee)? {
            (id, Kind::Part) => member(Local::Comp(id)),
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

/// The canonical path of a loaded file.
pub(crate) fn file_path(files: &[SourceFile], f: usize) -> PathBuf {
    files[f].canon.clone()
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
        Target::Local(name, m, _) => Some((fi, Some(local_decl(defs, fi, m, name)?.clone()))),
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

/// Where a module-local name is declared: explicit declarations first (port,
/// `net`, `x = ...`, `x: Part()`), then the first implicit use of a net.
fn local_decl<'m>(defs: &Defs, fi: usize, m: &'m ModuleDef, name: &str) -> Option<&'m Name> {
    if let Some((p, _)) = m.ports.iter().find(|(p, _)| p == name) {
        return Some(p);
    }
    for st in &m.body {
        if let Stmt::Net(names, _) = st
            && let Some(n) = names.iter().find(|n| *n == name)
        {
            return Some(n);
        }
    }
    let mut found: Option<&'m Name> = None;
    m.for_each_call(|n, _| {
        if found.is_none()
            && let Some(n) = n
            && n == name
        {
            found = Some(n);
        }
    });
    if found.is_some() {
        return found;
    }
    m.for_each_node_where(
        |c| matches!(defs.lookup(fi, &c.callee), Some((_, Kind::Module))),
        |n| {
            if found.is_none() && n.base == name {
                found = Some(&n.base);
            }
        },
    );
    found
}
