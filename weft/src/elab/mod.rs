//! Elaboration: name resolution across files (`resolve`), disjoint-set nets
//! (`nets`), module flattening (`Elab`), component identities (`identity`),
//! electrical checks (`erc`), and IR serialization (`ir`).

mod erc;
mod identity;
pub mod ir;
mod nets;
pub mod resolve;

pub use ir::{Design, OutComp, split_ref};
pub use resolve::{DIRS, DefId, Defs, INSTANCE_FIELDS, Iface, Import, Kind, Part, PartIface, Pin, SourceFile, collect, kind_name};

use crate::diag::{Error, Loc, Result};
use crate::elab::nets::Nets;
use crate::elab::resolve::one_pin;
use crate::parse::*;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub(crate) struct Comp {
    /// The scope it was created in (index into Elab::scopes).
    pub(crate) scope: usize,
    /// Its name in that scope, if it has one.
    pub(crate) name: Option<String>,
    /// Depth of that scope and its name with the net prefix (`usb.j`): pin
    /// references name nets after it, also through a component port.
    home: (usize, String),
    pub(crate) part: Part,
    pub(crate) ref_: Option<String>,
    pub(crate) pin_net: BTreeMap<String, usize>,
    pub(crate) nc: BTreeSet<String>,
    /// The call that created it, and its closing `)`.
    pub(crate) loc: Loc,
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
pub(crate) struct ScopeInfo {
    pub(crate) parent: Option<usize>,
    pub(crate) inst: Inst,
    /// (rank, order, net, label): ports rank 0, local nets 1.
    pub(crate) labels: Vec<(usize, usize, usize, String)>,
    /// Components visible by name: named instances and component ports.
    pub(crate) comps: Vec<(String, usize)>,
}

pub(crate) enum Inst {
    Top,
    Named(String),
    /// An unnamed module instance: module name and, per port, a net (the
    /// first signal of a bundle) or a component, as seen by the parent.
    Anon(String, Vec<Arg0>),
}

#[derive(Clone, Copy)]
pub(crate) enum Arg0 {
    Net(usize),
    Comp(usize),
}

struct Scope {
    id: usize,
    file: usize,
    prefix: String, // net name prefix: "" at the top, "usb." inside
    depth: usize,
    binds: HashMap<String, Bind>,
    anon: HashMap<String, usize>,
}

pub struct Elab<'a> {
    defs: &'a Defs<'a>,
    pub(crate) nets: Nets,
    pub(crate) comps: Vec<Comp>,
    order: usize,
    depth_guard: usize,
    pub(crate) top_ports: Vec<usize>,
    pub(crate) scopes: Vec<ScopeInfo>,
    /// Designators start at ref_base + 1 (R301, C301, ... with 300).
    pub ref_base: usize,
    /// weft.lock entries (designator, identity), in file order.
    pub lock: Vec<(String, String)>,
}

impl<'a> Elab<'a> {
    pub fn new(defs: &'a Defs<'a>) -> Self {
        Elab {
            defs,
            nets: Nets::new(),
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
                Some(ty) => match self.port_type(id.0, ty, &p.loc)? {
                    (iid, Kind::Interface) => {
                        let nets = self.new_bundle(&iid, 0, p);
                        self.top_ports.extend(&nets);
                        ports.push(Bind::Bundle(iid, nets));
                    }
                    _ => return Err(Error::at(&p.loc, format!("the top module cannot have component ports (`{p}`)"))),
                },
            }
        }
        let sid = self.new_scope(None, Inst::Top);
        let mut scope = Scope { id: sid, file: id.0, prefix: String::new(), depth: 0, binds: HashMap::new(), anon: HashMap::new() };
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
                    let width = self.width(&tree)?;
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
        let mut part = (*self.defs.part_checked(id)?).clone();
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
                    Value::Tuple(nodes, _) => self.tuple(nodes, scope)?,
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

    fn tuple(&mut self, nodes: &[Node], scope: &mut Scope) -> Result<Conn> {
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
                Elem::Tuple(ns, l) => R::Conn(self.tuple(ns, scope)?, l.clone()),
                Elem::Call(name, call) => {
                    let (_, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                    if kind != Kind::Part {
                        return Err(Error::at(
                            &call.loc,
                            format!("`{}` is a {}, not a two-terminal part", show(&call.callee), kind_name(kind)),
                        ));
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
    fn width(&self, tree: &[R]) -> Result<usize> {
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
        fn direct(t: &[R], prev: Option<&Conn>) -> Result<()> {
            let mut cur = prev;
            for r in t {
                match r {
                    R::Conn(c, l) => {
                        if let Some(p) = cur {
                            let one_is_bundle = matches!(p, Conn::Bundle(..)) != matches!(c, Conn::Bundle(..));
                            if one_is_bundle {
                                return Err(Error::at(l, "cannot join a single net directly to a bundle: use a part or select a signal"));
                            }
                        }
                        cur = Some(c);
                    }
                    R::Call(..) => cur = None,
                    R::Branch(b, _) => direct(b, cur)?,
                }
            }
            Ok(())
        }
        direct(tree, None)?;
        let mut bs = Vec::new();
        walk(tree, &mut bs);
        let Some((mut kind, w, _)) = bs.first().cloned() else { return Ok(1) };
        for (k, n, l) in &bs[1..] {
            if let (Some(a), Some(b)) = (&kind, k)
                && a != b
            {
                return Err(Error::at(
                    l,
                    format!("bundles of different interfaces: `{}` and `{}`", self.defs.ifaces[a].name, self.defs.ifaces[b].name),
                ));
            }
            if *n != w {
                return Err(Error::at(l, format!("bundles of different widths: {w} and {n}")));
            }
            if kind.is_none() {
                kind = k.clone();
            }
        }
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
        let mut errs = Vec::new();
        let mut single_roots = BTreeSet::new();
        for &r in &roots {
            if let Some((name, loc)) = &self.nets.implicit_loc[r] {
                let count = members.get(&r).map_or(0, |m| m.len());
                if !self.nets.explicit[r] && count < 2 {
                    single_roots.insert(r);
                    errs.push(Error::at(
                        loc,
                        format!("net `{name}` has a single connection: typo? If intended, declare it with `net {name};`"),
                    ));
                }
            }
        }
        let external: BTreeSet<usize> = self.top_ports.clone().into_iter().map(|n| self.nets.find(n)).collect();
        if let Err(mut e) = self.check_unconnected(&members, &external, &single_roots) {
            let also = std::mem::take(&mut e.also);
            errs.push(e);
            errs.extend(also);
        }
        let mut explicit_refs: BTreeSet<&str> = BTreeSet::new();
        for c in &self.comps {
            if let Some(r) = &c.ref_
                && !explicit_refs.insert(r.as_str())
            {
                errs.push(Error::at(&c.loc, format!("duplicate designator `{r}`")));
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
        if let Err(mut e) = self.check_directions(&members, &names, &refs, &single_roots) {
            let also = std::mem::take(&mut e.also);
            errs.push(e);
            errs.extend(also);
        }
        if !errs.is_empty() {
            return Err(Error::many(errs));
        }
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
            let prefix = c.part.field("prefix").filter(|p| !p.is_empty()).unwrap_or_else(|| split_ref(&refs[i]).0).to_string();
            comps.push(OutComp {
                ref_: refs[i].clone(),
                prefix,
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
        let files = vec![SourceFile {
            path: "t.weft".into(),
            canon: std::path::PathBuf::from("t.weft"),
            label: "t".into(),
            items,
            imports: Vec::new(),
        }];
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

    #[test]
    fn finish_accumulates_multiple_errors_at_once() {
        let err = run(r#"
module Root(VIN, GND) {
  a = Reg(ref = "U1");
  b = Reg(ref = "U1");
  a.VIN ~ VIN;
  b.VIN ~ VIN;
  a.VOUT ~ b.VOUT;
}
"#)
        .err()
        .unwrap();
        let all: Vec<String> = std::iter::once(&err).chain(&err.also).map(|e| e.msg.clone()).collect();
        assert!(all.iter().any(|m| m.contains("unconnected")), "expected unconnected error: {all:?}");
        assert!(all.iter().any(|m| m.contains("duplicate designator")), "expected duplicate ref error: {all:?}");
        assert!(all.iter().any(|m| m.contains("several outputs")), "expected fighting outputs error: {all:?}");
    }
}
