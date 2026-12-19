//! AST name extraction, module-local typing, and semantic resolution for
//! hover, go-to-definition, references, rename, and inlay hints.

use super::Place;
use crate::ast::{
    self, Arg, Call, Elem, IfaceMap, IfaceVal, IntExpr, InterfaceDef, Item, ModuleDef, Name, NetclassDef, Node, PartBase, PartDef,
    PortKind, SigStep, SigTarget, SliceItem, Stmt, Sub, UseKind,
};
use crate::diag::LineIndex;
use crate::elab::{DIRS, DefId, Defs, Kind, Shape, SourceFile};
use crate::parse;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// What a name means inside a module.
#[derive(Clone)]
pub(crate) enum Local {
    Net,
    Bundle(Shape),
    Comp(DefId),
    CompArray(DefId, usize),
    Mod(DefId),
    ModArray(DefId, usize),
    Val(Option<String>),
}

fn approx_len(e: &IntExpr) -> usize {
    match e {
        IntExpr::Lit(n, _) if *n > 0 => (*n as usize).min(4096),
        _ => 1,
    }
}

pub(crate) fn port_local(defs: &Defs, fi: usize, len: Option<&IntExpr>, ty: Option<&ast::Path>, ty_len: Option<&IntExpr>) -> Option<Local> {
    let arr = len.or(ty_len).map(approx_len);
    match ty {
        None => Some(match arr {
            Some(n) => Local::Bundle(Shape::Array(n, Box::new(Shape::Net))),
            None => Local::Net,
        }),
        Some(t) => match defs.lookup(fi, t) {
            Some((id, Kind::Interface)) => {
                let base = Shape::Iface(id);
                Some(Local::Bundle(match arr {
                    Some(n) => Shape::Array(n, Box::new(base)),
                    None => base,
                }))
            }
            Some((id, Kind::Part)) => Some(Local::Comp(id)),
            _ => None,
        },
    }
}

/// Peels any outer `Shape::Array` wrappers to find an underlying `Shape::Iface`.
pub(crate) fn inner_iface(mut sh: &Shape) -> Option<&DefId> {
    while let Shape::Array(_, elem) = sh {
        sh = elem;
    }
    match sh {
        Shape::Iface(iid) => Some(iid),
        _ => None,
    }
}

pub(crate) fn is_wire_array(mut sh: &Shape) -> bool {
    let mut is_arr = false;
    while let Shape::Array(_, elem) = sh {
        is_arr = true;
        sh = elem;
    }
    is_arr && matches!(sh, Shape::Net)
}

/// Steps through one `.field`, `.join`, `.chunks()`, or `[...]` on `shape`.
pub(crate) fn step_shape(defs: &Defs, shape: &Shape, seg: &str) -> Option<Shape> {
    match seg {
        "[]" => match shape {
            Shape::Array(_, elem) => Some((**elem).clone()),
            _ => None,
        },
        "[..]" => match shape {
            Shape::Array(_, elem) => Some(Shape::Array(1, elem.clone())),
            _ => None,
        },
        "chunks()" => match shape {
            Shape::Array(n, elem) => Some(Shape::Array(*n, Box::new(Shape::Array(1, elem.clone())))),
            _ => None,
        },
        "[..,]" => match shape {
            Shape::Array(n, inner) => match &**inner {
                Shape::Array(_, elem) => Some(Shape::Array(*n, Box::new(Shape::Array(1, elem.clone())))),
                _ => None,
            },
            _ => None,
        },
        "join" => {
            if is_wire_array(shape) || matches!(shape, Shape::Tuple(_)) {
                Some(Shape::Net)
            } else {
                None
            }
        }
        _ => match shape {
            Shape::Iface(iid) => defs.iface(iid)?.fields.iter().find(|f| f.name == seg).map(|f| f.shape.clone()),
            Shape::Array(n, elem) => Some(Shape::Array(*n, Box::new(step_shape(defs, elem, seg)?))),
            _ => None,
        },
    }
}

fn comp_step_shape(defs: &Defs, id: &DefId, arr_len: Option<usize>, segs: &[String]) -> Option<Shape> {
    let p = defs.part(id)?;
    let first = segs.first()?;
    let wrap = |n: Option<usize>, sh: Shape| match n {
        Some(len) => Shape::Array(len, Box::new(sh)),
        None => sh,
    };
    if let Some(pi) = p.ifaces.iter().find(|i| i.name == *first) {
        let mut cur = wrap(arr_len, pi.shape.clone());
        for s in &segs[1..] {
            cur = step_shape(defs, &cur, s)?;
        }
        Some(cur)
    } else if !p.lookup(first).is_empty() {
        let pad_len = p.lookup(first).len();
        let (mut cur, rest) = if segs.get(1).is_some_and(|s| s == "pins") {
            (wrap(arr_len, Shape::Array(pad_len, Box::new(Shape::Net))), &segs[2..])
        } else {
            (wrap(arr_len, Shape::Net), &segs[1..])
        };
        for s in rest {
            cur = step_shape(defs, &cur, s)?;
        }
        Some(cur)
    } else {
        None
    }
}

fn mod_step_shape(defs: &Defs, files: &[SourceFile], mid: &DefId, arr_len: Option<usize>, segs: &[String]) -> Option<Shape> {
    let first = segs.first()?;
    let m = module_def(files, mid.0, &mid.1)?;
    let pd = m.ports.iter().find(|p| p.name == *first)?;
    let PortKind::Port { len, ty, ty_len, .. } = &pd.kind else { return None };
    let base = match port_local(defs, mid.0, len.as_ref(), ty.as_ref(), ty_len.as_ref())? {
        Local::Net => Shape::Net,
        Local::Bundle(sh) => sh,
        _ => return None,
    };
    let mut cur = match arr_len {
        Some(n) => Shape::Array(n, Box::new(base)),
        None => base,
    };
    for s in &segs[1..] {
        cur = step_shape(defs, &cur, s)?;
    }
    Some(cur)
}

/// Walks `segs` (starting after `base`) from `local` to find the `Shape` of the
/// container right before the final `.member` access.
pub(crate) fn container_shape(defs: &Defs, files: &[SourceFile], local: &Local, segs: &[String]) -> Option<Shape> {
    match local {
        Local::Bundle(sh) => {
            let mut cur = sh.clone();
            for s in segs {
                cur = step_shape(defs, &cur, s)?;
            }
            Some(cur)
        }
        Local::Comp(id) => comp_step_shape(defs, id, None, segs),
        Local::CompArray(id, n) => match segs.first().map(String::as_str) {
            Some("[]") => comp_step_shape(defs, id, None, &segs[1..]),
            Some("[..]") => comp_step_shape(defs, id, Some(1), &segs[1..]),
            _ => comp_step_shape(defs, id, Some(*n), segs),
        },
        Local::Mod(mid) => mod_step_shape(defs, files, mid, None, segs),
        Local::ModArray(mid, n) => match segs.first().map(String::as_str) {
            Some("[]") => mod_step_shape(defs, files, mid, None, &segs[1..]),
            Some("[..]") => mod_step_shape(defs, files, mid, Some(1), &segs[1..]),
            _ => mod_step_shape(defs, files, mid, Some(*n), segs),
        },
        Local::Net | Local::Val(_) => None,
    }
}

/// Every local binding in `m` (ports, `const` parameters, explicit nets, named
/// calls / component arrays, and implicit nets appearing in chains, tuples, `nc`, and module call arguments).
pub(crate) fn module_locals(defs: &Defs, fi: usize, m: &ModuleDef) -> BTreeMap<String, Local> {
    let mut out = BTreeMap::new();
    for pd in &m.ports {
        let l = match &pd.kind {
            PortKind::Const { default } => Some(Local::Val(default.clone())),
            PortKind::Port { len, ty, ty_len, .. } => port_local(defs, fi, len.as_ref(), ty.as_ref(), ty_len.as_ref()),
        };
        if let Some(l) = l {
            out.insert(pd.name.to_string(), l);
        }
    }
    let call_kind = |c: &Call, arr_len: Option<usize>| match (defs.lookup(fi, &c.callee), arr_len) {
        (Some((id, Kind::Part)), None) => Some(Local::Comp(id)),
        (Some((id, Kind::Part)), Some(n)) => Some(Local::CompArray(id, n)),
        (Some((id, Kind::Module)), None) => Some(Local::Mod(id)),
        (Some((id, Kind::Module)), Some(n)) => Some(Local::ModArray(id, n)),
        _ => None,
    };
    for st in &m.body {
        match st {
            Stmt::Net { decls, ty, ty_len } => {
                for d in decls {
                    if let Some(l) = port_local(defs, fi, d.len.as_ref(), ty.as_ref(), ty_len.as_ref()) {
                        out.insert(d.name.to_string(), l);
                    }
                }
            }
            Stmt::Bind { name, len, call, .. } => {
                if let Some(l) = call_kind(call, len.as_ref().map(approx_len)) {
                    out.insert(name.to_string(), l);
                }
            }
            Stmt::Chain(ch) => ch.walk(&mut |e| {
                if let Elem::Call(Some(n), c) = e
                    && let Some(l) = call_kind(c, None)
                {
                    out.insert(n.to_string(), l);
                }
            }),
            Stmt::Nc(_) => {}
        }
    }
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
    /// `iface x: T = (sig.sub = ...)`: a signal path inside `T` at step `step_idx` (`0` = `base`).
    MapSignal(&'a ast::Path, &'a SigTarget, usize),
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
                for ad in &d.aliases {
                    for n in &ad.names {
                        out.push(Occ { name: n, role: member });
                    }
                    out.push(Occ { name: &ad.target, role: member });
                }
                for dd in &d.dirs {
                    for n in &dd.pins {
                        out.push(Occ { name: n, role: member });
                    }
                }
                for dom in &d.domains {
                    out.push(Occ { name: &dom.supply, role: member });
                    for n in &dom.members {
                        out.push(Occ { name: n, role: member });
                    }
                }
                for sw in &d.swappables {
                    for n in &sw.items {
                        out.push(Occ { name: n, role: member });
                    }
                }
                for i in &d.ifaces {
                    out.push(Occ { name: &i.name, role: member });
                    if let Some((cp, _)) = &i.spec.class {
                        path_names(&mut out, cp, None);
                    }
                    if let Some(ty) = &i.ty {
                        path_names(&mut out, ty, None);
                    }
                    collect_iface_map_names(&mut out, i.ty.as_ref(), &i.map, member);
                }
                if let Some(e) = &d.ends {
                    out.push(Occ { name: &e.left, role: member });
                    out.push(Occ { name: &e.right, role: member });
                }
            }
            Item::Interface(d) => {
                out.push(Occ { name: &d.name, role: Role::Item(Kind::Interface) });
                for sig in &d.signals {
                    out.push(Occ { name: &sig.name, role: Role::Signal(d) });
                    if let Some((cp, _)) = &sig.spec.class {
                        path_names(&mut out, cp, None);
                    }
                    if let Some(p) = &sig.ty
                        && !(p.segs.len() == 1 && !p.names[0].quoted && DIRS.contains(&p.segs[0].as_str()))
                    {
                        path_names(&mut out, p, None);
                    }
                }
            }
            Item::Module(m) => {
                out.push(Occ { name: &m.name, role: Role::Item(Kind::Module) });
                out.extend(module_names(m));
            }
            Item::Netclass(nc) => {
                out.push(Occ { name: &nc.name, role: Role::Item(Kind::Netclass) });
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

fn collect_iface_map_names<'a>(out: &mut Vec<Occ<'a>>, ty: Option<&'a ast::Path>, map: &'a IfaceMap, member: Role<'a>) {
    let push_val = |out: &mut Vec<Occ<'a>>, v: &'a IfaceVal| match v {
        IfaceVal::Pin(pin) => out.push(Occ { name: pin, role: member }),
        IfaceVal::Group(m, _) => collect_iface_map_names(out, ty, m, member),
    };
    match map {
        IfaceMap::Pos(vals) => vals.iter().for_each(|v| push_val(out, v)),
        IfaceMap::Named(entries) => {
            for (target, val) in entries {
                if let Some(t) = ty {
                    out.push(Occ { name: &target.base, role: Role::MapSignal(t, target, 0) });
                    let mut step_no = 1;
                    for s in &target.steps {
                        if let SigStep::Field(f) = s {
                            out.push(Occ { name: f, role: Role::MapSignal(t, target, step_no) });
                            step_no += 1;
                        }
                    }
                }
                push_val(out, val);
            }
        }
    }
}

fn path_names<'a>(out: &mut Vec<Occ<'a>>, p: &'a ast::Path, call: Option<&'a Call>) {
    out.extend(p.names.iter().enumerate().map(|(i, name)| Occ { name, role: Role::Path(p, i, call) }));
}

pub(crate) fn sub_seg(s: &Sub) -> String {
    match s {
        Sub::Field(n) => n.text.clone(),
        Sub::Chunks(..) => "chunks()".into(),
        Sub::Index { keep_outer: true, .. } => "[..,]".into(),
        Sub::Index { keep_outer: false, items, .. } => {
            if matches!(items.as_slice(), [SliceItem::Single(_)]) {
                "[]".into()
            } else {
                "[..]".into()
            }
        }
    }
}

/// The names of a module: header and body.
pub(crate) fn module_names<'a>(m: &'a ModuleDef) -> Vec<Occ<'a>> {
    let mut out = Vec::new();
    let push_local = |out: &mut Vec<Occ<'a>>, name: &'a Name| out.push(Occ { name, role: Role::Local(m) });
    let push_node = |out: &mut Vec<Occ<'a>>, n: &'a Node| {
        out.push(Occ { name: &n.base, role: Role::Local(m) });
        for (i, sub) in n.subs.iter().enumerate() {
            match sub {
                Sub::Field(name) => out.push(Occ { name, role: Role::Member(m, n, i) }),
                Sub::Chunks(k, _) => k.for_each_var(&mut |v| push_local(out, v)),
                Sub::Index { items, .. } => {
                    for it in items {
                        it.for_each_var(&mut |v| push_local(out, v));
                    }
                }
            }
        }
    };
    let push_call = |out: &mut Vec<Occ<'a>>, c: &'a Call| {
        path_names(out, &c.callee, Some(c));
        for a in &c.args {
            match a {
                Arg::Pos(v) => {
                    v.for_each_node(&mut |n| push_node(out, n));
                    v.for_each_expr_var(&mut |n| push_local(out, n));
                }
                Arg::Named(k, v, _) => {
                    out.push(Occ { name: k, role: Role::Arg(&c.callee) });
                    v.for_each_node(&mut |n| push_node(out, n));
                    v.for_each_expr_var(&mut |n| push_local(out, n));
                }
            }
        }
        if let Some(e) = &c.ends {
            out.push(Occ { name: &e.left, role: Role::CallEnd(c) });
            out.push(Occ { name: &e.right, role: Role::CallEnd(c) });
        }
    };
    for pd in &m.ports {
        push_local(&mut out, &pd.name);
        if let PortKind::Port { len, spec, ty, ty_len } = &pd.kind {
            if let Some(e) = len {
                e.for_each_var(&mut |n| push_local(&mut out, n));
            }
            if let Some(sp) = spec
                && let Some((cp, _)) = &sp.class
            {
                path_names(&mut out, cp, None);
            }
            if let Some(t) = ty {
                path_names(&mut out, t, None);
            }
            if let Some(e) = ty_len {
                e.for_each_var(&mut |n| push_local(&mut out, n));
            }
        }
    }
    if let Some(e) = &m.ends {
        push_local(&mut out, &e.left);
        push_local(&mut out, &e.right);
    }
    for st in &m.body {
        match st {
            Stmt::Net { decls, ty, ty_len } => {
                for d in decls {
                    push_local(&mut out, &d.name);
                    if let Some(e) = &d.len {
                        e.for_each_var(&mut |n| push_local(&mut out, n));
                    }
                    if let Some((cp, _)) = &d.spec.class {
                        path_names(&mut out, cp, None);
                    }
                }
                if let Some(t) = ty {
                    path_names(&mut out, t, None);
                }
                if let Some(e) = ty_len {
                    e.for_each_var(&mut |n| push_local(&mut out, n));
                }
            }
            Stmt::Nc(ns) => ns.iter().for_each(|n| push_node(&mut out, n)),
            Stmt::Bind { name, len, call, .. } => {
                push_local(&mut out, name);
                if let Some(e) = len {
                    e.for_each_var(&mut |n| push_local(&mut out, n));
                }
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
                Elem::Repeat(count, ..) => count.for_each_var(&mut |n| push_local(&mut out, n)),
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
    /// A name local to a module: port, net, component, module instance, or `const` parameter.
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
            let segs: Vec<String> = node.subs[..i].iter().map(sub_seg).collect();
            Some(Target::Member(l, segs, word, node.base.text.clone()))
        }
        Role::Arg(callee) => match defs.lookup(fi, callee)? {
            (id, Kind::Module) => member(Local::Mod(id)),
            _ => None,
        },
        Role::CallEnd(call) => match defs.lookup(fi, &call.callee)? {
            (id, Kind::Part) => member(Local::Comp(id)),
            (id, Kind::Module) => member(Local::Mod(id)),
            _ => None,
        },
        Role::Signal(d) => member(Local::Bundle(Shape::Iface((fi, d.name.text.clone())))),
        Role::PartMember(d) => {
            let id = (fi, d.name.text.clone());
            let p = defs.part(&id)?;
            if !p.lookup(&word).is_empty() || p.ifaces.iter().any(|i| i.name == word) { member(Local::Comp(id)) } else { def(&[word]) }
        }
        Role::MapSignal(ty, target, step_no) => {
            let root_id = defs.lookup(fi, ty)?.0;
            let mut segs = Vec::new();
            if step_no > 0 {
                segs.push(target.base.text.clone());
                let mut seen = 1;
                for s in &target.steps {
                    if seen >= step_no {
                        break;
                    }
                    match s {
                        SigStep::Field(f) => {
                            segs.push(f.text.clone());
                            seen += 1;
                        }
                        SigStep::Index(..) => segs.push("[]".into()),
                    }
                }
            }
            Some(Target::Member(Local::Bundle(Shape::Iface(root_id)), segs, word, String::new()))
        }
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

/// Strips a leading `"[]"` or `"[..]"` on `CompArray` / `ModArray` member chains.
pub(crate) fn comp_or_mod_segs<'a>(l: &'a Local, segs: &'a [String]) -> (Option<&'a DefId>, bool, &'a [String]) {
    match l {
        Local::Comp(id) => (Some(id), true, segs),
        Local::CompArray(id, _) => {
            let rest = if matches!(segs.first().map(String::as_str), Some("[]" | "[..]")) { &segs[1..] } else { segs };
            (Some(id), true, rest)
        }
        Local::Mod(mid) => (Some(mid), false, segs),
        Local::ModArray(mid, _) => {
            let rest = if matches!(segs.first().map(String::as_str), Some("[]" | "[..]")) { &segs[1..] } else { segs };
            (Some(mid), false, rest)
        }
        _ => (None, false, segs),
    }
}

/// Where a target is declared: the file, and the name there (none for a
/// whole file). `fi`: the file the target was found in.
pub(crate) fn declaration(t: &Target, defs: &Defs, files: &[SourceFile], fi: usize) -> Option<(usize, Option<Name>)> {
    let def = |id: &DefId| {
        files[id.0].items.iter().find_map(|i| match i {
            Item::Part(p) if p.name == id.1 => Some(Def::Part(p)),
            Item::Interface(x) if x.name == id.1 => Some(Def::Interface(x)),
            Item::Module(m) if m.name == id.1 => Some(Def::Module(m)),
            Item::Netclass(nc) if nc.name == id.1 => Some(Def::Netclass(nc)),
            _ => None,
        })
    };
    let at = |id: &DefId, n: &Name| Some((id.0, Some(n.clone())));
    let item = |id: &DefId| at(id, def(id)?.name());
    let signal = |id: &DefId, name: &str| match def(id) {
        Some(Def::Interface(i)) => match i.signals.iter().find(|s| s.name == name) {
            Some(s) => at(id, &s.name),
            None => item(id),
        },
        _ => None,
    };
    match t {
        Target::File(f) => Some((*f, None)),
        Target::Def(id, _) => item(id),
        Target::Local(name, m, _) => Some((fi, Some(local_decl(defs, fi, m, name)?.clone()))),
        Target::Member(l, segs, name, _) => {
            let (opt_id, is_comp, eff_segs) = comp_or_mod_segs(l, segs);
            if let Some(id) = opt_id {
                if eff_segs.is_empty() {
                    if is_comp {
                        let p = defs.part(id)?;
                        for d in p.lineage.iter().rev() {
                            if let Some(Def::Part(x)) = def(d) {
                                if let Some(i) = x.ifaces.iter().find(|i| i.name == *name) {
                                    return at(d, &i.name);
                                }
                                if let Some(a) = x.aliases.iter().flat_map(|ad| &ad.names).find(|a| *a == name) {
                                    return at(d, a);
                                }
                            }
                        }
                        let root = p.lineage.first()?;
                        let Some(Def::Part(x)) = def(root) else { return None };
                        return match x.pins.iter().find_map(|p| p.name.as_ref().filter(|n| *n == name)) {
                            Some(n) => at(root, n),
                            None => item(root),
                        };
                    } else {
                        return match def(id) {
                            Some(Def::Module(m)) => at(id, &m.ports.iter().find(|p| p.name == *name)?.name),
                            _ => None,
                        };
                    }
                }
                if is_comp
                    && let [pin_name] = eff_segs
                    && name == "pins"
                    && !defs.part(id)?.lookup(pin_name).is_empty()
                {
                    let p = defs.part(id)?;
                    for d in p.lineage.iter().rev() {
                        if let Some(Def::Part(x)) = def(d)
                            && let Some(a) = x.aliases.iter().flat_map(|ad| &ad.names).find(|a| *a == pin_name)
                        {
                            return at(d, a);
                        }
                    }
                    let root = p.lineage.first()?;
                    let Some(Def::Part(x)) = def(root) else { return None };
                    return match x.pins.iter().find_map(|pin| pin.name.as_ref().filter(|n| *n == pin_name)) {
                        Some(n) => at(root, n),
                        None => item(root),
                    };
                }
            }
            let cshape = container_shape(defs, files, l, segs)?;
            if let Some(iid) = inner_iface(&cshape) {
                return signal(iid, name);
            }
            None
        }
    }
}

enum Def<'a> {
    Part(&'a PartDef),
    Interface(&'a InterfaceDef),
    Module(&'a ModuleDef),
    Netclass(&'a NetclassDef),
}

impl Def<'_> {
    fn name(&self) -> &Name {
        match self {
            Def::Part(p) => &p.name,
            Def::Interface(i) => &i.name,
            Def::Module(m) => &m.name,
            Def::Netclass(nc) => &nc.name,
        }
    }
}

/// Where a module-local name is declared: explicit declarations first (port,
/// `net`, `x = ...`, `x: Part()`), then the first implicit use of a net.
fn local_decl<'m>(defs: &Defs, fi: usize, m: &'m ModuleDef, name: &str) -> Option<&'m Name> {
    if let Some(pd) = m.ports.iter().find(|p| p.name == name) {
        return Some(&pd.name);
    }
    for st in &m.body {
        if let Stmt::Net { decls, .. } = st
            && let Some(d) = decls.iter().find(|d| d.name == name)
        {
            return Some(&d.name);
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
