//! Elaboration: name resolution across files, resolved parts and interfaces,
//! module flattening, signal bundles, merged nets. Produces the IR.

use crate::parse::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

pub const DIRS: &[&str] = &["In", "Out", "Io", "Od", "Oe", "Tri", "Passive", "PowerIn", "PowerOut", "Nc", "Free", "Unspecified"];

/// Fields an instance can always set, besides the part's own.
pub const INSTANCE_FIELDS: &[&str] = &["value", "footprint", "datasheet", "ref"];

// ---------------------------------------------------------------- program

/// What a `use` brought into a file's scope.
#[derive(Debug, Clone)]
pub enum Import {
    /// `use kicad::Device;` -> `Device::R`
    Namespace { alias: String, file: usize },
    /// `use kicad::Device::R;`, `use x::{R as Res};`
    Item { alias: String, file: usize, name: String, loc: Loc },
    /// `use kicad::Device::*;`
    Glob { file: usize },
}

pub struct SourceFile {
    pub path: String,
    /// Short name used in messages: `kicad::Device`, `usb_c`.
    pub label: String,
    /// The parsed items, shared with the other compilations of a session
    /// when the file is served from the parse cache.
    pub items: Arc<Vec<Item>>,
    pub imports: Vec<Import>,
}

/// A definition: (file index, name).
pub type DefId = (usize, String);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Part,
    Interface,
    Module,
}

pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Part => "part",
        Kind::Interface => "interface",
        Kind::Module => "module",
    }
}

// ---------------------------------------------------------------- definitions

#[derive(Clone, Debug)]
pub struct Pin {
    pub number: String,
    pub name: Option<String>,
    pub dir: String,
}

#[derive(Clone, Debug)]
pub struct Iface {
    pub name: String,
    pub signals: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct PartIface {
    pub name: String,
    pub iface: DefId,
    /// One pin name or number per interface signal, in signal order.
    pub pins: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    pub lib_id: String,
    pub fields: Vec<(String, String)>,
    pub pins: Vec<Pin>,
    pub ifaces: Vec<PartIface>,
    /// Composition chain, root first: [Device::R, usb_c::R0402].
    pub lineage: Vec<DefId>,
    /// The two ends of a two-terminal, in its forward direction. `None`: the
    /// order the pins are declared in.
    pub ends: Option<(String, String)>,
    /// A polarised two-terminal must name its ends in a chain.
    pub polarized: bool,
}

impl Part {
    pub fn field(&self, k: &str) -> Option<&str> {
        self.fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str())
    }

    fn set_field(&mut self, k: &str, v: &str) {
        match self.fields.iter_mut().find(|(f, _)| f == k) {
            Some(slot) => slot.1 = v.to_string(),
            None => self.fields.push((k.to_string(), v.to_string())),
        }
    }

    /// A pin as the source would write it: its name, or its number.
    fn pin_label(&self, number: &str) -> String {
        let ident = |s: &str| {
            let mut c = s.chars();
            c.next().is_some_and(|c| c.is_alphabetic() || c == '_') && s.chars().all(|c| c.is_alphanumeric() || c == '_')
        };
        match self.pins.iter().find(|p| p.number == number).and_then(|p| p.name.as_deref()) {
            Some(n) if ident(n) => n.to_string(),
            Some(n) => format!("\"{n}\""),
            None => number.to_string(),
        }
    }

    /// The two ends, as pin numbers: what the part declares, or the order its
    /// pins are written in.
    pub fn ends_or_pins(&self) -> Option<(String, String)> {
        if let Some((a, b)) = &self.ends {
            return Some((a.clone(), b.clone()));
        }
        match self.pins.as_slice() {
            [a, b] => Some((a.number.clone(), b.number.clone())),
            _ => None,
        }
    }

    /// Pin numbers matching a pin name or a pin number.
    fn lookup(&self, s: &str) -> Vec<String> {
        let by_name: Vec<String> = self.pins.iter().filter(|p| p.name.as_deref() == Some(s)).map(|p| p.number.clone()).collect();
        if !by_name.is_empty() {
            return by_name;
        }
        self.pins.iter().filter(|p| p.number == s).map(|p| p.number.clone()).collect()
    }

    fn pin_names(&self) -> String {
        let mut names: Vec<&str> = Vec::new();
        for p in &self.pins {
            let n = p.name.as_deref().unwrap_or(&p.number);
            if !names.contains(&n) {
                names.push(n);
            }
        }
        names.join(", ")
    }
}

pub struct Defs<'a> {
    files: &'a [SourceFile],
    locals: Vec<HashMap<String, Kind>>,
    parts: HashMap<DefId, Rc<Part>>,
    ifaces: HashMap<DefId, Iface>,
    modules: HashMap<DefId, &'a ModuleDef>,
}

impl<'a> Defs<'a> {
    fn label(&self, id: &DefId) -> String {
        format!("{}::{}", self.files[id.0].label, id.1)
    }

    /// Resolves a name as seen from `file`.
    fn resolve(&self, file: usize, path: &[String], loc: &Loc) -> Result<(DefId, Kind)> {
        let local = |f: usize, name: &str| self.locals[f].get(name).map(|k| ((f, name.to_string()), *k));
        match path {
            [name] => {
                if let Some(r) = local(file, name) {
                    return Ok(r);
                }
                for imp in &self.files[file].imports {
                    if let Import::Item { alias, file: f, name: n, loc: iloc } = imp
                        && alias == name
                    {
                        return local(*f, n).ok_or_else(|| Error::at(iloc, format!("`{}` has no `{n}`", self.files[*f].label)));
                    }
                }
                let mut found: Vec<(DefId, Kind)> = Vec::new();
                for imp in &self.files[file].imports {
                    if let Import::Glob { file: f } = imp
                        && let Some(r) = local(*f, name)
                        && !found.iter().any(|(id, _)| *id == r.0)
                    {
                        found.push(r);
                    }
                }
                match found.len() {
                    1 => Ok(found.pop().unwrap()),
                    0 => Err(Error::at(loc, format!("`{name}` is not defined")).fixable(Fix::Use { name: name.clone() })),
                    _ => Err(Error::at(
                        loc,
                        format!(
                            "`{name}` is ambiguous: it is in {}; import it explicitly (`use ...::{{{name}}};`) or qualify it",
                            found.iter().map(|(id, _)| self.files[id.0].label.clone()).collect::<Vec<_>>().join(" and ")
                        ),
                    )),
                }
            }
            [ns, name] => {
                for imp in &self.files[file].imports {
                    if let Import::Namespace { alias, file: f } = imp
                        && alias == ns
                    {
                        return local(*f, name).ok_or_else(|| Error::at(loc, format!("`{}` has no `{name}`", self.files[*f].label)));
                    }
                }
                Err(Error::at(loc, format!("unknown namespace `{ns}` (add `use ...::{ns};`)")).fixable(Fix::Namespace { name: ns.clone() }))
            }
            _ => Err(Error::at(loc, format!("`{}`: only `Name` or `Namespace::Name` (import the namespace with `use`)", show(path)))),
        }
    }

    pub fn resolve_kind(&self, file: usize, path: &[String], want: Kind, loc: &Loc) -> Result<DefId> {
        let (id, k) = self.resolve(file, path, loc)?;
        if k != want {
            return Err(Error::at(loc, format!("`{}` is a {}, not a {}", show(path), kind_name(k), kind_name(want))));
        }
        Ok(id)
    }

    /// The top of a file: where an error about the file as a whole points.
    fn file_loc(&self, i: usize) -> Loc {
        Loc { file: self.files[i].path.as_str().into(), line: 1, col: 1 }
    }

    /// The top module, looked up in the main file (index 0).
    pub fn top(&self, name: &str) -> Result<DefId> {
        self.resolve_kind(0, &[name.to_string()], Kind::Module, &self.file_loc(0))
            .map_err(|_| Error::bare(format!("top module `{name}` not found")))
    }

    /// The error for a source file whose top module is missing: the message
    /// points at the top of the file, where `Root` should be written.
    pub fn no_top(&self) -> Error {
        Error::at(&self.file_loc(0), "no `Root` module: the top module must be called `Root`")
    }

    /// Resolves another entry point (a `[sheets]` module) in the main file.
    /// `None` when it does not resolve: its own compilation reports that.
    pub fn entry(&self, name: &str) -> Option<DefId> {
        let (id, kind) = self.resolve(0, &[name.to_string()], &self.file_loc(0)).ok()?;
        (kind == Kind::Module).then_some(id)
    }

    /// The modules of the project's own files that no entry point reaches:
    /// dead code. The body of a module names the modules it instantiates, so
    /// the graph is walked from `roots`. Converted KiCad libraries and the
    /// standard library are left out: they hold master definitions.
    pub fn dead_modules(&self, roots: &[DefId]) -> Vec<&'a ModuleDef> {
        let mut live: BTreeSet<DefId> = BTreeSet::new();
        let mut queue: Vec<DefId> = roots.to_vec();
        while let Some(id) = queue.pop() {
            if !live.insert(id.clone()) {
                continue;
            }
            let Some(m) = self.modules.get(&id) else { continue };
            for call in module_calls(&m.body) {
                if let Ok((to, Kind::Module)) = self.resolve(id.0, &call.callee, &call.loc)
                    && !live.contains(&to)
                {
                    queue.push(to);
                }
            }
        }
        let mut dead: Vec<&'a ModuleDef> = Vec::new();
        for (id, m) in &self.modules {
            if live.contains(id) || crate::home::generated(Path::new(&self.files[id.0].path)) {
                continue;
            }
            dead.push(m);
        }
        dead.sort_by(|a, b| (&a.loc.file, a.loc.line, a.loc.col).cmp(&(&b.loc.file, b.loc.line, b.loc.col)));
        dead
    }

    // ---- queries for the language server

    /// Resolves a name as seen from `file`, without an error.
    pub fn lookup(&self, file: usize, path: &[String]) -> Option<(DefId, Kind)> {
        let loc = Loc { file: "".into(), line: 0, col: 0 };
        self.resolve(file, path, &loc).ok()
    }

    pub fn part(&self, id: &DefId) -> Option<&Part> {
        self.parts.get(id).map(|p| p.as_ref())
    }

    pub fn iface(&self, id: &DefId) -> Option<&Iface> {
        self.ifaces.get(id)
    }

    pub fn module(&self, id: &DefId) -> Option<&'a ModuleDef> {
        self.modules.get(id).copied()
    }

    pub fn file_label(&self, file: usize) -> &str {
        &self.files[file].label
    }

    /// The definitions of a file: (name, kind).
    pub fn items_of(&self, file: usize) -> Vec<(String, Kind)> {
        let mut v: Vec<(String, Kind)> = self.locals[file].iter().map(|(n, k)| (n.clone(), *k)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Names usable without a namespace in `file`: its own definitions, items
    /// imported by name, and glob imports (a name in several globs is left out,
    /// as it would be ambiguous).
    pub fn visible(&self, file: usize) -> Vec<(String, Kind, DefId)> {
        let mut v: Vec<(String, Kind, DefId)> = self.locals[file].iter().map(|(n, k)| (n.clone(), *k, (file, n.clone()))).collect();
        let mut globbed: HashMap<String, Vec<(Kind, DefId)>> = HashMap::new();
        for imp in &self.files[file].imports {
            match imp {
                Import::Item { alias, file: f, name, .. } => {
                    if let Some(k) = self.locals[*f].get(name) {
                        v.push((alias.clone(), *k, (*f, name.clone())));
                    }
                }
                Import::Glob { file: f } => {
                    for (n, k) in &self.locals[*f] {
                        globbed.entry(n.clone()).or_default().push((*k, (*f, n.clone())));
                    }
                }
                Import::Namespace { .. } => {}
            }
        }
        for (n, mut found) in globbed {
            if found.len() == 1 && !v.iter().any(|(x, ..)| *x == n) {
                let (k, id) = found.pop().unwrap();
                v.push((n, k, id));
            }
        }
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Namespaces imported in `file`: (alias, file index).
    pub fn namespaces(&self, file: usize) -> Vec<(String, usize)> {
        self.files[file]
            .imports
            .iter()
            .filter_map(|i| match i {
                Import::Namespace { alias, file } => Some((alias.clone(), *file)),
                _ => None,
            })
            .collect()
    }
}

/// The calls a module body makes, parts and modules alike: which of the two a
/// call names is decided by resolution.
fn module_calls(body: &[Stmt]) -> Vec<&Call> {
    fn chain<'a>(ch: &'a Chain, out: &mut Vec<&'a Call>) {
        for e in &ch.elems {
            match e {
                Elem::Call(_, c) => out.push(c),
                Elem::Branch(b) => chain(b, out),
                Elem::Node(_) | Elem::Tuple(..) => {}
            }
        }
    }
    let mut out = Vec::new();
    for st in body {
        match st {
            Stmt::Bind(_, c, _) => out.push(c),
            Stmt::Chain(ch) => chain(ch, &mut out),
            Stmt::Net(..) | Stmt::Nc(..) => {}
        }
    }
    out
}

pub fn collect(files: &[SourceFile]) -> Result<Defs<'_>> {
    let mut locals = vec![HashMap::new(); files.len()];
    let mut raw_parts: HashMap<DefId, &PartDef> = HashMap::new();
    let mut raw_ifaces: Vec<(DefId, &InterfaceDef)> = Vec::new();
    let mut modules = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        for it in f.items.iter() {
            let (name, kind, loc) = match it {
                Item::Part(p) => (&p.name, Kind::Part, &p.loc),
                Item::Interface(i) => (&i.name, Kind::Interface, &i.loc),
                Item::Module(m) => (&m.name, Kind::Module, &m.loc),
                Item::Use { .. } | Item::Bom(_) => continue,
            };
            if locals[fi].insert(name.to_string(), kind).is_some() {
                return Err(Error::at(loc, format!("`{name}` is defined twice in this file")));
            }
            let id = (fi, name.to_string());
            match it {
                Item::Part(p) => {
                    raw_parts.insert(id, p);
                }
                Item::Interface(i) => raw_ifaces.push((id, i)),
                Item::Module(m) => {
                    for (i, (p, _)) in m.ports.iter().enumerate() {
                        if m.ports[..i].iter().any(|(q, _)| q == p) {
                            return Err(Error::at(&m.loc, format!("module `{}`: port `{p}` declared twice", m.name)));
                        }
                    }
                    modules.insert(id, m);
                }
                Item::Use { .. } | Item::Bom(_) => {}
            }
        }
    }
    let mut defs = Defs { files, locals, parts: HashMap::new(), ifaces: HashMap::new(), modules };
    for (id, i) in raw_ifaces {
        if i.signals.is_empty() {
            return Err(Error::at(&i.loc, format!("interface `{}` has no signals", i.name)));
        }
        let mut sigs: Vec<String> = Vec::new();
        for (s, _) in &i.signals {
            if sigs.contains(s) {
                return Err(Error::at(&i.loc, format!("signal `{s}` declared twice")));
            }
            sigs.push(s.to_string());
        }
        defs.ifaces.insert(id, Iface { name: i.name.to_string(), signals: sigs });
    }
    let ids: Vec<DefId> = raw_parts.keys().cloned().collect();
    for id in ids {
        resolve_part(&id, &raw_parts, &mut defs, &mut Vec::new())?;
    }
    Ok(defs)
}

/// The one pin a name or number refers to: `ends = (A, K)`, `[A, K]`.
fn one_pin(part: &Part, n: &Name) -> Result<String> {
    match part.lookup(&n.text).as_slice() {
        [number] => Ok(number.clone()),
        [] => Err(Error::at(&n.loc, format!("`{}` has no pin `{n}`; pins: {}", part.name, part.pin_names()))),
        _ => Err(Error::at(&n.loc, format!("`{n}` is several pins of `{}`: an end is one pin", part.name))),
    }
}

fn resolve_part(id: &DefId, raw: &HashMap<DefId, &PartDef>, defs: &mut Defs, stack: &mut Vec<DefId>) -> Result<Rc<Part>> {
    if let Some(p) = defs.parts.get(id) {
        return Ok(p.clone());
    }
    let def = raw[id];
    if stack.contains(id) {
        return Err(Error::at(&def.loc, format!("circular composition involving `{}`", def.name)));
    }
    stack.push(id.clone());
    let mut part = match &def.base {
        PartBase::Kicad(lib_id) => {
            if !lib_id.contains(':') {
                return Err(Error::at(&def.loc, format!("invalid lib_id `{lib_id}`: expected \"Library:Symbol\"")));
            }
            Part {
                name: def.name.to_string(),
                lib_id: lib_id.clone(),
                fields: Vec::new(),
                pins: Vec::new(),
                ifaces: Vec::new(),
                lineage: Vec::new(),
                ends: None,
                polarized: false,
            }
        }
        PartBase::Part(path) => {
            let base = defs.resolve_kind(id.0, path, Kind::Part, &def.loc)?;
            let mut b = (*resolve_part(&base, raw, defs, stack)?).clone();
            b.name = def.name.to_string();
            b
        }
    };
    stack.pop();
    part.lineage.push(id.clone());
    if !def.pins.is_empty() && matches!(def.base, PartBase::Part(_)) {
        return Err(Error::at(&def.loc, "a composition cannot add pins: pins come from the KiCad symbol"));
    }
    for d in &def.pins {
        if !DIRS.contains(&d.dir.as_str()) {
            return Err(Error::at(&def.loc, format!("unknown direction `{}`; valid: {}", d.dir, DIRS.join(", "))));
        }
        for n in &d.numbers {
            if part.pins.iter().any(|p| &p.number == n) {
                return Err(Error::at(&def.loc, format!("pin number `{n}` declared twice")));
            }
            part.pins.push(Pin { number: n.to_string(), name: d.name.as_ref().map(|n| n.to_string()), dir: d.dir.clone() });
        }
    }
    for (k, v) in &def.fields {
        part.set_field(k, v);
    }
    for decl in &def.ifaces {
        let iid = defs.resolve_kind(id.0, &decl.ty, Kind::Interface, &decl.loc)?;
        let iface = defs.ifaces[&iid].clone();
        let pins: Vec<String> = match &decl.map {
            IfaceMap::Pos(v) => {
                if v.len() != iface.signals.len() {
                    return Err(Error::at(
                        &decl.loc,
                        format!(
                            "`{}` has {} signals ({}), got {} pin(s)",
                            iface.name,
                            iface.signals.len(),
                            iface.signals.join(", "),
                            v.len()
                        ),
                    ));
                }
                v.iter().map(|n| n.to_string()).collect()
            }
            IfaceMap::Named(v) => {
                let mut out = Vec::new();
                for s in &iface.signals {
                    match v.iter().find(|(k, _)| k == s) {
                        Some((_, pin)) => out.push(pin.to_string()),
                        None => return Err(Error::at(&decl.loc, format!("signal `{s}` of `{}` is not mapped", iface.name))),
                    }
                }
                if let Some((k, _)) = v.iter().find(|(k, _)| !iface.signals.contains(k)) {
                    return Err(Error::at(&decl.loc, format!("`{}` has no signal `{k}`", iface.name)));
                }
                out
            }
        };
        for p in &pins {
            if part.lookup(p).is_empty() {
                return Err(Error::at(&decl.loc, format!("`{}` has no pin `{p}`; pins: {}", part.name, part.pin_names())));
            }
        }
        if part.ifaces.iter().any(|i| i.name == decl.name) || !part.lookup(&decl.name).is_empty() {
            return Err(Error::at(&decl.loc, format!("`{}` already has a pin or interface named `{}`", part.name, decl.name)));
        }
        part.ifaces.push(PartIface { name: decl.name.to_string(), iface: iid, pins });
    }
    if let Some(e) = &def.ends {
        let left = one_pin(&part, &e.left)?;
        let right = one_pin(&part, &e.right)?;
        if left == right {
            return Err(Error::at(&e.right.loc, format!("`ends` names pin `{}` twice", e.right)));
        }
        part.ends = Some((left, right));
    }
    if let Some(p) = def.polarized {
        part.polarized = p;
    }
    if part.polarized && part.ends.is_none() {
        return Err(Error::at(&def.loc, format!("`{}` is polarized but declares no `ends`", def.name)));
    }
    let rc = Rc::new(part);
    defs.parts.insert(id.clone(), Rc::clone(&rc));
    Ok(rc)
}

// ---------------------------------------------------------------- nets

#[derive(Clone)]
/// A candidate name for a net; the smallest `(depth, weak, order)` wins:
/// the outermost scope, then a real name (net, port) over a pin reference
/// (`j.tx1`), then the first one met.
struct NameCand {
    depth: usize,
    weak: bool,
    order: usize,
    name: String,
}

impl NameCand {
    fn key(&self) -> (usize, bool, usize) {
        (self.depth, self.weak, self.order)
    }
}

struct Nets {
    parent: Vec<usize>,
    cand: Vec<Option<NameCand>>,
    explicit: Vec<bool>,
    implicit_loc: Vec<Option<(String, Loc)>>,
}

impl Nets {
    fn new_net(&mut self) -> usize {
        self.parent.push(self.parent.len());
        self.cand.push(None);
        self.explicit.push(false);
        self.implicit_loc.push(None);
        self.parent.len() - 1
    }

    fn find(&mut self, mut a: usize) -> usize {
        while self.parent[a] != a {
            self.parent[a] = self.parent[self.parent[a]];
            a = self.parent[a];
        }
        a
    }

    fn union(&mut self, a: usize, b: usize) {
        let (ra, rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        self.parent[rb] = ra;
        let best = match (self.cand[ra].take(), self.cand[rb].take()) {
            (Some(x), Some(y)) => Some(if y.key() < x.key() { y } else { x }),
            (x, y) => x.or(y),
        };
        self.cand[ra] = best;
        self.explicit[ra] |= self.explicit[rb];
        if self.implicit_loc[ra].is_none() {
            self.implicit_loc[ra] = self.implicit_loc[rb].take();
        }
    }

    fn name(&mut self, a: usize, depth: usize, order: usize, name: String) {
        self.cand(a, NameCand { depth, weak: false, order, name });
    }

    /// A name taken from a pin reference: used when nothing better names the net.
    fn name_weak(&mut self, a: usize, depth: usize, order: usize, name: String) {
        self.cand(a, NameCand { depth, weak: true, order, name });
    }

    fn cand(&mut self, a: usize, c: NameCand) {
        let r = self.find(a);
        match &self.cand[r] {
            Some(old) if old.key() <= c.key() => {}
            _ => self.cand[r] = Some(c),
        }
    }

    fn mark_explicit(&mut self, a: usize) {
        let r = self.find(a);
        self.explicit[r] = true;
    }
}

// ---------------------------------------------------------------- flattening

struct Comp {
    /// The scope it was created in (index into Elab::scopes).
    scope: usize,
    /// Its name in that scope, if it has one.
    name: Option<String>,
    /// Depth of that scope and its name with the net prefix (`usb.j`): pin
    /// references name nets after it, also through a component port.
    home: (usize, String),
    part: Part,
    ref_: Option<String>,
    pin_net: BTreeMap<String, usize>,
    nc: BTreeSet<String>,
    /// The call that created it, and its closing `)`.
    loc: Loc,
    end: Loc,
}

#[derive(Clone)]
enum Bind {
    Net(usize),
    /// A bundle of nets, one per signal of an interface.
    Bundle(DefId, Vec<usize>),
    Comp(usize),
    Mod(String, HashMap<String, Bind>),
}

/// What a node resolves to.
#[derive(Clone)]
enum Conn {
    Net(usize),
    /// None = a tuple `(a, b)`, compatible with any interface of the same width.
    Bundle(Option<DefId>, Vec<usize>),
}

/// A chain with its nodes already resolved.
enum R<'c> {
    Conn(Conn, Loc),
    Call(Option<String>, &'c Call),
    Branch(Vec<R<'c>>, Loc),
}

/// What a module instance can see, kept after elaboration to name the
/// components' nets in their lock identity.
struct ScopeInfo {
    parent: Option<usize>,
    inst: Inst,
    /// (rank, order, net, label): ports rank 0, local nets 1.
    labels: Vec<(usize, usize, usize, String)>,
    /// Components visible by name: named instances and component ports.
    comps: Vec<(String, usize)>,
}

enum Inst {
    Top,
    Named(String),
    /// An unnamed module instance: module name and, per port, a net (the
    /// first signal of a bundle) or a component, as seen by the parent.
    Anon(String, Vec<Arg0>),
}

#[derive(Clone, Copy)]
enum Arg0 {
    Net(usize),
    Comp(usize),
}

struct Scope {
    id: usize,
    file: usize,
    prefix: String, // net name prefix: "" at the top, "usb." inside
    path: String,   // component path prefix: "", "usb/"
    depth: usize,
    binds: HashMap<String, Bind>,
    anon: HashMap<String, usize>,
}

pub struct Elab<'a> {
    defs: &'a Defs<'a>,
    nets: Nets,
    comps: Vec<Comp>,
    order: usize,
    depth_guard: usize,
    top_ports: Vec<usize>,
    scopes: Vec<ScopeInfo>,
    /// Designators start at ref_base + 1 (R301, C301, ... with 300).
    pub ref_base: usize,
    /// weft.lock entries (designator, identity), in file order.
    pub lock: Vec<(String, String)>,
}

impl<'a> Elab<'a> {
    pub fn new(defs: &'a Defs<'a>) -> Self {
        Elab {
            defs,
            nets: Nets { parent: vec![], cand: vec![], explicit: vec![], implicit_loc: vec![] },
            comps: vec![],
            order: 0,
            depth_guard: 0,
            top_ports: Vec::new(),
            scopes: Vec::new(),
            ref_base: 0,
            lock: Vec::new(),
        }
    }

    fn new_scope(&mut self, parent: Option<usize>, inst: Inst) -> usize {
        self.scopes.push(ScopeInfo { parent, inst, labels: Vec::new(), comps: Vec::new() });
        self.scopes.len() - 1
    }

    fn label(&mut self, scope: usize, rank: usize, net: usize, label: String) {
        let o = self.tick();
        self.scopes[scope].labels.push((rank, o, net, label));
    }

    fn tick(&mut self) -> usize {
        self.order += 1;
        self.order
    }

    /// A port type: a part (component port) or an interface.
    fn port_type(&self, file: usize, ty: &[String], loc: &Loc) -> Result<(DefId, Kind)> {
        let (id, k) = self.defs.resolve(file, ty, loc)?;
        if k == Kind::Module {
            return Err(Error::at(loc, format!("`{}` is a module: a port type must be a part or an interface", show(ty))));
        }
        Ok((id, k))
    }

    /// New nets for every signal of an interface, named `<base>_<signal>`.
    fn new_bundle(&mut self, iid: &DefId, depth: usize, base: &str) -> Vec<usize> {
        let sigs = self.defs.ifaces[iid].signals.clone();
        sigs.iter()
            .map(|s| {
                let n = self.nets.new_net();
                let o = self.tick();
                self.nets.name(n, depth, o, format!("{base}_{s}"));
                self.nets.mark_explicit(n);
                n
            })
            .collect()
    }

    pub fn top(&mut self, id: &DefId) -> Result<()> {
        let def = self.defs.modules[id];
        let mut ports = Vec::new();
        for (p, ty) in &def.ports {
            match ty {
                None => {
                    let n = self.nets.new_net();
                    self.nets.mark_explicit(n);
                    let o = self.tick();
                    self.nets.name(n, 0, o, p.to_string());
                    self.top_ports.push(n);
                    ports.push(Bind::Net(n));
                }
                Some(ty) => match self.port_type(id.0, ty, &def.loc)? {
                    (iid, Kind::Interface) => {
                        let nets = self.new_bundle(&iid, 0, p);
                        self.top_ports.extend(&nets);
                        ports.push(Bind::Bundle(iid, nets));
                    }
                    _ => return Err(Error::at(&def.loc, format!("the top module cannot have component ports (`{p}`)"))),
                },
            }
        }
        let sid = self.new_scope(None, Inst::Top);
        let mut scope = Scope {
            id: sid,
            file: id.0,
            prefix: String::new(),
            path: String::new(),
            depth: 0,
            binds: HashMap::new(),
            anon: HashMap::new(),
        };
        self.instantiate(def, &mut scope, ports)
    }

    fn instantiate(&mut self, def: &ModuleDef, scope: &mut Scope, ports: Vec<Bind>) -> Result<()> {
        self.depth_guard += 1;
        if self.depth_guard > 64 {
            return Err(Error::at(&def.loc, "modules nested too deeply (recursion?)"));
        }
        for ((p, _), b) in def.ports.iter().zip(ports) {
            match &b {
                Bind::Net(n) => {
                    let o = self.tick();
                    self.nets.name(*n, scope.depth, o, format!("{}{p}", scope.prefix));
                    self.nets.mark_explicit(*n);
                    self.label(scope.id, 0, *n, p.to_string());
                }
                Bind::Bundle(iid, nets) => {
                    let sigs = self.defs.ifaces[iid].signals.clone();
                    for (s, n) in sigs.iter().zip(nets) {
                        let o = self.tick();
                        self.nets.name(*n, scope.depth, o, format!("{}{p}_{s}", scope.prefix));
                        self.nets.mark_explicit(*n);
                        self.label(scope.id, 0, *n, format!("{p}.{s}"));
                    }
                }
                Bind::Comp(ci) => self.scopes[scope.id].comps.push((p.to_string(), *ci)),
                _ => {}
            }
            scope.binds.insert(p.to_string(), b);
        }
        for st in &def.body {
            self.stmt(st, scope)?;
        }
        self.depth_guard -= 1;
        Ok(())
    }

    fn stmt(&mut self, st: &Stmt, scope: &mut Scope) -> Result<()> {
        match st {
            Stmt::Net(names, ty) => {
                let iface = match ty {
                    None => None,
                    Some(t) => Some(self.defs.resolve_kind(scope.file, t, Kind::Interface, &names[0].loc)?),
                };
                for n in names {
                    if scope.binds.contains_key(n.as_str()) {
                        return Err(Error::at(&n.loc, format!("`{n}` is already defined in this module")));
                    }
                    let b = match &iface {
                        None => {
                            let id = self.nets.new_net();
                            self.nets.mark_explicit(id);
                            let o = self.tick();
                            self.nets.name(id, scope.depth, o, format!("{}{n}", scope.prefix));
                            self.label(scope.id, 1, id, n.to_string());
                            Bind::Net(id)
                        }
                        Some(iid) => {
                            let nets = self.new_bundle(iid, scope.depth, &format!("{}{n}", scope.prefix));
                            let sigs = self.defs.ifaces[iid].signals.clone();
                            for (s, &id) in sigs.iter().zip(&nets) {
                                self.label(scope.id, 1, id, format!("{n}.{s}"));
                            }
                            Bind::Bundle(iid.clone(), nets)
                        }
                    };
                    scope.binds.insert(n.to_string(), b);
                }
            }
            Stmt::Nc(nodes) => {
                for node in nodes {
                    let (ci, nums) = self.comp_pins(node, scope)?;
                    for n in nums {
                        self.comps[ci].nc.insert(n);
                    }
                }
            }
            Stmt::Bind(name, call, loc) => {
                if scope.binds.contains_key(name.as_str()) {
                    return Err(Error::at(loc, format!("`{name}` is already defined in this module")));
                }
                let b = self.call(call, Some(name), scope)?;
                scope.binds.insert(name.to_string(), b);
            }
            Stmt::Chain(ch) => {
                if let [Elem::Call(name, call)] = ch.elems.as_slice() {
                    if let Some(e) = &call.ends {
                        return Err(Error::at(
                            &e.loc,
                            "`[p, q]` names the two ends of a part in a chain; this call is alone in its statement",
                        ));
                    }
                    if let Some(n) = name
                        && scope.binds.contains_key(n.as_str())
                    {
                        return Err(Error::at(&n.loc, format!("`{n}` is already defined in this module")));
                    }
                    let b = self.call(call, name.as_ref().map(|n| n.as_str()), scope)?;
                    if let Some(n) = name {
                        scope.binds.insert(n.to_string(), b);
                    }
                } else if matches!(ch.elems.as_slice(), [Elem::Node(_) | Elem::Tuple(..)]) {
                    return Err(Error::at(&ch.loc, "a node alone connects nothing"));
                } else {
                    let tree = self.pre(&ch.elems, scope)?;
                    if let Some(R::Call(_, call)) = tree.first() {
                        return Err(Error::at(
                            &call.loc,
                            format!("the chain starts on `{}`: its first end is left unconnected", show(&call.callee)),
                        ));
                    }
                    let width = self.width(&tree, &ch.loc)?;
                    for k in 0..width {
                        self.emit(&tree, None, k, width, scope)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Instantiates a part or a module.
    fn call(&mut self, call: &Call, name: Option<&str>, scope: &mut Scope) -> Result<Bind> {
        let (id, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
        match kind {
            Kind::Part => self.call_part(&id, call, name, scope),
            Kind::Module => self.call_module(&id, call, name, scope),
            Kind::Interface => Err(Error::at(
                &call.loc,
                format!("`{}` is an interface: declare one with `net x : {};`", show(&call.callee), show(&call.callee)),
            )),
        }
    }

    fn call_part(&mut self, id: &DefId, call: &Call, name: Option<&str>, scope: &mut Scope) -> Result<Bind> {
        let mut part = (*self.defs.parts[id]).clone();
        let mut ref_ = None;
        let mut pos = 0;
        for a in &call.args {
            let (k, v, loc) = match a {
                Arg::Pos(v) => {
                    pos += 1;
                    if pos > 1 {
                        return Err(Error::at(&call.loc, "a part takes a single positional argument (its value)"));
                    }
                    ("value".to_string(), v, &call.loc)
                }
                Arg::Named(k, v, l) => (k.to_string(), v, l),
            };
            let text = match v {
                Value::Text(t) => t.clone(),
                Value::Node(n) if n.subs.is_empty() => n.base.to_string(),
                Value::Node(n) => return Err(Error::at(&n.loc, "expected a value, found a pin reference")),
                Value::Tuple(_, l) => return Err(Error::at(l, "expected a value, found a tuple")),
            };
            if !INSTANCE_FIELDS.contains(&k.as_str()) && part.field(&k).is_none() {
                return Err(Error::at(loc, format!("part `{}` has no field `{k}`", part.name)));
            }
            if k == "ref" {
                if text.is_empty() || text.chars().any(char::is_whitespace) {
                    return Err(Error::at(loc, format!("invalid designator `{text}`")));
                }
                ref_ = Some(text);
            } else {
                part.set_field(&k, &text);
            }
        }
        if let Some(n) = name {
            self.scopes[scope.id].comps.push((n.to_string(), self.comps.len()));
        }
        self.comps.push(Comp {
            scope: scope.id,
            name: name.map(str::to_string),
            home: (scope.depth, format!("{}{}", scope.prefix, name.unwrap_or(""))),
            part,
            ref_,
            pin_net: BTreeMap::new(),
            nc: BTreeSet::new(),
            loc: call.loc.clone(),
            end: call.end.clone(),
        });
        Ok(Bind::Comp(self.comps.len() - 1))
    }

    fn call_module(&mut self, id: &DefId, call: &Call, name: Option<&str>, scope: &mut Scope) -> Result<Bind> {
        let def = self.defs.modules[id];
        let mut ports: Vec<Option<Bind>> = vec![None; def.ports.len()];
        let mut pos = 0;
        for a in &call.args {
            let (idx, v) = match a {
                Arg::Pos(v) => {
                    pos += 1;
                    if pos > def.ports.len() {
                        return Err(Error::at(&call.loc, format!("`{}` has {} ports", def.name, def.ports.len())));
                    }
                    (pos - 1, v)
                }
                Arg::Named(k, v, l) => match def.ports.iter().position(|(p, _)| p == k) {
                    Some(i) => (i, v),
                    None => return Err(Error::at(l, format!("`{}` has no port `{k}`", def.name))),
                },
            };
            let (pname, pty) = &def.ports[idx];
            let bind = self.port_arg(id.0, pname, pty.as_ref().map(|t| t.as_slice()), v, &call.loc, scope)?;
            if ports[idx].replace(bind).is_some() {
                return Err(Error::at(&call.loc, format!("port `{pname}` connected twice")));
            }
        }
        let missing: Vec<&str> = def.ports.iter().zip(&ports).filter(|(_, n)| n.is_none()).map(|((p, _), _)| p.as_str()).collect();
        if !missing.is_empty() {
            return Err(Error::at(&call.loc, format!("unconnected ports: {}", missing.join(", "))));
        }
        let ports: Vec<Bind> = ports.into_iter().map(|p| p.unwrap()).collect();
        let inst = match name {
            Some(n) => n.to_string(),
            None => {
                let c = scope.anon.entry(def.name.to_string()).or_insert(0);
                *c += 1;
                format!("{}#{}", def.name, c)
            }
        };
        let si = match name {
            Some(n) => Inst::Named(n.to_string()),
            None => Inst::Anon(
                def.name.to_string(),
                ports
                    .iter()
                    .filter_map(|b| match b {
                        Bind::Net(n) => Some(Arg0::Net(*n)),
                        Bind::Bundle(_, nets) => nets.first().map(|n| Arg0::Net(*n)),
                        Bind::Comp(ci) => Some(Arg0::Comp(*ci)),
                        Bind::Mod(..) => None,
                    })
                    .collect(),
            ),
        };
        let sid = self.new_scope(Some(scope.id), si);
        let mut sub = Scope {
            id: sid,
            file: id.0,
            prefix: format!("{}{inst}.", scope.prefix),
            path: format!("{}{inst}/", scope.path),
            depth: scope.depth + 1,
            binds: HashMap::new(),
            anon: HashMap::new(),
        };
        self.instantiate(def, &mut sub, ports)?;
        let port_map = def
            .ports
            .iter()
            .filter_map(|(p, _)| match &sub.binds[p.as_str()] {
                b @ (Bind::Net(_) | Bind::Bundle(..)) => Some((p.to_string(), b.clone())),
                _ => None,
            })
            .collect();
        Ok(Bind::Mod(def.name.to_string(), port_map))
    }

    /// The value passed to a module port.
    fn port_arg(
        &mut self,
        mod_file: usize,
        pname: &str,
        pty: Option<&[String]>,
        v: &Value,
        call_loc: &Loc,
        scope: &mut Scope,
    ) -> Result<Bind> {
        let Some(ty) = pty else {
            return match v {
                Value::Node(n) => match self.node(n, scope)? {
                    Conn::Net(id) => Ok(Bind::Net(id)),
                    Conn::Bundle(..) => Err(Error::at(&n.loc, format!("port `{pname}` takes a net, `{}` is a bundle", n.show()))),
                },
                Value::Tuple(_, l) => Err(Error::at(l, format!("port `{pname}` takes a net, found a tuple"))),
                Value::Text(t) => Err(Error::at(call_loc, format!("port `{pname}` takes a net, found `{t}`"))),
            };
        };
        match self.port_type(mod_file, ty, call_loc)? {
            (pid, Kind::Part) => match v {
                Value::Node(n) if n.subs.is_empty() => match scope.binds.get(n.base.as_str()) {
                    Some(Bind::Comp(ci)) => {
                        let part = &self.comps[*ci].part;
                        if !part.lineage.contains(&pid) {
                            return Err(Error::at(
                                &n.loc,
                                format!("port `{pname}` takes a `{}`, `{}` is a `{}`", self.defs.label(&pid), n.base, part.name),
                            ));
                        }
                        Ok(Bind::Comp(*ci))
                    }
                    _ => Err(Error::at(&n.loc, format!("port `{pname}` takes a `{}` component", show(ty)))),
                },
                _ => Err(Error::at(call_loc, format!("port `{pname}` takes a `{}` component", show(ty)))),
            },
            (iid, _) => {
                let conn = match v {
                    Value::Node(n) => self.node(n, scope)?,
                    Value::Tuple(nodes, l) => self.tuple(nodes, l, scope)?,
                    Value::Text(t) => return Err(Error::at(call_loc, format!("port `{pname}` takes a `{}`, found `{t}`", show(ty)))),
                };
                let iface = &self.defs.ifaces[&iid];
                match conn {
                    Conn::Bundle(Some(other), nets) if other == iid => Ok(Bind::Bundle(iid, nets)),
                    Conn::Bundle(None, nets) if nets.len() == iface.signals.len() => Ok(Bind::Bundle(iid, nets)),
                    Conn::Bundle(None, nets) => Err(Error::at(
                        call_loc,
                        format!("port `{pname}` is a `{}` ({} signals), the tuple has {}", iface.name, iface.signals.len(), nets.len()),
                    )),
                    Conn::Bundle(Some(other), _) => {
                        Err(Error::at(call_loc, format!("port `{pname}` is a `{}`, got a `{}`", iface.name, self.defs.ifaces[&other].name)))
                    }
                    Conn::Net(_) => Err(Error::at(call_loc, format!("port `{pname}` is a `{}`, got a single net", iface.name))),
                }
            }
        }
    }

    fn pin_net(&mut self, ci: usize, num: &str) -> usize {
        if let Some(n) = self.comps[ci].pin_net.get(num) {
            return *n;
        }
        let n = self.nets.new_net();
        self.comps[ci].pin_net.insert(num.to_string(), n);
        n
    }

    /// The net of a pin name or number (several pins with one name are joined).
    fn pin_conn(&mut self, ci: usize, pin: &str) -> Option<usize> {
        let nums = self.comps[ci].part.lookup(pin);
        let first = self.pin_net(ci, nums.first()?);
        for n in &nums[1..] {
            let other = self.pin_net(ci, n);
            self.nets.union(first, other);
        }
        Some(first)
    }

    fn comp_pins(&mut self, node: &Node, scope: &Scope) -> Result<(usize, Vec<String>)> {
        let Some(Bind::Comp(ci)) = scope.binds.get(node.base.as_str()).cloned() else {
            return Err(Error::at(&node.loc, format!("`{}` is not a component", node.base)));
        };
        let [sub] = node.subs.as_slice() else {
            return Err(Error::at(&node.loc, format!("a single pin is needed: `{}.NAME`", node.base)));
        };
        let nums = self.comps[ci].part.lookup(sub);
        if nums.is_empty() {
            let p = &self.comps[ci].part;
            return Err(Error::at(&node.loc, format!("`{}` ({}) has no pin `{sub}`; pins: {}", node.base, p.name, p.pin_names())));
        }
        Ok((ci, nums))
    }

    /// Picks one signal out of a bundle.
    fn signal(&self, iid: &DefId, nets: &[usize], sig: &str, node: &Node) -> Result<usize> {
        let iface = &self.defs.ifaces[iid];
        match iface.signals.iter().position(|s| s == sig) {
            Some(i) => Ok(nets[i]),
            None => Err(Error::at(&node.loc, format!("`{}` has no signal `{sig}`; signals: {}", iface.name, iface.signals.join(", ")))),
        }
    }

    /// Resolves a node to a net or a bundle.
    fn node(&mut self, node: &Node, scope: &mut Scope) -> Result<Conn> {
        let subs = node.subs.as_slice();
        let too_deep = || Error::at(&node.loc, format!("`{}`: too many `.` levels", node.show()));
        match scope.binds.get(node.base.as_str()).cloned() {
            Some(Bind::Net(n)) => match subs {
                [] => Ok(Conn::Net(n)),
                [s, ..] => Err(Error::at(&node.loc, format!("`{}` is a net, it has no `.{s}`", node.base))),
            },
            Some(Bind::Bundle(iid, nets)) => match subs {
                [] => Ok(Conn::Bundle(Some(iid), nets)),
                [s] => Ok(Conn::Net(self.signal(&iid, &nets, s, node)?)),
                _ => Err(too_deep()),
            },
            Some(Bind::Comp(ci)) => {
                let Some(first) = subs.first() else {
                    return Err(Error::at(&node.loc, format!("`{}` is a component: name the pin, `{}.NAME`", node.base, node.base)));
                };
                let part_iface = self.comps[ci].part.ifaces.iter().find(|i| &i.name == first).cloned();
                if let Some(pi) = part_iface {
                    let mut nets = Vec::new();
                    for p in &pi.pins {
                        nets.push(self.pin_conn(ci, p).expect("interface pins are checked at definition"));
                    }
                    let sigs = self.defs.ifaces[&pi.iface].signals.clone();
                    let (depth, home) = self.comps[ci].home.clone();
                    for (s, n) in sigs.iter().zip(&nets) {
                        let o = self.tick();
                        self.nets.name_weak(*n, depth, o, format!("{home}.{first}_{s}"));
                    }
                    return match &subs[1..] {
                        [] => Ok(Conn::Bundle(Some(pi.iface), nets)),
                        [s] => Ok(Conn::Net(self.signal(&pi.iface, &nets, s, node)?)),
                        _ => Err(too_deep()),
                    };
                }
                if subs.len() > 1 {
                    return Err(too_deep());
                }
                match self.pin_conn(ci, first) {
                    Some(n) => {
                        let (depth, home) = self.comps[ci].home.clone();
                        let o = self.tick();
                        self.nets.name_weak(n, depth, o, format!("{home}.{first}"));
                        Ok(Conn::Net(n))
                    }
                    None => {
                        let p = &self.comps[ci].part;
                        let ifs: Vec<&str> = p.ifaces.iter().map(|i| i.name.as_str()).collect();
                        let extra = if ifs.is_empty() { String::new() } else { format!("; interfaces: {}", ifs.join(", ")) };
                        Err(Error::at(
                            &node.loc,
                            format!("`{}` ({}) has no pin `{first}`; pins: {}{extra}", node.base, p.name, p.pin_names()),
                        ))
                    }
                }
            }
            Some(Bind::Mod(m, ports)) => {
                let Some(first) = subs.first() else {
                    return Err(Error::at(&node.loc, format!("`{}` is a `{m}` module: name the port", node.base)));
                };
                match (ports.get(first.as_str()), &subs[1..]) {
                    (None, _) => Err(Error::at(&node.loc, format!("module `{m}` has no port `{first}`"))),
                    (Some(Bind::Net(n)), []) => Ok(Conn::Net(*n)),
                    (Some(Bind::Bundle(iid, nets)), []) => Ok(Conn::Bundle(Some(iid.clone()), nets.clone())),
                    (Some(Bind::Bundle(iid, nets)), [s]) => Ok(Conn::Net(self.signal(iid, nets, s, node)?)),
                    _ => Err(too_deep()),
                }
            }
            None if subs.is_empty() => {
                // implicit net: a new name used as a node
                let id = self.nets.new_net();
                let o = self.tick();
                self.nets.name(id, scope.depth, o, format!("{}{}", scope.prefix, node.base));
                self.nets.implicit_loc[id] = Some((node.base.to_string(), node.loc.clone()));
                self.label(scope.id, 1, id, node.base.to_string());
                scope.binds.insert(node.base.to_string(), Bind::Net(id));
                Ok(Conn::Net(id))
            }
            None => Err(Error::at(&node.loc, format!("`{}` is not defined", node.base))),
        }
    }

    fn tuple(&mut self, nodes: &[Node], _loc: &Loc, scope: &mut Scope) -> Result<Conn> {
        let mut nets = Vec::new();
        for n in nodes {
            match self.node(n, scope)? {
                Conn::Net(id) => nets.push(id),
                Conn::Bundle(..) => return Err(Error::at(&n.loc, format!("`{}` is a bundle: a tuple holds single nets", n.show()))),
            }
        }
        Ok(Conn::Bundle(None, nets))
    }

    /// Resolves every node of a chain once, before any copy is emitted.
    fn pre<'c>(&mut self, elems: &'c [Elem], scope: &mut Scope) -> Result<Vec<R<'c>>> {
        let mut out = Vec::new();
        for e in elems {
            out.push(match e {
                Elem::Node(n) => R::Conn(self.node(n, scope)?, n.loc.clone()),
                Elem::Tuple(nodes, l) => R::Conn(self.tuple(nodes, l, scope)?, l.clone()),
                Elem::Call(name, call) => {
                    let (_, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                    if kind != Kind::Part {
                        return Err(Error::at(&call.loc, format!("a {} cannot be placed in a chain (v0)", kind_name(kind))));
                    }
                    R::Call(name.as_ref().map(|n| n.to_string()), call)
                }
                Elem::Branch(ch) => R::Branch(self.pre(&ch.elems, scope)?, ch.loc.clone()),
            });
        }
        if let Some(R::Call(_, call)) = out.last()
            && (out.len() > 1 || matches!(elems.first(), Some(Elem::Call(..))))
        {
            return Err(Error::at(&call.loc, format!("the chain ends on `{}`: its second end is left unconnected", show(&call.callee))));
        }
        Ok(out)
    }

    /// How many copies of the chain: 1, or the width of its bundles.
    fn width(&self, tree: &[R], loc: &Loc) -> Result<usize> {
        fn walk(t: &[R], out: &mut Vec<(Option<DefId>, usize, Loc)>) {
            for r in t {
                match r {
                    R::Conn(Conn::Bundle(i, nets), l) => out.push((i.clone(), nets.len(), l.clone())),
                    R::Branch(b, _) => walk(b, out),
                    _ => {}
                }
            }
        }
        // A single net joined directly to a bundle would short all its signals
        // together. Through a part it is fine: `v -- R(4.7k) -- i2c` is one
        // pull-up per line, `a -- [C(1pF) -- gnd]` one shunt per signal.
        fn shorts<'t>(t: &'t [R<'t>], before: Option<&'t R<'t>>) -> Option<Loc> {
            let mut prev = before;
            for r in t {
                if let (Some(R::Conn(a, _)), R::Conn(b, l)) = (prev, r)
                    && matches!(a, Conn::Net(_)) != matches!(b, Conn::Net(_))
                {
                    return Some(l.clone());
                }
                if let R::Branch(sub, _) = r {
                    if let Some(l) = shorts(sub, prev) {
                        return Some(l);
                    }
                    continue; // the main chain continues from the node before the branch
                }
                prev = Some(r);
            }
            None
        }
        if let Some(l) = shorts(tree, None) {
            return Err(Error::at(&l, "a single net joined directly to a bundle would short all its signals together"));
        }
        let mut bundles = Vec::new();
        walk(tree, &mut bundles);
        let Some((first_iface, w, _)) = bundles.first().cloned() else {
            return Ok(1);
        };
        for (i, n, l) in &bundles {
            if *n != w {
                return Err(Error::at(l, format!("bundles of different width in one chain ({w} and {n})")));
            }
            if let (Some(a), Some(b)) = (&first_iface, i)
                && a != b
            {
                return Err(Error::at(l, format!("`{}` and `{}` in one chain", self.defs.ifaces[a].name, self.defs.ifaces[b].name)));
            }
        }
        let _ = loc;
        Ok(w)
    }

    /// Emits copy `k` of a chain: bundles contribute their k-th signal, single
    /// nets are shared by every copy, parts are instantiated once per copy.
    fn emit(&mut self, tree: &[R], start: Option<usize>, k: usize, width: usize, scope: &mut Scope) -> Result<()> {
        let mut cur = start;
        for r in tree {
            match r {
                R::Conn(c, _) => {
                    let id = match c {
                        Conn::Net(n) => *n,
                        Conn::Bundle(_, nets) => nets[k],
                    };
                    if let Some(c) = cur {
                        self.nets.union(c, id);
                    }
                    cur = Some(id);
                }
                R::Call(name, call) => {
                    if name.is_some() && width > 1 {
                        return Err(Error::at(&call.loc, "a named part in a bundle chain would be created once per signal"));
                    }
                    let b = self.call(call, name.as_deref(), scope)?;
                    let Bind::Comp(ci) = b else { unreachable!() };
                    if let Some(n) = name
                        && scope.binds.insert(n.clone(), Bind::Comp(ci)).is_some()
                    {
                        return Err(Error::at(&call.loc, format!("`{n}` is already defined in this module")));
                    }
                    let nums: Vec<String> = self.comps[ci].part.pins.iter().map(|p| p.number.clone()).collect();
                    if nums.len() != 2 {
                        return Err(Error::at(
                            &call.loc,
                            format!("`{}` has {} pins: a chain needs a two-terminal part", show(&call.callee), nums.len()),
                        ));
                    }
                    // The ends: named in the chain, or the part's forward
                    // direction. A polarised part has to say.
                    let ends = match &call.ends {
                        Some(e) => {
                            let left = one_pin(&self.comps[ci].part, &e.left)?;
                            let right = one_pin(&self.comps[ci].part, &e.right)?;
                            if left == right {
                                return Err(Error::at(&e.loc, format!("both ends of `{}` are pin `{}`", show(&call.callee), e.left)));
                            }
                            (left, right)
                        }
                        None => {
                            let part = &self.comps[ci].part;
                            let forward = part.ends_or_pins().unwrap_or_default();
                            if part.polarized {
                                return Err(Error::at(
                                    &call.loc,
                                    format!(
                                        "`{}` is polarised: name its ends, `{}[{}, {}]`",
                                        show(&call.callee),
                                        show(&call.callee),
                                        part.pin_label(&forward.0),
                                        part.pin_label(&forward.1)
                                    ),
                                ));
                            }
                            forward
                        }
                    };
                    let a = self.pin_net(ci, &ends.0);
                    let b = self.pin_net(ci, &ends.1);
                    if let Some(c) = cur {
                        self.nets.union(c, a);
                    }
                    cur = Some(b);
                }
                R::Branch(sub, l) => {
                    if cur.is_none() {
                        return Err(Error::at(l, "a branch `[...]` must start from a node"));
                    }
                    self.emit(sub, cur, k, width, scope)?;
                }
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ identity

    /// A stable identity per component, independent of source order:
    /// `<module path>/<name>` for named components, otherwise
    /// `<module path>/<prefix>(<nets it touches>)`, the nets named as the
    /// module sees them (port, then local net, then `u.PIN` of a named
    /// component, else `_`). Twins get `[value]`, then `#n` in source order.
    fn identities(&mut self) -> Vec<String> {
        let mut labels: HashMap<(usize, usize), String> = HashMap::new();
        for sid in 0..self.scopes.len() {
            let mut l = self.scopes[sid].labels.clone();
            l.sort();
            for (_, _, net, label) in l {
                let r = self.nets.find(net);
                labels.entry((sid, r)).or_insert(label);
            }
        }
        for sid in 0..self.scopes.len() {
            for (name, ci) in self.scopes[sid].comps.clone() {
                let pins: Vec<(String, usize)> = self.comps[ci].pin_net.iter().map(|(k, v)| (k.clone(), *v)).collect();
                for (num, net) in pins {
                    let r = self.nets.find(net);
                    let p = &self.comps[ci].part;
                    let pin = p.pins.iter().find(|x| x.number == num).and_then(|x| x.name.clone()).unwrap_or(num);
                    labels.entry((sid, r)).or_insert(format!("{name}.{pin}"));
                }
            }
        }
        let paths = self.scope_paths(&labels);
        let mut keys = Vec::new();
        for ci in 0..self.comps.len() {
            let sid = self.comps[ci].scope;
            let path = paths[sid].clone();
            if let Some(name) = &self.comps[ci].name {
                keys.push(format!("{path}{name}"));
                continue;
            }
            let nets: Vec<usize> = self.comps[ci].pin_net.values().copied().collect();
            let mut l: Vec<String> = nets
                .into_iter()
                .map(|n| {
                    let r = self.nets.find(n);
                    labels.get(&(sid, r)).cloned().unwrap_or_else(|| "_".into())
                })
                .collect();
            l.sort();
            let prefix = self.comps[ci].part.field("prefix").unwrap_or("U");
            keys.push(format!("{path}{prefix}({})", l.join(",")));
        }
        let values: Vec<String> = self.comps.iter().map(|c| c.part.field("value").unwrap_or("").to_string()).collect();
        untwin(&mut keys, |i| format!("[{}]", values[i]));
        keys
    }

    /// `<parent path><instance>/` per scope. An unnamed module instance is its
    /// module name, plus its arguments when the parent has several of them.
    fn scope_paths(&mut self, labels: &HashMap<(usize, usize), String>) -> Vec<String> {
        let n = self.scopes.len();
        // local segment, made unique among the instances of the same parent
        let mut seg: Vec<String> = Vec::with_capacity(n);
        let mut args: Vec<String> = Vec::with_capacity(n);
        for sid in 0..n {
            let parent = self.scopes[sid].parent.unwrap_or(0);
            let (s, a) = match &self.scopes[sid].inst {
                Inst::Top => (String::new(), String::new()),
                Inst::Named(name) => (name.clone(), String::new()),
                Inst::Anon(m, a) => {
                    let a = a.clone();
                    let l: Vec<String> = a
                        .iter()
                        .map(|x| match *x {
                            Arg0::Net(net) => {
                                let r = self.nets.find(net);
                                labels.get(&(parent, r)).cloned().unwrap_or_else(|| "_".into())
                            }
                            Arg0::Comp(ci) => self.scopes[parent]
                                .comps
                                .iter()
                                .find(|(_, c)| *c == ci)
                                .map_or_else(|| "_".into(), |(name, _)| name.clone()),
                        })
                        .collect();
                    (m.clone(), format!("({})", l.join(",")))
                }
            };
            // the parent index keeps siblings of different parents apart
            seg.push(format!("{}\u{0}{s}", self.scopes[sid].parent.unwrap_or(usize::MAX)));
            args.push(a);
        }
        untwin(&mut seg, |i| args[i].clone());
        let mut paths: Vec<String> = Vec::with_capacity(n);
        for sid in 0..n {
            let own = seg[sid].split_once('\u{0}').map_or("", |(_, s)| s);
            paths.push(match self.scopes[sid].parent {
                None => String::new(),
                Some(p) => format!("{}{own}/", paths[p]),
            });
        }
        paths
    }

    /// Designators: explicit `ref`, then the lock, then the next free number
    /// (above everything in the lock, so a removed number is not reused at
    /// once). Returns the designators and the new lock.
    fn designators(&self, keys: &[String]) -> (Vec<String>, Vec<(String, String)>, Vec<String>) {
        let prefix = |ci: usize| self.comps[ci].part.field("prefix").unwrap_or("U").to_string();
        let mut taken: BTreeSet<String> = self.comps.iter().filter_map(|c| c.ref_.clone()).collect();
        let locked: HashMap<&str, &str> = self.lock.iter().map(|(r, k)| (k.as_str(), r.as_str())).collect();
        let mut refs: Vec<Option<String>> = self.comps.iter().map(|c| c.ref_.clone()).collect();
        for (ci, slot) in refs.iter_mut().enumerate() {
            if slot.is_some() {
                continue;
            }
            if let Some(&r) = locked.get(keys[ci].as_str())
                && split_ref(r).0 == prefix(ci)
                && taken.insert(r.to_string())
            {
                *slot = Some(r.to_string());
            }
        }
        let mut next: HashMap<String, usize> = HashMap::new();
        for r in self.lock.iter().map(|(r, _)| r).chain(&taken) {
            let (p, n) = split_ref(r);
            let e = next.entry(p.to_string()).or_insert(self.ref_base);
            *e = (*e).max(n);
        }
        let mut fresh = Vec::new();
        for (ci, slot) in refs.iter_mut().enumerate() {
            if slot.is_some() {
                continue;
            }
            let p = prefix(ci);
            let n = next.entry(p.clone()).or_insert(self.ref_base);
            loop {
                *n += 1;
                let r = format!("{p}{n}");
                if taken.insert(r.clone()) {
                    *slot = Some(r);
                    break;
                }
            }
            fresh.push(ci);
        }
        let refs: Vec<String> = refs.into_iter().map(Option::unwrap).collect();
        // the new lock: kept entries in their order, new ones appended
        let current: BTreeSet<(&str, &str)> =
            (0..keys.len()).filter(|&ci| self.comps[ci].ref_.is_none()).map(|ci| (refs[ci].as_str(), keys[ci].as_str())).collect();
        let mut lock = Vec::new();
        let mut notes = Vec::new();
        for (r, k) in &self.lock {
            if current.contains(&(r.as_str(), k.as_str())) {
                lock.push((r.clone(), k.clone()));
            } else {
                notes.push(format!("{r} removed ({k})"));
            }
        }
        for &ci in &fresh {
            lock.push((refs[ci].clone(), keys[ci].clone()));
            if !self.lock.is_empty() {
                notes.push(format!("{} new ({})", refs[ci], keys[ci]));
            }
        }
        (refs, lock, notes)
    }

    // ------------------------------------------------------------ directions

    /// Pin directions on each net (spec §9). Errors only for what cannot
    /// work: outputs fighting (`Out`, `PowerOut`, and `Out` against an open
    /// collector/emitter), a pin marked `Nc` (not connected inside the part)
    /// wired to something, and inputs that nothing drives. A net reaching a
    /// port of the top module is driven from outside the sheet. `Unspecified`
    /// and `Free` pins are not checked and count as possible drivers.
    fn check_directions(
        &mut self,
        members: &BTreeMap<usize, Vec<(usize, String)>>,
        names: &HashMap<usize, String>,
        refs: &[String],
    ) -> Result<()> {
        let ports = self.top_ports.clone();
        let external: BTreeSet<usize> = ports.into_iter().map(|n| self.nets.find(n)).collect();
        let mut errs = Vec::new();
        for (r, pins) in members {
            let net = names.get(r).map_or("?".to_string(), |n| format!("`{n}`"));
            let pins: Vec<(usize, String, String, &str)> = pins
                .iter()
                .map(|(ci, num)| {
                    let p = self.comps[*ci].part.pins.iter().find(|x| x.number == *num);
                    let label = p.and_then(|x| x.name.clone()).filter(|n| !n.is_empty() && n != "~").unwrap_or(num.clone());
                    (*ci, format!("{}.{label}", refs[*ci]), num.clone(), p.map_or("Unspecified", |x| x.dir.as_str()))
                })
                .collect();
            let show =
                |v: &[&(usize, String, String, &str)]| v.iter().map(|(_, n, _, d)| format!("{n} ({d})")).collect::<Vec<_>>().join(", ");
            let of = |ds: &[&str]| pins.iter().filter(|p| ds.contains(&p.3)).collect::<Vec<_>>();
            if pins.len() > 1 || external.contains(r) {
                // one error per pin name: `NC = 1, 2, 13, 14` is one group
                let mut groups: Vec<(usize, &str, Vec<&str>)> = Vec::new();
                for nc in of(&["Nc"]) {
                    match groups.iter_mut().find(|g| g.0 == nc.0 && g.1 == nc.1) {
                        Some(g) => g.2.push(&nc.2),
                        None => groups.push((nc.0, &nc.1, vec![&nc.2])),
                    }
                }
                for (ci, name, mut nums) in groups {
                    nums.sort_by_key(|n| (n.parse::<u32>().unwrap_or(u32::MAX), n.to_string()));
                    let which = if nums.len() > 1 { format!("pins {}", nums.join(", ")) } else { format!("pin {}", nums[0]) };
                    errs.push(Error::at(
                        &self.comps[ci].loc,
                        format!("{name} ({which}) is marked not connected (Nc) in its symbol, but it is on net {net}"),
                    ));
                }
            }
            let push_pull = of(&["Out", "PowerOut"]);
            let open = of(&["Od", "Oe"]);
            // Multiple pins from the same named group on the same component
            // (e.g. `pin VOUT = 2, 3 : PowerOut;`) are paralleled by the symbol,
            // not fighting outputs.
            let mut pp_drivers: Vec<(usize, &str)> = Vec::new();
            for p in &push_pull {
                let key = (p.0, p.1.as_str());
                if !pp_drivers.contains(&key) {
                    pp_drivers.push(key);
                }
            }
            if pp_drivers.len() > 1 || (!pp_drivers.is_empty() && !open.is_empty()) {
                let all: Vec<_> = push_pull.iter().chain(&open).copied().collect();
                errs.push(Error::at(&self.comps[all[1].0].loc, format!("net {net} has several outputs driving it: {}", show(&all))));
            }
            let inputs = of(&["In", "PowerIn"]);
            if !inputs.is_empty() && inputs.len() == pins.len() && !external.contains(r) {
                errs.push(Error::at(
                    &self.comps[inputs[0].0].loc,
                    format!("net {net} has only inputs, nothing drives it: {}", show(&inputs)),
                ));
            }
        }
        match errs.len() {
            0 => Ok(()),
            _ => Err(Error::many(errs)),
        }
    }

    /// Every pin is used, like every variant in a Rust `match`: connected to
    /// something, marked `nc`, or `Nc`/`Free` in its symbol (a net with a
    /// single connection is checked apart). Pins sharing a name count once; a module
    /// instantiated several times reports its components once.
    fn check_unconnected(&mut self, members: &BTreeMap<usize, Vec<(usize, String)>>, external: &BTreeSet<usize>) -> Result<()> {
        let mut errs = Vec::new();
        let mut seen = BTreeSet::new();
        for c in &self.comps {
            let who = match &c.name {
                Some(n) => format!("`{n}` ({})", c.part.name),
                None => format!("`{}`", c.part.name),
            };
            let mut missing: Vec<String> = Vec::new();
            let mut nc_conflict: Vec<String> = Vec::new();
            for p in &c.part.pins {
                let connected = c.pin_net.get(&p.number).is_some_and(|&n| {
                    let r = self.nets.find(n);
                    members.get(&r).is_some_and(|m| m.len() >= 2) || self.nets.explicit[r] || external.contains(&r)
                });
                let label = p.name.clone().filter(|n| !n.is_empty() && n != "~").unwrap_or(p.number.clone());
                if c.nc.contains(&p.number) && c.pin_net.contains_key(&p.number) {
                    if !nc_conflict.contains(&label) {
                        nc_conflict.push(label);
                    }
                    continue;
                }
                let used = p.dir == "Nc" || p.dir == "Free" || c.nc.contains(&p.number) || connected;
                if !used && !missing.contains(&label) {
                    missing.push(label);
                }
            }
            if !nc_conflict.is_empty() {
                let s = if nc_conflict.len() > 1 { "s" } else { "" };
                let msg = format!("{who}: pin{s} {} marked `nc` and also connected", nc_conflict.join(", "));
                if seen.insert(format!("{:?} {msg}", c.loc)) {
                    errs.push(Error::at(&c.loc, msg));
                }
            }
            if missing.is_empty() {
                continue;
            }
            let node = |pin: &String| {
                let pin = if crate::ide::is_ident(pin) { format!(".{pin}") } else { format!("[{pin:?}]") };
                format!("{}{pin}", c.name.as_deref().unwrap_or("_"))
            };
            let (s, them) = if missing.len() > 1 { ("s", "them") } else { ("", "it") };
            let hint = match &c.name {
                Some(_) => format!("; connect {them} or mark {them} `nc {};`", missing.iter().map(node).collect::<Vec<_>>().join(", ")),
                None => String::new(),
            };
            let msg = format!("{who}: unconnected pin{s} {}{hint}", missing.join(", "));
            if !seen.insert(format!("{:?} {msg}", c.loc)) {
                continue;
            }
            errs.push(Error::at(&c.loc, msg));
        }
        match errs.len() {
            0 => Ok(()),
            _ => Err(Error::many(errs)),
        }
    }

    // ------------------------------------------------------------ output

    pub fn finish(mut self, top: &str) -> Result<Design> {
        // pins per net
        let mut members: BTreeMap<usize, Vec<(usize, String)>> = BTreeMap::new();
        for ci in 0..self.comps.len() {
            let pins: Vec<(String, usize)> = self.comps[ci].pin_net.iter().map(|(k, v)| (k.clone(), *v)).collect();
            for (num, n) in pins {
                let r = self.nets.find(n);
                members.entry(r).or_default().push((ci, num));
            }
        }
        // implicit nets with a single connection: almost always a typo
        let roots: Vec<usize> = (0..self.nets.parent.len()).filter(|&i| self.nets.find(i) == i).collect();
        for &r in &roots {
            if let Some((name, loc)) = &self.nets.implicit_loc[r] {
                let count = members.get(&r).map_or(0, |m| m.len());
                if !self.nets.explicit[r] && count < 2 {
                    return Err(Error::at(
                        loc,
                        format!("net `{name}` has a single connection: typo? If intended, declare it with `net {name};`"),
                    ));
                }
            }
        }
        let external: BTreeSet<usize> = self.top_ports.clone().into_iter().map(|n| self.nets.find(n)).collect();
        self.check_unconnected(&members, &external)?;
        let mut explicit_refs: BTreeSet<&str> = BTreeSet::new();
        for c in &self.comps {
            if let Some(r) = &c.ref_
                && !explicit_refs.insert(r.as_str())
            {
                return Err(Error::at(&c.loc, format!("duplicate designator `{r}`")));
            }
        }
        // names
        let mut names: HashMap<usize, String> = HashMap::new();
        let mut used: BTreeSet<String> = BTreeSet::new();
        let mut anon = 0;
        for &r in &roots {
            let count = members.get(&r).map_or(0, |m| m.len());
            let name = match &self.nets.cand[r] {
                Some(c) => c.name.clone(),
                None if count >= 2 => {
                    anon += 1;
                    format!("_N{anon}")
                }
                None => continue,
            };
            let mut unique = name.clone();
            let mut k = 2;
            while !used.insert(unique.clone()) {
                unique = format!("{name}_{k}");
                k += 1;
            }
            names.insert(r, unique);
        }
        // designators
        let keys = self.identities();
        let (refs, lock, lock_notes) = self.designators(&keys);
        self.check_directions(&members, &names, &refs)?;
        // output
        let mut ports = Vec::new();
        for n in self.top_ports.clone() {
            let r = self.nets.find(n);
            if let Some(name) = names.get(&r)
                && !ports.contains(name)
            {
                ports.push(name.clone());
            }
        }
        let mut comps = Vec::new();
        for (i, c) in self.comps.iter().enumerate() {
            let mut pins = Vec::new();
            for (num, n) in &c.pin_net {
                let r = self.nets.find(*n);
                if let Some(name) = names.get(&r) {
                    pins.push((num.clone(), name.clone()));
                }
            }
            comps.push(OutComp {
                ref_: refs[i].clone(),
                path: keys[i].clone(),
                part: c.part.name.clone(),
                part_id: c.part.lineage.last().cloned().unwrap_or_default(),
                lineage: c.part.lineage.clone(),
                bom_fields: Vec::new(),
                fitted: true,
                lib_id: c.part.lib_id.clone(),
                fields: c.part.fields.iter().filter(|(k, v)| k != "prefix" && !v.is_empty()).cloned().collect(),
                symbol_pins: c.part.pins.iter().map(|p| (p.number.clone(), p.name.clone().unwrap_or_default(), p.dir.clone())).collect(),
                pins,
                nc: c.nc.iter().cloned().collect(),
                end: c.end.clone(),
            });
        }
        let mut net_list: Vec<(&String, usize)> = names.iter().map(|(r, n)| (n, *r)).collect();
        net_list.sort();
        let nets = net_list
            .iter()
            .map(|(name, r)| {
                let nodes =
                    members.get(r).map(|m| m.iter().map(|(ci, num)| (refs[*ci].clone(), num.clone())).collect()).unwrap_or_default();
                ((*name).clone(), nodes)
            })
            .collect();
        Ok(Design {
            top: top.to_string(),
            ports,
            comps,
            nets,
            lock,
            lock_notes,
            warnings: Vec::new(),
            bom_missing: Vec::new(),
            bom_hits: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------- design

/// The elaborated circuit, before serialization: the BOM step fills in
/// fields here before the IR is written.
pub struct Design {
    pub top: String,
    pub ports: Vec<String>,
    pub comps: Vec<OutComp>,
    pub nets: Vec<(String, Vec<(String, String)>)>,
    /// The new weft.lock: (designator, identity).
    pub lock: Vec<(String, String)>,
    /// Designators added or removed with respect to the old lock.
    pub lock_notes: Vec<String>,
    /// Problems that do not stop the build (BOM).
    pub warnings: Vec<Error>,
    /// Components without a field `[bom] required` asks for: warnings, errors
    /// when the BOM is exported.
    pub bom_missing: Vec<Error>,
    /// What each BOM entry matches: (the end of its head, designators).
    pub bom_hits: Vec<(Loc, Vec<String>)>,
}

pub struct OutComp {
    pub ref_: String,
    pub path: String,
    /// The weft part name (`R0402`, `R`).
    pub part: String,
    /// The part's definition.
    pub part_id: DefId,
    /// Its composition chain, root first (`Device::C`, `dcdc::C0805`): a BOM
    /// entry for any of them can apply.
    pub lineage: Vec<DefId>,
    /// Fields filled in from the BOM file.
    pub bom_fields: Vec<String>,
    /// `fitted = false` in the BOM file: not assembled (DNP), exempt from
    /// `[bom] required` except `footprint`, kept out of the JLCPCB BOM.
    pub fitted: bool,
    pub lib_id: String,
    /// Non-empty fields set in the source, `value` and `footprint` included;
    /// then the BOM file's.
    pub fields: Vec<(String, String)>,
    /// (number, name, direction)
    pub symbol_pins: Vec<(String, String, String)>,
    /// (pin number, net name), connected pins only.
    pub pins: Vec<(String, String)>,
    pub nc: Vec<String>,
    /// The closing `)` of the call that created it (not in the IR): for the
    /// language server.
    pub end: Loc,
}

impl OutComp {
    pub fn field(&self, k: &str) -> Option<&str> {
        self.fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str())
    }

    pub fn set_field(&mut self, k: &str, v: &str) {
        match self.fields.iter_mut().find(|(f, _)| f == k) {
            Some(slot) => slot.1 = v.to_string(),
            None => self.fields.push((k.to_string(), v.to_string())),
        }
    }
}

impl Design {
    /// IR version 0 (see `.agents/skills/weft-dev/SKILL.md`).
    pub fn to_json(&self) -> String {
        let list = |v: Vec<String>| v.join(", ");
        let mut out = format!(
            "{{\n  \"version\": 0,\n  \"top\": {},\n  \"ports\": [{}],\n  \"components\": [\n",
            js(&self.top),
            list(self.ports.iter().map(|p| js(p)).collect())
        );
        for (i, c) in self.comps.iter().enumerate() {
            let fields =
                c.fields.iter().filter(|(k, _)| k != "value" && k != "footprint").map(|(k, v)| format!("{}: {}", js(k), js(v))).collect();
            let symbol_pins = c.symbol_pins.iter().map(|(n, name, d)| format!("[{}, {}, {}]", js(n), js(name), js(d))).collect();
            let pins = c.pins.iter().map(|(n, net)| format!("{}: {}", js(n), js(net))).collect();
            out.push_str(&format!(
                "    {{\"ref\": {}, \"path\": {}, \"part\": {}, \"lib_id\": {}, \"value\": {}, \"footprint\": {}, \"fitted\": {},\n     \"fields\": {{{}}},\n     \"symbol_pins\": [{}],\n     \"pins\": {{{}}},\n     \"nc\": [{}]}}{}\n",
                js(&c.ref_),
                js(&c.path),
                js(&c.part),
                js(&c.lib_id),
                js(c.field("value").unwrap_or("")),
                js(c.field("footprint").unwrap_or("")),
                c.fitted,
                list(fields),
                list(symbol_pins),
                list(pins),
                list(c.nc.iter().map(|n| js(n)).collect()),
                if i + 1 < self.comps.len() { "," } else { "" }
            ));
        }
        out.push_str("  ],\n  \"nets\": [\n");
        for (i, (name, nodes)) in self.nets.iter().enumerate() {
            let nodes = nodes.iter().map(|(r, n)| format!("[{}, {}]", js(r), js(n))).collect();
            out.push_str(&format!(
                "    {{\"name\": {}, \"nodes\": [{}]}}{}\n",
                js(name),
                list(nodes),
                if i + 1 < self.nets.len() { "," } else { "" }
            ));
        }
        out.push_str("  ]\n}\n");
        out
    }
}

/// Makes keys unique: twins get `extra(i)`, then `#n` in order.
fn untwin(keys: &mut [String], extra: impl Fn(usize) -> String) {
    let count = |keys: &[String]| {
        let mut c: HashMap<String, usize> = HashMap::new();
        for k in keys {
            *c.entry(k.clone()).or_default() += 1;
        }
        c
    };
    let c = count(keys);
    for i in 0..keys.len() {
        if c[&keys[i]] > 1 {
            keys[i] = format!("{}{}", keys[i], extra(i));
        }
    }
    let c = count(keys);
    let mut seen: HashMap<String, usize> = HashMap::new();
    for k in keys.iter_mut() {
        if c[k] > 1 {
            let n = seen.entry(k.clone()).or_default();
            *n += 1;
            *k = format!("{k}#{n}");
        }
    }
}

/// "R12" -> ("R", 12)
fn split_ref(r: &str) -> (&str, usize) {
    let digits = r.len() - r.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (p, n) = r.split_at(r.len() - digits);
    (p, n.parse().unwrap_or(0))
}

fn js(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_file;
    use std::sync::Arc;

    const PARTS: &str = r#"
part R = kicad "Device:R" { prefix = "R"; pins 1, 2 : Passive; }
part Reg = kicad "Lib:Reg" {
  prefix = "U";
  pin VIN = 1 : PowerIn;
  pin VOUT = 2, 3 : PowerOut;
  pin GND = 4 : PowerIn;
  pin NC = 5 : Nc;
}
"#;

    fn run(src: &str) -> Result<Design> {
        let full = format!("{PARTS}\n{src}");
        let items = Arc::new(parse_file(&full, "t.weft")?);
        let files = vec![SourceFile { path: "t.weft".into(), label: "t".into(), items, imports: Vec::new() }];
        let defs = collect(&files)?;
        let top_id = defs.top("Root")?;
        let mut e = Elab::new(&defs);
        e.top(&top_id)?;
        e.finish("Root")
    }

    fn err(src: &str) -> String {
        match run(src) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected elaboration error for:\n{src}"),
        }
    }

    #[test]
    fn rejects_floating_chain_start_and_standalone_or_self_loop_pins() {
        assert!(err("module Root() { net GND; R(1k) -- GND; }").contains("starts on `R`"));
        assert!(err("module Root() { net VCC; r = R(1k); r.1; r.2 ~ VCC; }").contains("connects nothing"));
        assert!(err("module Root() { net VCC; r = R(1k); r.1 ~ r.1; r.2 ~ VCC; }").contains("unconnected pin"));
        // connecting two distinct pins of the same component is allowed
        assert!(run("module Root() { r = R(1k); r.1 ~ r.2; }").is_ok());
    }

    #[test]
    fn rejects_shadowing_duplicate_refs_nc_conflict_and_empty_interface() {
        assert!(err("module Root() { net x, GND; x: R(1k); x.1 ~ GND; x.2 ~ GND; }").contains("already defined"));
        assert!(
            err("module Root() { net A, B; A -- R(1k, ref = \"R1\") -- B; A -- R(2k, ref = \"R1\") -- B; }")
                .contains("duplicate designator `R1`")
        );
        assert!(err("module Root() { net A, B; A -- R(1k, ref = \"R 1\") -- B; }").contains("invalid designator"));
        assert!(err("module Root() { net A; r = R(1k); nc r.1; r.1 ~ A; r.2 ~ A; }").contains("marked `nc` and also connected"));
        assert!(err("interface Empty {} module Root() {}").contains("has no signals"));
    }

    #[test]
    fn direction_checks_handle_port_nc_and_multipin_power_out() {
        // Nc pin wired directly to a top-level port is caught
        assert!(
            err("module Root(VIN, VOUT, GND, P) { u = Reg(); u.VIN ~ VIN; u.VOUT ~ VOUT; u.GND ~ GND; u.NC ~ P; }")
                .contains("marked not connected (Nc)")
        );
        // Single regulator with multi-pin VOUT = 2, 3 : PowerOut does not fight itself
        assert!(run("module Root(VIN, VOUT, GND) { u = Reg(); u.VIN ~ VIN; u.VOUT ~ VOUT; u.GND ~ GND; }").is_ok());
        // Two separate regulators driving VOUT still fail
        assert!(
            err("module Root(VIN, VOUT, GND) {
               a = Reg(); a.VIN ~ VIN; a.VOUT ~ VOUT; a.GND ~ GND;
               b = Reg(); b.VIN ~ VIN; b.VOUT ~ VOUT; b.GND ~ GND;
             }")
            .contains("several outputs driving it")
        );
    }
}
