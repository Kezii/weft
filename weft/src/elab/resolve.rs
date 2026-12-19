//! Cross-file symbol table and definition resolution: parts, composition
//! chains, interfaces, modules, and reachability (dead modules).

use crate::diag::{Error, Fix, Loc, Result};
use crate::parse::*;
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

pub const DIRS: &[&str] = &["In", "Out", "Io", "Od", "Oe", "Tri", "Passive", "PowerIn", "PowerOut", "Nc", "Free", "Unspecified"];

/// Fields an instance can always set, besides the part's own.
pub const INSTANCE_FIELDS: &[&str] = &["value", "footprint", "datasheet", "ref", "fitted", "bom", "tol", "voltage", "current", "power"];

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
    /// Canonical path of `path`, computed once on load.
    pub canon: PathBuf,
    /// Short name used in messages: `kicad::Device`, `usb_c`.
    pub label: String,
    /// The parsed items, shared with the other compilations of a session
    /// when the file is served from the parse cache.
    pub items: Arc<Vec<Item>>,
    pub imports: Vec<Import>,
}

/// A definition: (file index, name).
pub type DefId = (usize, String);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

#[derive(Clone, Debug)]
pub struct Pin {
    pub number: String,
    pub name: Option<String>,
    pub dir: String,
}

pub const MAX_ARRAY_LEN: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Shape {
    /// A single scalar net.
    Net,
    /// An instance of a named `interface` definition.
    Iface(DefId),
    /// A homogeneous 1D array of `len` elements (`dq[64]`, `dqs[8]: DiffPair`).
    Array(usize, Box<Shape>),
    /// An ad-hoc tuple `(a, b, ...)` of `len` flattened wires.
    Tuple(usize),
}

#[derive(Clone, Debug)]
pub struct IfaceField {
    pub name: String,
    pub shape: Shape,
    pub offset: usize,
    pub stride: usize,
}

#[derive(Clone, Debug)]
pub struct Iface {
    pub name: String,
    pub fields: Vec<IfaceField>,
    /// Flattened signal suffixes suitable for KiCad net/port names (`p`, `a_0`, `dqs_0_p`).
    pub signals: Vec<String>,
    /// Flattened human-readable signal paths (`p`, `a[0]`, `dqs[0].p`).
    pub display_signals: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct PartIface {
    pub name: String,
    pub shape: Shape,
    /// One pin name or number per leaf wire of `shape`, in flat leaf order.
    pub pins: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    pub lib_id: String,
    pub fields: Vec<(String, String)>,
    pub pins: Vec<Pin>,
    /// `(alias_name, target_pin_numbers)`
    pub aliases: Vec<(String, Vec<String>)>,
    pub ifaces: Vec<PartIface>,
    /// Composition chain, root first: [Device::R, usb_c::R0402].
    pub lineage: Vec<DefId>,
    /// The two ends of a two-terminal, in its forward direction. `None`: the
    /// order the pins are declared in.
    pub ends: Option<(String, String)>,
    /// A polarised two-terminal must name its ends in a chain.
    pub polarized: bool,
    /// Optional default `fitted` flag from `part` definition.
    pub fitted: Option<bool>,
    /// Optional default `bom` (`in_bom`) flag from `part` definition.
    pub in_bom: Option<bool>,
}

impl Part {
    pub fn field(&self, k: &str) -> Option<&str> {
        self.fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str())
    }

    pub(crate) fn set_field(&mut self, k: &str, v: &str) {
        match self.fields.iter_mut().find(|(f, _)| f == k) {
            Some(slot) => slot.1 = v.to_string(),
            None => self.fields.push((k.to_string(), v.to_string())),
        }
    }

    /// A pin as the source would write it: its name, or its number.
    pub(crate) fn pin_label(&self, number: &str) -> String {
        match self.pins.iter().find(|p| p.number == number).and_then(|p| p.name.as_deref()) {
            Some(n) if crate::lex::is_ident(n) => n.to_string(),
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

    /// Pin numbers matching a pin name, an alias, or a pin number.
    pub(crate) fn lookup(&self, s: &str) -> Vec<String> {
        let by_name: Vec<String> = self.pins.iter().filter(|p| p.name.as_deref() == Some(s)).map(|p| p.number.clone()).collect();
        if !by_name.is_empty() {
            return by_name;
        }
        if let Some((_, nums)) = self.aliases.iter().find(|(a, _)| a == s) {
            return nums.clone();
        }
        self.pins.iter().filter(|p| p.number == s).map(|p| p.number.clone()).collect()
    }

    pub(crate) fn pin_names(&self) -> String {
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
    locals: Vec<HashMap<&'a str, Kind>>,
    raw_parts: Vec<HashMap<&'a str, &'a PartDef>>,
    /// Resolved parts: user-defined parts are populated eagerly in `collect`,
    /// while generated KiCad library parts are resolved lazily on first use.
    parts: RefCell<HashMap<DefId, Arc<Part>>>,
    pub(crate) ifaces: HashMap<DefId, Iface>,
    pub(crate) modules: HashMap<DefId, &'a ModuleDef>,
}

impl<'a> Defs<'a> {
    pub(crate) fn label(&self, id: &DefId) -> String {
        format!("{}::{}", self.files[id.0].label, id.1)
    }

    /// Resolves a name as seen from `file`.
    pub(crate) fn resolve(&self, file: usize, path: &[String], loc: &Loc) -> Result<(DefId, Kind)> {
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
        Loc::point(self.files[i].path.as_str(), 1, 1)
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
            m.for_each_call(|_, call| {
                if let Ok((to, Kind::Module)) = self.resolve(id.0, &call.callee, &call.loc)
                    && !live.contains(&to)
                {
                    queue.push(to);
                }
            });
        }
        let mut dead: Vec<&'a ModuleDef> = Vec::new();
        for (id, m) in &self.modules {
            if live.contains(id) || crate::home::generated(&self.files[id.0].canon) {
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
        let loc = Loc::point("", 0, 0);
        self.resolve(file, path, &loc).ok()
    }

    pub fn part(&self, id: &DefId) -> Option<Arc<Part>> {
        self.part_checked(id).ok()
    }

    pub(crate) fn part_checked(&self, id: &DefId) -> Result<Arc<Part>> {
        if let Some(p) = self.parts.borrow().get(id) {
            return Ok(Arc::clone(p));
        }
        self.resolve_part(id, &mut Vec::new())
    }

    pub fn iface(&self, id: &DefId) -> Option<&Iface> {
        self.ifaces.get(id)
    }

    pub fn shape_stride(&self, shape: &Shape) -> usize {
        match shape {
            Shape::Net => 1,
            Shape::Iface(id) => self.ifaces.get(id).map_or(0, |i| i.signals.len()),
            Shape::Array(n, elem) => n * self.shape_stride(elem),
            Shape::Tuple(n) => *n,
        }
    }

    pub fn shape_name(&self, shape: &Shape) -> String {
        match shape {
            Shape::Net => "net".into(),
            Shape::Iface(id) => self.ifaces.get(id).map_or_else(|| id.1.clone(), |i| i.name.clone()),
            Shape::Array(n, elem) => format!("{}[{n}]", self.shape_name(elem)),
            Shape::Tuple(n) => format!("({n} signals)"),
        }
    }

    /// `(net_suffix, display_suffix)` for every leaf wire of `shape`.
    /// For `Iface(DiffPair)`: `[("p", ".p"), ("n", ".n")]`.
    /// For `Array(2, Iface(DiffPair))`: `[("0_p", "[0].p"), ("0_n", "[0].n"), ...]`.
    pub fn shape_leaves(&self, shape: &Shape) -> Vec<(String, String)> {
        match shape {
            Shape::Net => vec![(String::new(), String::new())],
            Shape::Tuple(n) => (0..*n).map(|i| (i.to_string(), format!("[{i}]"))).collect(),
            Shape::Iface(id) => match self.ifaces.get(id) {
                Some(iface) => iface.signals.iter().zip(&iface.display_signals).map(|(s, d)| (s.clone(), format!(".{d}"))).collect(),
                None => Vec::new(),
            },
            Shape::Array(n, elem) => {
                let sub = self.shape_leaves(elem);
                let mut out = Vec::with_capacity(n * sub.len());
                for i in 0..*n {
                    for (ns, ds) in &sub {
                        let net_s = if ns.is_empty() { i.to_string() } else { format!("{i}_{ns}") };
                        let disp_s = format!("[{i}]{ds}");
                        out.push((net_s, disp_s));
                    }
                }
                out
            }
        }
    }

    pub fn module(&self, id: &DefId) -> Option<&'a ModuleDef> {
        self.modules.get(id).copied()
    }

    pub fn file_label(&self, file: usize) -> &str {
        &self.files[file].label
    }

    /// The definitions of a file: (name, kind).
    pub fn items_of(&self, file: usize) -> Vec<(String, Kind)> {
        let mut v: Vec<(String, Kind)> = self.locals[file].iter().map(|(&n, &k)| (n.to_string(), k)).collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// Names usable without a namespace in `file`: its own definitions, items
    /// imported by name, and glob imports (a name in several globs is left out,
    /// as it would be ambiguous).
    pub fn visible(&self, file: usize) -> Vec<(String, Kind, DefId)> {
        let mut v: Vec<(String, Kind, DefId)> =
            self.locals[file].iter().map(|(&n, &k)| (n.to_string(), k, (file, n.to_string()))).collect();
        let mut globbed: HashMap<&'a str, Vec<(Kind, DefId)>> = HashMap::new();
        for imp in &self.files[file].imports {
            match imp {
                Import::Item { alias, file: f, name, .. } => {
                    if let Some(&k) = self.locals[*f].get(name.as_str())
                        && !v.iter().any(|(x, ..)| x == alias)
                    {
                        v.push((alias.clone(), k, (*f, name.clone())));
                    }
                }
                Import::Glob { file: f } => {
                    for (&n, &k) in &self.locals[*f] {
                        let entry = globbed.entry(n).or_default();
                        let id = (*f, n.to_string());
                        if !entry.iter().any(|(_, existing)| *existing == id) {
                            entry.push((k, id));
                        }
                    }
                }
                Import::Namespace { .. } => {}
            }
        }
        for (n, mut found) in globbed {
            if found.len() == 1 && !v.iter().any(|(x, ..)| x == n) {
                let (k, id) = found.pop().unwrap();
                v.push((n.to_string(), k, id));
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
    /// Validates every explicit item import (`use x::Foo;` / `use x::{Foo};`)
    /// in non-generated files. Kept separate from `collect` so IDE queries
    /// remain usable while the user is still editing an import list.
    pub fn validate_imports(&self) -> Result<()> {
        let mut errs = Vec::new();
        for f in self.files {
            if crate::home::generated(&f.canon) {
                continue;
            }
            for imp in &f.imports {
                if let Import::Item { file: target, name, loc, .. } = imp
                    && !self.locals[*target].contains_key(name.as_str())
                {
                    errs.push(Error::at(loc, format!("`{}` has no `{name}`", self.files[*target].label)));
                }
            }
        }
        if errs.is_empty() { Ok(()) } else { Err(Error::many(errs)) }
    }
}

pub fn collect(files: &[SourceFile]) -> Result<Defs<'_>> {
    let mut locals: Vec<HashMap<&str, Kind>> = Vec::with_capacity(files.len());
    let mut raw_parts: Vec<HashMap<&str, &PartDef>> = Vec::with_capacity(files.len());
    let mut eager_parts: Vec<DefId> = Vec::new();
    let mut raw_ifaces: Vec<(DefId, &InterfaceDef)> = Vec::new();
    let mut modules = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        let is_gen = crate::home::generated(&f.canon);
        let mut loc_map: HashMap<&str, Kind> = HashMap::with_capacity(f.items.len());
        let mut part_map: HashMap<&str, &PartDef> = HashMap::new();
        for it in f.items.iter() {
            let (name, kind, loc) = match it {
                Item::Part(p) => (p.name.text.as_str(), Kind::Part, &p.name.loc),
                Item::Interface(i) => (i.name.text.as_str(), Kind::Interface, &i.name.loc),
                Item::Module(m) => (m.name.text.as_str(), Kind::Module, &m.name.loc),
                Item::Use { .. } | Item::Bom(_) => continue,
            };
            if loc_map.insert(name, kind).is_some() {
                return Err(Error::at(loc, format!("`{name}` is defined twice in this file")));
            }
            match it {
                Item::Part(p) => {
                    part_map.insert(name, p);
                    if !is_gen {
                        eager_parts.push((fi, name.to_string()));
                    }
                }
                Item::Interface(i) => raw_ifaces.push(((fi, name.to_string()), i)),
                Item::Module(m) => {
                    for (i, p) in m.ports.iter().enumerate() {
                        if m.ports[..i].iter().any(|q| q.name == p.name) {
                            return Err(Error::at(&p.name.loc, format!("module `{}`: port `{}` declared twice", m.name, p.name)));
                        }
                    }
                    modules.insert((fi, name.to_string()), m);
                }
                Item::Use { .. } | Item::Bom(_) => {}
            }
        }
        locals.push(loc_map);
        raw_parts.push(part_map);
    }
    let mut defs = Defs { files, locals, raw_parts, parts: RefCell::new(HashMap::new()), ifaces: HashMap::new(), modules };
    let raw_iface_map: HashMap<DefId, &InterfaceDef> = raw_ifaces.iter().cloned().collect();
    for (id, _) in &raw_ifaces {
        resolve_iface(&mut defs, &raw_iface_map, id, &mut Vec::new())?;
    }
    for id in eager_parts {
        defs.resolve_part(&id, &mut Vec::new())?;
    }
    Ok(defs)
}

pub(crate) fn eval_static_int(expr: &IntExpr) -> Result<i64> {
    match expr {
        IntExpr::Lit(v, _) => Ok(*v),
        IntExpr::Var(n) => Err(Error::at(&n.loc, format!("`{n}`: expected a constant integer here"))),
        IntExpr::Neg(inner, l) => eval_static_int(inner)?.checked_neg().ok_or_else(|| Error::at(l, "integer overflow")),
        IntExpr::Bin(op, a, b, l) => {
            let lv = eval_static_int(a)?;
            let rv = eval_static_int(b)?;
            match op {
                IntOp::Add => lv.checked_add(rv).ok_or_else(|| Error::at(l, "integer overflow")),
                IntOp::Sub => lv.checked_sub(rv).ok_or_else(|| Error::at(l, "integer overflow")),
                IntOp::Mul => lv.checked_mul(rv).ok_or_else(|| Error::at(l, "integer overflow")),
                IntOp::Div => {
                    if rv == 0 {
                        return Err(Error::at(l, "division by zero"));
                    }
                    lv.checked_div(rv).ok_or_else(|| Error::at(l, "integer overflow"))
                }
                IntOp::Rem => {
                    if rv == 0 {
                        return Err(Error::at(l, "remainder by zero"));
                    }
                    lv.checked_rem(rv).ok_or_else(|| Error::at(l, "integer overflow"))
                }
            }
        }
    }
}

pub(crate) fn eval_static_len(expr: &IntExpr) -> Result<usize> {
    let v = eval_static_int(expr)?;
    if v < 1 {
        return Err(Error::at(expr.loc(), format!("array length must be at least 1, got {v}")));
    }
    if v as usize > MAX_ARRAY_LEN {
        return Err(Error::at(expr.loc(), format!("array length {v} exceeds maximum ({MAX_ARRAY_LEN})")));
    }
    Ok(v as usize)
}

fn resolve_iface<'a>(defs: &mut Defs<'a>, raw_map: &HashMap<DefId, &'a InterfaceDef>, id: &DefId, stack: &mut Vec<DefId>) -> Result<()> {
    if defs.ifaces.contains_key(id) {
        return Ok(());
    }
    let Some(&def) = raw_map.get(id) else {
        return Err(Error::bare(format!("internal: missing interface `{}`", id.1)));
    };
    if stack.contains(id) {
        return Err(Error::at(&def.loc, format!("circular interface definition involving `{}`", def.name)));
    }
    if def.signals.is_empty() {
        return Err(Error::at(&def.loc, format!("interface `{}` has no signals", def.name)));
    }
    stack.push(id.clone());
    let mut fields = Vec::new();
    let mut signals = Vec::new();
    let mut display_signals = Vec::new();
    let mut offset = 0usize;
    for s in &def.signals {
        if fields.iter().any(|f: &IfaceField| f.name == s.name.text) {
            return Err(Error::at(&s.name.loc, format!("signal `{}` declared twice", s.name)));
        }
        let elem_shape = match &s.ty {
            None => Shape::Net,
            Some(p) if p.segs.len() == 1 && !p.names[0].quoted && DIRS.contains(&p.segs[0].as_str()) => Shape::Net,
            Some(p) => {
                let sub_id = defs.resolve_kind(id.0, p, Kind::Interface, &s.loc).map_err(|mut e| {
                    if p.segs.len() == 1 && e.fix.is_none() && e.msg.ends_with("is not defined") {
                        e.msg = format!("unknown interface or direction `{}`; directions: {}", p.segs[0], DIRS.join(", "));
                    }
                    e
                })?;
                resolve_iface(defs, raw_map, &sub_id, stack)?;
                Shape::Iface(sub_id)
            }
        };
        let shape = match &s.len {
            None => elem_shape,
            Some(len_expr) => Shape::Array(eval_static_len(len_expr)?, Box::new(elem_shape)),
        };
        let leaves = defs.shape_leaves(&shape);
        let stride = leaves.len();
        if offset + stride > MAX_ARRAY_LEN * 4 {
            return Err(Error::at(&s.loc, format!("interface `{}` exceeds maximum flattened signal count", def.name)));
        }
        for (ns, ds) in leaves {
            let net_name = if ns.is_empty() { s.name.to_string() } else { format!("{}_{ns}", s.name) };
            let disp_name = format!("{}{ds}", s.name);
            signals.push(net_name);
            display_signals.push(disp_name);
        }
        fields.push(IfaceField { name: s.name.to_string(), shape, offset, stride });
        offset += stride;
    }
    stack.pop();
    defs.ifaces.insert(id.clone(), Iface { name: def.name.to_string(), fields, signals, display_signals });
    Ok(())
}

/// The one pin a name or number refers to: `ends = (A, K)`, `[A, K]`.
pub(crate) fn one_pin(part: &Part, n: &Name) -> Result<String> {
    match part.lookup(&n.text).as_slice() {
        [number] => Ok(number.clone()),
        [] => Err(Error::at(&n.loc, format!("`{}` has no pin `{n}`; pins: {}", part.name, part.pin_names()))),
        _ => Err(Error::at(&n.loc, format!("`{n}` is several pins of `{}`: an end is one pin", part.name))),
    }
}

impl<'a> Defs<'a> {
    fn resolve_part(&self, id: &DefId, stack: &mut Vec<DefId>) -> Result<Arc<Part>> {
        if let Some(p) = self.parts.borrow().get(id) {
            return Ok(Arc::clone(p));
        }
        let Some(&def) = self.raw_parts.get(id.0).and_then(|m| m.get(id.1.as_str())) else {
            return Err(Error::bare(format!("internal: missing part `{}`", id.1)));
        };
        if stack.contains(id) {
            return Err(Error::at(&def.loc, format!("circular composition involving `{}`", def.name)));
        }
        stack.push(id.clone());
        let mut part = match &def.base {
            PartBase::Kicad(lib_id) => {
                let valid_id = lib_id.split_once(':').is_some_and(|(l, s)| !l.is_empty() && !s.is_empty());
                if !valid_id {
                    return Err(Error::at(&def.loc, format!("invalid lib_id `{lib_id}`: expected \"Library:Symbol\"")));
                }
                Part {
                    name: def.name.to_string(),
                    lib_id: lib_id.clone(),
                    fields: Vec::new(),
                    pins: Vec::new(),
                    aliases: Vec::new(),
                    ifaces: Vec::new(),
                    lineage: Vec::new(),
                    ends: None,
                    polarized: false,
                    fitted: None,
                    in_bom: None,
                }
            }
            PartBase::Part(path) => {
                let base = self.resolve_kind(id.0, path, Kind::Part, &def.loc)?;
                let mut b = (*self.resolve_part(&base, stack)?).clone();
                b.name = def.name.to_string();
                b
            }
        };
        stack.pop();
        part.lineage.push(id.clone());
        if !def.pins.is_empty() && matches!(def.base, PartBase::Part(_)) {
            return Err(Error::at(&def.loc, "a composition cannot add pins: pins come from the KiCad symbol"));
        }
        if !def.pins.is_empty() {
            let mut seen_pins: HashSet<&str> = part.pins.iter().map(|p| p.number.as_str()).collect();
            for d in &def.pins {
                if !DIRS.contains(&d.dir.as_str()) {
                    return Err(Error::at(&def.loc, format!("unknown direction `{}`; valid: {}", d.dir, DIRS.join(", "))));
                }
                for n in &d.numbers {
                    if !seen_pins.insert(n.text.as_str()) {
                        return Err(Error::at(&n.loc, format!("pin number `{n}` declared twice")));
                    }
                }
            }
            part.pins.reserve(def.pins.iter().map(|d| d.numbers.len()).sum());
            for d in &def.pins {
                for n in &d.numbers {
                    part.pins.push(Pin { number: n.to_string(), name: d.name.as_ref().map(|n| n.to_string()), dir: d.dir.clone() });
                }
            }
        }
        for (k, v) in &def.fields {
            part.set_field(k, v);
        }
        for ad in &def.aliases {
            let nums = part.lookup(&ad.target);
            if nums.is_empty() {
                return Err(Error::at(&ad.target.loc, format!("`{}` has no pin `{}`; pins: {}", part.name, ad.target, part.pin_names())));
            }
            if let Some((d, dloc)) = &ad.dir {
                if !DIRS.contains(&d.as_str()) {
                    return Err(Error::at(dloc, format!("unknown direction `{d}`; valid: {}", DIRS.join(", "))));
                }
                for p in &mut part.pins {
                    if nums.contains(&p.number) {
                        p.dir = d.clone();
                    }
                }
            }
            for aname in &ad.names {
                if part.ifaces.iter().any(|i| i.name == aname.text) || !part.lookup(aname).is_empty() {
                    return Err(Error::at(&aname.loc, format!("`{}` already has a pin, alias or interface named `{aname}`", part.name)));
                }
                part.aliases.push((aname.to_string(), nums.clone()));
            }
        }
        for dd in &def.dirs {
            if !DIRS.contains(&dd.dir.as_str()) {
                return Err(Error::at(&dd.loc, format!("unknown direction `{}`; valid: {}", dd.dir, DIRS.join(", "))));
            }
            for pname in &dd.pins {
                let nums = part.lookup(pname);
                if nums.is_empty() {
                    return Err(Error::at(&pname.loc, format!("`{}` has no pin `{pname}`; pins: {}", part.name, part.pin_names())));
                }
                for p in &mut part.pins {
                    if nums.contains(&p.number) {
                        p.dir = dd.dir.clone();
                    }
                }
            }
        }
        if let Some(f) = def.fitted {
            part.fitted = Some(f);
        }
        if let Some(b) = def.in_bom {
            part.in_bom = Some(b);
        }
        for decl in &def.ifaces {
            let base_shape = match &decl.ty {
                Some(ty) => Shape::Iface(self.resolve_kind(id.0, ty, Kind::Interface, &decl.loc)?),
                None => Shape::Net,
            };
            let shape = match &decl.len {
                Some(len_expr) => Shape::Array(eval_static_len(len_expr)?, Box::new(base_shape)),
                None => base_shape,
            };
            let leaves = self.shape_leaves(&shape);
            let mut slots: Vec<Option<String>> = vec![None; leaves.len()];
            self.fill_iface_pins(&decl.name.text, &shape, &decl.map, &decl.loc, &leaves, 0, &mut slots)?;
            let mut pins = Vec::with_capacity(slots.len());
            for (k, slot) in slots.into_iter().enumerate() {
                let Some(p) = slot else {
                    let sig = leaves[k].1.trim_start_matches('.');
                    return Err(Error::at(&decl.loc, format!("signal `{sig}` of `{}` is not mapped", self.shape_name(&shape))));
                };
                pins.push(p);
            }
            for p in &pins {
                if part.lookup(p).is_empty() {
                    return Err(Error::at(&decl.loc, format!("`{}` has no pin `{p}`; pins: {}", part.name, part.pin_names())));
                }
            }
            if part.ifaces.iter().any(|i| i.name == decl.name) || !part.lookup(&decl.name).is_empty() {
                return Err(Error::at(&decl.name.loc, format!("`{}` already has a pin or interface named `{}`", part.name, decl.name)));
            }
            part.ifaces.push(PartIface { name: decl.name.to_string(), shape, pins });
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
        let arc = Arc::new(part);
        self.parts.borrow_mut().insert(id.clone(), Arc::clone(&arc));
        Ok(arc)
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_iface_val(
        &self,
        decl_name: &str,
        shape: &Shape,
        val: &IfaceVal,
        leaves: &[(String, String)],
        base_off: usize,
        slots: &mut [Option<String>],
    ) -> Result<()> {
        match val {
            IfaceVal::Pin(p) => {
                if slots.len() != 1 {
                    return Err(Error::at(
                        &p.loc,
                        format!("`{}` has {} signals: expected `(...)`, got single pin `{p}`", self.shape_name(shape), slots.len()),
                    ));
                }
                if slots[0].is_some() {
                    let sig = leaves[base_off].1.trim_start_matches('.');
                    return Err(Error::at(&p.loc, format!("signal `{sig}` mapped twice")));
                }
                slots[0] = Some(p.to_string());
                Ok(())
            }
            IfaceVal::Group(m, gloc) => self.fill_iface_pins(decl_name, shape, m, gloc, leaves, base_off, slots),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_iface_pins(
        &self,
        decl_name: &str,
        shape: &Shape,
        map: &IfaceMap,
        loc: &Loc,
        leaves: &[(String, String)],
        base_off: usize,
        slots: &mut [Option<String>],
    ) -> Result<()> {
        match map {
            IfaceMap::Pos(vals) => {
                // 1. Structured match on Array elements (`((A, B), (C, D))`)
                if let Shape::Array(n, elem) = shape
                    && vals.len() == *n
                    && (*n != slots.len() || vals.iter().any(|v| matches!(v, IfaceVal::Group(..))))
                {
                    let stride = self.shape_stride(elem);
                    for (k, v) in vals.iter().enumerate() {
                        let off = k * stride;
                        self.fill_iface_val(decl_name, elem, v, leaves, base_off + off, &mut slots[off..off + stride])?;
                    }
                    return Ok(());
                }
                // 2. Structured match on Interface fields
                if let Shape::Iface(iid) = shape {
                    let iface = &self.ifaces[iid];
                    if vals.len() == iface.fields.len()
                        && (iface.fields.len() != slots.len() || vals.iter().any(|v| matches!(v, IfaceVal::Group(..))))
                    {
                        for (f, v) in iface.fields.iter().zip(vals) {
                            self.fill_iface_val(
                                decl_name,
                                &f.shape,
                                v,
                                leaves,
                                base_off + f.offset,
                                &mut slots[f.offset..f.offset + f.stride],
                            )?;
                        }
                        return Ok(());
                    }
                }
                // 3. Flat pin list matching every leaf signal in order
                if vals.len() == slots.len() && vals.iter().all(|v| matches!(v, IfaceVal::Pin(_))) {
                    for (k, v) in vals.iter().enumerate() {
                        let IfaceVal::Pin(p) = v else { unreachable!() };
                        if slots[k].is_some() {
                            let sig = leaves[base_off + k].1.trim_start_matches('.');
                            return Err(Error::at(&p.loc, format!("signal `{sig}` mapped twice")));
                        }
                        slots[k] = Some(p.to_string());
                    }
                    return Ok(());
                }
                let sig_list: Vec<&str> = leaves[base_off..base_off + slots.len()].iter().map(|(_, d)| d.trim_start_matches('.')).collect();
                Err(Error::at(
                    loc,
                    format!(
                        "`{}` has {} signals ({}), got {} item(s)",
                        self.shape_name(shape),
                        slots.len(),
                        sig_list.join(", "),
                        vals.len()
                    ),
                ))
            }
            IfaceMap::Named(entries) => {
                let Shape::Iface(iid) = shape else {
                    return Err(Error::at(
                        loc,
                        format!("`{decl_name}` ({}) is not an interface: use positional `(...)`", self.shape_name(shape)),
                    ));
                };
                for (target, val) in entries {
                    let iface = &self.ifaces[iid];
                    let Some(first) = iface.fields.iter().find(|f| f.name == target.base.text) else {
                        return Err(Error::at(&target.base.loc, format!("`{}` has no signal `{}`", iface.name, target.base)));
                    };
                    let mut cur_shape = first.shape.clone();
                    let mut cur_off = first.offset;
                    let mut cur_len = first.stride;
                    for step in &target.steps {
                        match step {
                            SigStep::Field(fname) => {
                                let Shape::Iface(sub_id) = &cur_shape else {
                                    return Err(Error::at(
                                        &fname.loc,
                                        format!("`{}` has no field `.{fname}`", self.shape_name(&cur_shape)),
                                    ));
                                };
                                let sub_iface = &self.ifaces[sub_id];
                                let Some(f) = sub_iface.fields.iter().find(|f| f.name == fname.text) else {
                                    return Err(Error::at(&fname.loc, format!("`{}` has no signal `{fname}`", sub_iface.name)));
                                };
                                cur_off += f.offset;
                                cur_len = f.stride;
                                cur_shape = f.shape.clone();
                            }
                            SigStep::Index(idx_expr, iloc) => {
                                let Shape::Array(arr_len, elem) = &cur_shape else {
                                    return Err(Error::at(iloc, format!("`{}` is not an array", self.shape_name(&cur_shape))));
                                };
                                let i = eval_static_int(idx_expr)?;
                                if i < 0 || i as usize >= *arr_len {
                                    return Err(Error::at(iloc, format!("index {i} out of bounds for array of length {arr_len}")));
                                }
                                let stride = self.shape_stride(elem);
                                cur_off += (i as usize) * stride;
                                cur_len = stride;
                                cur_shape = (**elem).clone();
                            }
                        }
                    }
                    // Check for duplicate mapping before writing
                    if let Some(dup_idx) = (cur_off..cur_off + cur_len).find(|&k| slots[k].is_some()) {
                        let sig = leaves[base_off + dup_idx].1.trim_start_matches('.');
                        return Err(Error::at(&target.loc, format!("signal `{sig}` mapped twice")));
                    }
                    self.fill_iface_val(decl_name, &cur_shape, val, leaves, base_off + cur_off, &mut slots[cur_off..cur_off + cur_len])?;
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_file;

    #[test]
    fn rejects_invalid_lib_id_and_duplicate_named_iface_mapping() {
        let bad_id = parse_file("part X = kicad \":Sym\" { pins 1, 2 : Passive; }", "t.weft").unwrap();
        let files = vec![SourceFile {
            path: "t.weft".into(),
            canon: PathBuf::from("t.weft"),
            label: "t".into(),
            items: Arc::new(bad_id),
            imports: Vec::new(),
        }];
        assert!(collect(&files).err().unwrap().msg.contains("invalid lib_id"));

        let dup_map = parse_file(
            r#"
interface Pair { p; n; }
part X = kicad "Lib:Sym" {
  pins 1, 2 : Passive;
  iface tx : Pair = (p = 1, p = 2, n = 2);
}
"#,
            "t.weft",
        )
        .unwrap();
        let files = vec![SourceFile {
            path: "t.weft".into(),
            canon: PathBuf::from("t.weft"),
            label: "t".into(),
            items: Arc::new(dup_map),
            imports: Vec::new(),
        }];
        assert!(collect(&files).err().unwrap().msg.contains("mapped twice"));
    }

    #[test]
    fn rejects_missing_explicit_use_item_even_when_unused() {
        let lib = parse_file("part R = kicad \"Device:R\" { pins 1, 2 : Passive; }", "lib.weft").unwrap();
        let main = parse_file("module Root() {}", "main.weft").unwrap();
        let files = vec![
            SourceFile {
                path: "main.weft".into(),
                canon: PathBuf::from("main.weft"),
                label: "main".into(),
                items: Arc::new(main),
                imports: vec![Import::Item {
                    alias: "Missing".into(),
                    file: 1,
                    name: "Missing".into(),
                    loc: Loc::point("main.weft", 1, 10),
                }],
            },
            SourceFile {
                path: "lib.weft".into(),
                canon: PathBuf::from("lib.weft"),
                label: "lib".into(),
                items: Arc::new(lib),
                imports: Vec::new(),
            },
        ];
        let defs = collect(&files).expect("collect stays tolerant for IDE");
        let err = defs.validate_imports().err().unwrap();
        assert!(err.msg.contains("has no `Missing`"), "got: {}", err.msg);
    }
}
