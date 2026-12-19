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
pub const INSTANCE_FIELDS: &[&str] =
    &["value", "footprint", "datasheet", "ref", "fitted", "bom", "tol", "voltage", "current", "power", "near"];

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
    Netclass,
}

pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Part => "part",
        Kind::Interface => "interface",
        Kind::Module => "module",
        Kind::Netclass => "netclass",
    }
}

#[derive(Clone, Debug)]
pub struct Pin {
    pub number: String,
    pub name: Option<String>,
    pub dir: String,
    pub voltage: Option<VRange>,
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
    pub file: usize,
    pub spec: NetSpec,
}

#[derive(Clone, Debug)]
pub struct Iface {
    pub name: String,
    pub fields: Vec<IfaceField>,
    /// Flattened signal suffixes suitable for KiCad net/port names (`p`, `a_0`, `dqs_0_p`).
    pub signals: Vec<String>,
    /// Flattened human-readable signal paths (`p`, `a[0]`, `dqs[0].p`).
    pub display_signals: Vec<String>,
    /// Optional explicit KiCad export net label per flattened leaf signal (`v3v3 "+3.3V";`).
    pub exports: Vec<Option<String>>,
    /// Optional operating voltage per flattened leaf signal (`v3v3 "+3.3V" @ 3.3V;`).
    pub voltages: Vec<Option<VRange>>,
}

#[derive(Clone, Debug)]
pub struct PartIface {
    pub name: String,
    pub shape: Shape,
    /// One pin name or number per leaf wire of `shape`, in flat leaf order.
    pub pins: Vec<String>,
    pub file: usize,
    pub spec: NetSpec,
}

#[derive(Clone, Debug)]
pub struct Part {
    pub name: String,
    pub lib_id: String,
    pub fields: Vec<(String, String)>,
    pub pins: Vec<Pin>,
    /// `(alias_name, target_pin_numbers)`
    pub aliases: Vec<(String, Vec<String>)>,
    /// `(member_pin_number, supply_pin_label, supply_pin_numbers)`
    pub domains: Vec<(String, String, Vec<String>)>,
    /// `(group_name, pin_numbers)` declared via `swappable(...)` on `part`.
    pub swappable_pins: Vec<(String, Vec<String>)>,
    /// Coupled 2-pin resistor/element pack channels `Vec<(pin_a, pin_b)>` declared via `swappable(a, b);`.
    pub swappable_packs: Vec<Vec<(String, String)>>,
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
    pub(crate) netclasses: HashMap<DefId, crate::elab::layout::Netclass>,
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

    pub fn netclass(&self, id: &DefId) -> Option<&crate::elab::layout::Netclass> {
        self.netclasses.get(id)
    }

    pub fn is_diff_pair_iface(&self, iid: &DefId) -> bool {
        self.ifaces.get(iid).is_some_and(|i| {
            i.fields.len() == 2
                && i.fields[0].name == "p"
                && i.fields[0].shape == Shape::Net
                && i.fields[1].name == "n"
                && i.fields[1].shape == Shape::Net
        })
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

    /// Optional explicit KiCad export net labels for each leaf wire of `shape`.
    pub fn shape_exports(&self, shape: &Shape) -> Vec<Option<String>> {
        match shape {
            Shape::Net => vec![None],
            Shape::Tuple(n) => vec![None; *n],
            Shape::Iface(id) => self.ifaces.get(id).map_or_else(Vec::new, |i| i.exports.clone()),
            Shape::Array(n, elem) => {
                let sub = self.shape_exports(elem);
                let mut out = Vec::with_capacity(n * sub.len());
                for i in 0..*n {
                    for e in &sub {
                        out.push(e.as_ref().map(|s| format!("{i}_{s}")));
                    }
                }
                out
            }
        }
    }

    /// Optional operating voltages for each leaf wire of `shape`.
    pub fn shape_voltages(&self, shape: &Shape) -> Vec<Option<VRange>> {
        match shape {
            Shape::Net => vec![None],
            Shape::Tuple(n) => vec![None; *n],
            Shape::Iface(id) => self.ifaces.get(id).map_or_else(Vec::new, |i| i.voltages.clone()),
            Shape::Array(n, elem) => {
                let sub = self.shape_voltages(elem);
                let mut out = Vec::with_capacity(n * sub.len());
                for _ in 0..*n {
                    out.extend(sub.iter().cloned());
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
    let mut netclasses = HashMap::new();
    for (fi, f) in files.iter().enumerate() {
        let is_gen = crate::home::generated(&f.canon);
        let mut loc_map: HashMap<&str, Kind> = HashMap::with_capacity(f.items.len());
        let mut part_map: HashMap<&str, &PartDef> = HashMap::new();
        for it in f.items.iter() {
            let (name, kind, loc) = match it {
                Item::Part(p) => (p.name.text.as_str(), Kind::Part, &p.name.loc),
                Item::Interface(i) => (i.name.text.as_str(), Kind::Interface, &i.name.loc),
                Item::Module(m) => (m.name.text.as_str(), Kind::Module, &m.name.loc),
                Item::Netclass(nc) => (nc.name.text.as_str(), Kind::Netclass, &nc.name.loc),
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
                Item::Netclass(nc) => {
                    netclasses.insert((fi, name.to_string()), parse_netclass_def(nc)?);
                }
                Item::Module(m) => {
                    for (i, p) in m.ports.iter().enumerate() {
                        if m.ports[..i].iter().any(|q| q.name == p.name) {
                            return Err(Error::at(&p.name.loc, format!("module `{}`: port `{}` declared twice", m.name, p.name)));
                        }
                    }
                    if let Some(e) = &m.ends {
                        for end_name in [&e.left, &e.right] {
                            let Some(pd) = m.ports.iter().find(|p| p.name == *end_name) else {
                                return Err(Error::at(&end_name.loc, format!("module `{}` has no port `{end_name}`", m.name)));
                            };
                            if pd.is_const() {
                                return Err(Error::at(
                                    &end_name.loc,
                                    format!("`const` parameter `{end_name}` cannot be an end of `{}`", m.name),
                                ));
                            }
                        }
                        if e.left == e.right {
                            return Err(Error::at(&e.right.loc, format!("`ends` of `{}` names port `{}` twice", m.name, e.right)));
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
    let mut defs = Defs { files, locals, raw_parts, parts: RefCell::new(HashMap::new()), ifaces: HashMap::new(), modules, netclasses };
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

fn parse_netclass_def(def: &NetclassDef) -> Result<crate::elab::layout::Netclass> {
    use crate::ast::{parse_mm, parse_ohms, parse_ps};
    use crate::elab::layout::{NETCLASS_FIELDS, Netclass};
    let mut nc = Netclass { name: def.name.to_string(), ..Default::default() };
    let mut seen = HashSet::new();
    for (k, v, vloc) in &def.fields {
        if !NETCLASS_FIELDS.contains(&k.text.as_str()) {
            return Err(Error::at(&k.loc, format!("netclass `{}` has no field `{k}` (valid: {})", def.name, NETCLASS_FIELDS.join(", "))));
        }
        if !seen.insert(k.text.as_str()) {
            return Err(Error::at(&k.loc, format!("netclass `{}`: field `{k}` specified twice", def.name)));
        }
        let req_mm =
            |label: &str| parse_mm(v).ok_or_else(|| Error::at(vloc, format!("`{label}` expects length in `mm`/`um`/`mil`, got `{v}`")));
        match k.text.as_str() {
            "impedance" => {
                nc.impedance_ohm = Some(
                    parse_ohms(v, true)
                        .ok_or_else(|| Error::at(vloc, format!("`impedance` expects Ohms (e.g. `50ohm`, `50Ω`), got `{v}`")))?,
                );
            }
            "diff_impedance" => {
                nc.diff_impedance_ohm = Some(
                    parse_ohms(v, true)
                        .ok_or_else(|| Error::at(vloc, format!("`diff_impedance` expects Ohms (e.g. `90ohm`, `100Ω`), got `{v}`")))?,
                );
            }
            "skew" => {
                if let Some(mm) = parse_mm(v) {
                    nc.skew_mm = Some(mm);
                } else if let Some(ps) = parse_ps(v) {
                    nc.skew_ps = Some(ps);
                } else {
                    return Err(Error::at(vloc, format!("`skew` expects length (`0.15mm`) or delay (`5ps`), got `{v}`")));
                }
            }
            "width" => nc.width_mm = Some(req_mm("width")?),
            "min_width" => nc.min_width_mm = Some(req_mm("min_width")?),
            "diff_gap" => nc.diff_gap_mm = Some(req_mm("diff_gap")?),
            "clearance" => nc.clearance_mm = Some(req_mm("clearance")?),
            "via_diameter" => nc.via_diameter_mm = Some(req_mm("via_diameter")?),
            "via_drill" => nc.via_drill_mm = Some(req_mm("via_drill")?),
            "max_vias" => {
                nc.max_vias = Some(
                    v.trim()
                        .parse::<usize>()
                        .map_err(|_| Error::at(vloc, format!("`max_vias` expects a non-negative integer, got `{v}`")))?,
                );
            }
            "route" => {
                if !matches!(v.as_str(), "trace" | "plane") {
                    return Err(Error::at(vloc, format!("`route` expects `trace` or `plane`, got `{v}`")));
                }
                nc.route = Some(v.clone());
            }
            "return_vias" => {
                if !matches!(v.as_str(), "true" | "false") {
                    return Err(Error::at(vloc, format!("`return_vias` expects `true` or `false`, got `{v}`")));
                }
                nc.return_vias = Some(v == "true");
            }
            "layers" => {
                if v.trim().is_empty() {
                    return Err(Error::at(vloc, "`layers` cannot be empty"));
                }
                nc.layers = Some(v.clone());
            }
            _ => unreachable!(),
        }
    }
    Ok(nc)
}

fn resolve_part_swappable(part: &mut Part, sw: &PartSwapDecl) -> Result<()> {
    if sw.items.len() == 2
        && let (Some(ia), Some(ib)) =
            (part.ifaces.iter().find(|i| i.name == sw.items[0].text), part.ifaces.iter().find(|i| i.name == sw.items[1].text))
    {
        if ia.pins.len() != ib.pins.len() || ia.pins.len() < 2 {
            return Err(Error::at(
                &sw.loc,
                format!(
                    "coupled `swappable({}, {})` requires two interface arrays of equal length >= 2 (got {} and {})",
                    ia.name,
                    ib.name,
                    ia.pins.len(),
                    ib.pins.len()
                ),
            ));
        }
        let mut channels = Vec::with_capacity(ia.pins.len());
        for (pa, pb) in ia.pins.iter().zip(&ib.pins) {
            let na = match part.lookup(pa).as_slice() {
                [n] => n.clone(),
                _ => return Err(Error::at(&sw.loc, format!("pack channel pin `{pa}` must resolve to a single physical pad"))),
            };
            let nb = match part.lookup(pb).as_slice() {
                [n] => n.clone(),
                _ => return Err(Error::at(&sw.loc, format!("pack channel pin `{pb}` must resolve to a single physical pad"))),
            };
            if na == nb {
                return Err(Error::at(&sw.loc, format!("pack channel connects pin `{na}` to itself")));
            }
            channels.push((na, nb));
        }
        part.swappable_packs.push(channels);
        return Ok(());
    }

    if sw.items.len() == 1
        && let Some(pi) = part.ifaces.iter().find(|i| i.name == sw.items[0].text)
    {
        let mut pads = Vec::new();
        for p in &pi.pins {
            for num in part.lookup(p) {
                if !pads.contains(&num) {
                    pads.push(num);
                }
            }
        }
        if pads.len() < 2 {
            return Err(Error::at(&sw.loc, format!("`swappable({})` must contain at least 2 pins", sw.items[0])));
        }
        part.swappable_pins.push((sw.items[0].to_string(), pads));
        return Ok(());
    }

    if sw.items.len() < 2 {
        return Err(Error::at(&sw.loc, "`swappable` inside `part` requires an interface array or at least 2 pins"));
    }
    let mut pads = Vec::new();
    for item in &sw.items {
        let nums = part.lookup(item);
        if nums.is_empty() {
            return Err(Error::at(&item.loc, format!("`{}` has no pin or interface `{item}`; pins: {}", part.name, part.pin_names())));
        }
        for n in nums {
            if let Some(p) = part.pins.iter().find(|p| p.number == n)
                && matches!(p.dir.as_str(), "PowerIn" | "PowerOut" | "Nc")
            {
                return Err(Error::at(&item.loc, format!("pin `{item}` (`{}`) cannot be `swappable`", p.dir)));
            }
            if !pads.contains(&n) {
                pads.push(n);
            }
        }
    }
    if pads.len() < 2 {
        return Err(Error::at(&sw.loc, "`swappable` group must contain at least 2 distinct physical pins"));
    }
    let gname = format!("swap_{}", part.swappable_pins.len() + 1);
    part.swappable_pins.push((gname, pads));
    Ok(())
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
    let mut exports = Vec::new();
    let mut voltages = Vec::new();
    let mut seen_exports = HashSet::new();
    let mut offset = 0usize;
    for s in &def.signals {
        if fields.iter().any(|f: &IfaceField| f.name == s.name.text) {
            return Err(Error::at(&s.name.loc, format!("signal `{}` declared twice", s.name)));
        }
        if let Some((exp, eloc)) = &s.export
            && !seen_exports.insert(exp.clone())
        {
            return Err(Error::at(eloc, format!("signal export name `{exp:?}` declared twice in interface `{}`", def.name)));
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
        let sub_exps = defs.shape_exports(&shape);
        let sub_vs = defs.shape_voltages(&shape);
        let stride = leaves.len();
        if offset + stride > MAX_ARRAY_LEN * 4 {
            return Err(Error::at(&s.loc, format!("interface `{}` exceeds maximum flattened signal count", def.name)));
        }
        for (((ns, ds), sub_exp), sub_v) in leaves.into_iter().zip(sub_exps).zip(sub_vs) {
            let net_name = if ns.is_empty() { s.name.to_string() } else { format!("{}_{ns}", s.name) };
            let disp_name = format!("{}{ds}", s.name);
            let leaf_exp = match (&s.export, sub_exp) {
                (Some((exp, _)), Some(se)) => Some(format!("{exp}_{se}")),
                (Some((exp, _)), None) => Some(if ns.is_empty() { exp.clone() } else { format!("{exp}_{ns}") }),
                (None, Some(se)) => Some(format!("{}_{se}", s.name)),
                (None, None) => None,
            };
            signals.push(net_name);
            display_signals.push(disp_name);
            exports.push(leaf_exp);
            voltages.push(s.spec.voltage.clone().or(sub_v));
        }
        if let Some((cpath, cloc)) = &s.spec.class {
            defs.resolve_kind(id.0, cpath, Kind::Netclass, cloc)?;
        }
        fields.push(IfaceField { name: s.name.to_string(), shape, offset, stride, file: id.0, spec: s.spec.clone() });
        offset += stride;
    }
    stack.pop();
    defs.ifaces.insert(id.clone(), Iface { name: def.name.to_string(), fields, signals, display_signals, exports, voltages });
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
                    domains: Vec::new(),
                    swappable_pins: Vec::new(),
                    swappable_packs: Vec::new(),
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
                    part.pins.push(Pin {
                        number: n.to_string(),
                        name: d.name.as_ref().map(|n| n.to_string()),
                        dir: d.dir.clone(),
                        voltage: d.voltage.clone(),
                    });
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
            if let Some(vr) = &ad.voltage {
                for p in &mut part.pins {
                    if nums.contains(&p.number) {
                        p.voltage = Some(vr.clone());
                    }
                }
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
            if let Some(dir) = &dd.dir
                && !DIRS.contains(&dir.as_str())
            {
                return Err(Error::at(&dd.loc, format!("unknown direction `{dir}`; valid: {}", DIRS.join(", "))));
            }
            for pname in &dd.pins {
                let nums = part.lookup(pname);
                if nums.is_empty() {
                    return Err(Error::at(&pname.loc, format!("`{}` has no pin `{pname}`; pins: {}", part.name, part.pin_names())));
                }
                for p in &mut part.pins {
                    if nums.contains(&p.number) {
                        if let Some(dir) = &dd.dir {
                            p.dir = dir.clone();
                        }
                        if let Some(vr) = &dd.voltage {
                            p.voltage = Some(vr.clone());
                        }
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
            if let Some((cpath, cloc)) = &decl.spec.class {
                self.resolve_kind(id.0, cpath, Kind::Netclass, cloc)?;
            }
            if let Some(vr) = &decl.spec.voltage {
                let mut mapped_nums = Vec::new();
                for p in &pins {
                    mapped_nums.extend(part.lookup(p));
                }
                for pin in &mut part.pins {
                    if mapped_nums.contains(&pin.number) {
                        pin.voltage = Some(vr.clone());
                    }
                }
            }
            part.ifaces.push(PartIface { name: decl.name.to_string(), shape, pins, file: id.0, spec: decl.spec.clone() });
        }
        for dom in &def.domains {
            let sup_nums = part.lookup(&dom.supply);
            if sup_nums.is_empty() {
                return Err(Error::at(&dom.supply.loc, format!("`{}` has no pin `{}`; pins: {}", part.name, dom.supply, part.pin_names())));
            }
            let sup_label = dom.supply.to_string();
            for m in &dom.members {
                let mut member_nums: Vec<String> = Vec::new();
                if let Some(pi) = part.ifaces.iter().find(|i| i.name == m.text) {
                    for leaf in &pi.pins {
                        for num in part.lookup(leaf) {
                            if !member_nums.contains(&num) {
                                member_nums.push(num);
                            }
                        }
                    }
                } else {
                    member_nums = part.lookup(m);
                }
                if member_nums.is_empty() {
                    return Err(Error::at(&m.loc, format!("`{}` has no pin or interface `{m}`; pins: {}", part.name, part.pin_names())));
                }
                for num in member_nums {
                    if sup_nums.contains(&num) {
                        return Err(Error::at(&m.loc, format!("supply pin `{}` cannot belong to its own `domain`", dom.supply)));
                    }
                    match part.domains.iter_mut().find(|(pnum, _, _)| *pnum == num) {
                        Some(entry) => {
                            entry.1 = sup_label.clone();
                            entry.2 = sup_nums.clone();
                        }
                        None => part.domains.push((num, sup_label.clone(), sup_nums.clone())),
                    }
                }
            }
        }
        for sw in &def.swappables {
            resolve_part_swappable(&mut part, sw)?;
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
