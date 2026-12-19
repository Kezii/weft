//! Elaboration: name resolution across files (`resolve`), disjoint-set nets
//! (`nets`), module flattening (`Elab`), component identities (`identity`),
//! electrical checks (`erc`), and IR serialization (`ir`).

pub mod erc;
mod identity;
pub mod ir;
pub mod layout;
mod nets;
pub mod resolve;

pub use ir::{Design, OutComp, split_ref};
pub use layout::{LAYOUT_BUILTINS, NETCLASS_FIELDS, Netclass};
pub use resolve::{
    DIRS, DefId, Defs, INSTANCE_FIELDS, Iface, IfaceField, Import, Kind, MAX_ARRAY_LEN, Part, PartIface, Pin, Shape, SourceFile, collect,
    kind_name,
};

use crate::diag::{Error, Loc, Result};
use crate::elab::nets::Nets;
use crate::elab::resolve::one_pin;
use crate::parse::*;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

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
    pub(crate) near_exempt: bool,
    pub(crate) pending_near: Option<(f64, Loc)>,
    /// The call that created it, and its closing `)`.
    pub(crate) loc: Loc,
    end: Loc,
}

#[derive(Clone)]
pub(crate) enum Bind {
    Net(usize),
    /// A structured bundle or array of nets, flattened in leaf order.
    Bundle(Shape, Vec<usize>),
    Comp(usize),
    CompArray(Vec<usize>),
    Mod(usize, String, HashMap<String, Bind>),
    ModArray(Vec<usize>, String, Vec<HashMap<String, Bind>>),
    /// A compile-time constant value (`const` parameter).
    Val(String),
}

/// What a node resolves to.
#[derive(Clone)]
pub(crate) enum Conn {
    Net(usize),
    Bundle(Shape, Vec<usize>),
}

/// Optional pin anchor for a chain wire lane: `(comp_idx, pad_numbers, from_pins_dot)`.
pub(crate) type PinAnchor = Option<(usize, Vec<String>, bool)>;

#[derive(Clone)]
struct ChainHead {
    net: usize,
    pin_anchor: PinAnchor,
    pending_part: Option<(usize, String)>,
}

/// A chain with its nodes already resolved.
enum R<'c> {
    Conn(Conn, Vec<PinAnchor>, Loc),
    Call(Option<String>, &'c Call),
    Branch(Vec<R<'c>>, Loc),
    Repeat(usize, Box<R<'c>>, Loc),
}

impl<'c> R<'c> {
    fn call_head(&self) -> Option<&'c Call> {
        match self {
            R::Call(_, c) => Some(c),
            R::Repeat(_, inner, _) => inner.call_head(),
            _ => None,
        }
    }

    fn is_branch(&self) -> bool {
        match self {
            R::Branch(..) => true,
            R::Repeat(_, inner, _) => inner.is_branch(),
            _ => false,
        }
    }
}

/// What a module instance can see, kept after elaboration to name the
/// components' nets in their lock identity.
pub(crate) struct ScopeInfo {
    pub(crate) parent: Option<usize>,
    pub(crate) file: usize,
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

#[derive(Clone)]
pub(crate) enum Arg0 {
    Net(usize),
    Comp(usize),
    Val(String),
}

pub(crate) struct Scope {
    pub(crate) id: usize,
    pub(crate) file: usize,
    pub(crate) prefix: String, // net name prefix: "" at the top, "usb." inside
    pub(crate) depth: usize,
    pub(crate) binds: HashMap<String, Bind>,
    pub(crate) port_anchors: HashMap<String, Vec<PinAnchor>>,
    anon: HashMap<String, usize>,
    seen_exports: HashSet<String>,
}

impl Scope {
    fn new(id: usize, file: usize, prefix: String, depth: usize) -> Self {
        Scope {
            id,
            file,
            prefix,
            depth,
            binds: HashMap::new(),
            port_anchors: HashMap::new(),
            anon: HashMap::new(),
            seen_exports: HashSet::new(),
        }
    }
}

pub(crate) struct PortVCheck {
    pub(crate) nets: Vec<usize>,
    pub(crate) allow: VRange,
    pub(crate) port: String,
    pub(crate) module: String,
    pub(crate) loc: Loc,
}

pub struct Elab<'a> {
    pub(crate) defs: &'a Defs<'a>,
    pub(crate) nets: Nets,
    pub(crate) comps: Vec<Comp>,
    order: usize,
    depth_guard: usize,
    pub(crate) top_ports: Vec<usize>,
    pub(crate) scopes: Vec<ScopeInfo>,
    pub(crate) port_v_checks: Vec<PortVCheck>,
    pub(crate) layout: layout::RawLayout,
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
            port_v_checks: Vec::new(),
            layout: layout::RawLayout::default(),
            ref_base: 0,
            lock: Vec::new(),
        }
    }

    fn new_scope(&mut self, parent: Option<usize>, file: usize, inst: Inst) -> usize {
        self.scopes.push(ScopeInfo { parent, file, inst, labels: Vec::new(), comps: Vec::new() });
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
        if !matches!(k, Kind::Part | Kind::Interface) {
            return Err(Error::at(loc, format!("`{}` is a {}: a port type must be a part or an interface", show(ty), kind_name(k))));
        }
        Ok((id, k))
    }

    /// New nets for every leaf wire of `shape`, applying any signal export names.
    fn new_bundle(&mut self, shape: &Shape, depth: usize, prefix: &str, stem: &str, explicit_stem: bool) -> Vec<usize> {
        let leaves = self.defs.shape_leaves(shape);
        let exps = self.defs.shape_exports(shape);
        let direct_iface = matches!(shape, Shape::Iface(_)) && !explicit_stem;
        leaves
            .into_iter()
            .zip(exps)
            .map(|((ns, _), exp)| {
                let n = self.nets.new_net();
                let o = self.tick();
                let name = match exp {
                    Some(e) if direct_iface => format!("{prefix}{e}"),
                    Some(e) => format!("{prefix}{stem}_{e}"),
                    None if ns.is_empty() => format!("{prefix}{stem}"),
                    None => format!("{prefix}{stem}_{ns}"),
                };
                self.nets.name(n, depth, o, name);
                self.nets.mark_explicit(n);
                n
            })
            .collect()
    }

    fn eval_len(&self, expr: &IntExpr, scope: Option<&Scope>) -> Result<usize> {
        let v = match scope {
            Some(s) => self.eval_int(expr, s)?,
            None => crate::elab::resolve::eval_static_int(expr)?,
        };
        if v < 1 {
            return Err(Error::at(expr.loc(), format!("array length must be at least 1, got {v}")));
        }
        if v as usize > MAX_ARRAY_LEN {
            return Err(Error::at(expr.loc(), format!("array length {v} exceeds maximum ({MAX_ARRAY_LEN})")));
        }
        Ok(v as usize)
    }

    pub(crate) fn eval_index(&self, expr: &IntExpr, len: usize, scope: &Scope) -> Result<usize> {
        let v = self.eval_int(expr, scope)?;
        if v < 0 || v as usize >= len {
            return Err(Error::at(expr.loc(), format!("index {v} out of bounds for length {len}")));
        }
        Ok(v as usize)
    }

    /// Resolves a port's declaration to either a component `DefId` or a `Shape`.
    fn resolve_port_spec(
        &self,
        mod_file: usize,
        pname: &Name,
        len: Option<&IntExpr>,
        ty: Option<&Path>,
        ty_len: Option<&IntExpr>,
        len_scope: Option<&Scope>,
    ) -> Result<std::result::Result<Shape, DefId>> {
        let arr_len = match len.or(ty_len) {
            Some(e) => Some(self.eval_len(e, len_scope)?),
            None => None,
        };
        match ty {
            None => {
                let shape = match arr_len {
                    Some(n) => Shape::Array(n, Box::new(Shape::Net)),
                    None => Shape::Net,
                };
                Ok(Ok(shape))
            }
            Some(ty_path) => match self.port_type(mod_file, ty_path, &pname.loc)? {
                (pid, Kind::Part) => {
                    if arr_len.is_some() {
                        return Err(Error::at(&pname.loc, format!("component port `{pname}` cannot be an array")));
                    }
                    Ok(Err(pid))
                }
                (iid, Kind::Interface) => {
                    let base = Shape::Iface(iid);
                    let shape = match arr_len {
                        Some(n) => Shape::Array(n, Box::new(base)),
                        None => base,
                    };
                    if self.defs.shape_stride(&shape) > MAX_ARRAY_LEN * 4 {
                        return Err(Error::at(&pname.loc, format!("port `{pname}` exceeds maximum flattened signal count")));
                    }
                    Ok(Ok(shape))
                }
                (_, Kind::Module | Kind::Netclass) => unreachable!(),
            },
        }
    }

    pub fn top(&mut self, id: &DefId) -> Result<()> {
        let def = self.defs.modules[id];
        let mut ports = Vec::new();
        for pd in &def.ports {
            let p = &pd.name;
            match &pd.kind {
                PortKind::Const { default: Some(d) } => ports.push(Bind::Val(d.clone())),
                PortKind::Const { default: None } => {
                    return Err(Error::at(
                        &p.loc,
                        format!("the top module cannot have required `const` parameter `{p}` without `= default`"),
                    ));
                }
                PortKind::Port { len, ty, ty_len, .. } => {
                    match self.resolve_port_spec(id.0, p, len.as_ref(), ty.as_ref(), ty_len.as_ref(), None)? {
                        Err(_) => return Err(Error::at(&p.loc, format!("the top module cannot have component ports (`{p}`)"))),
                        Ok(Shape::Net) => {
                            let n = self.nets.new_net();
                            self.nets.mark_explicit(n);
                            let o = self.tick();
                            self.nets.name(n, 0, o, p.to_string());
                            self.top_ports.push(n);
                            ports.push(Bind::Net(n));
                        }
                        Ok(shape) => {
                            let nets = self.new_bundle(&shape, 0, "", p, false);
                            self.top_ports.extend(&nets);
                            ports.push(Bind::Bundle(shape, nets));
                        }
                    }
                }
            }
        }
        let sid = self.new_scope(None, id.0, Inst::Top);
        let mut scope = Scope::new(sid, id.0, String::new(), 0);
        self.instantiate(def, &mut scope, ports, None)
    }

    fn instantiate(&mut self, def: &ModuleDef, scope: &mut Scope, ports: Vec<Bind>, call_loc: Option<&Loc>) -> Result<()> {
        self.depth_guard += 1;
        if self.depth_guard > 64 {
            return Err(Error::at(&def.loc, "modules nested too deeply (recursion?)"));
        }
        let empty_spec = NetSpec::default();
        for (pd, b) in def.ports.iter().zip(ports) {
            let p = &pd.name;
            let port_spec = match &pd.kind {
                PortKind::Port { spec, .. } => spec.as_deref(),
                PortKind::Const { .. } => None,
            };
            let port_v = port_spec.and_then(|s| s.voltage.as_ref());
            if let Some(sp) = port_spec
                && !sp.is_empty()
                && matches!(&b, Bind::Comp(..) | Bind::CompArray(..))
            {
                if let Some(vr) = &sp.voltage {
                    return Err(Error::at(&vr.loc, format!("component port `{p}` cannot declare a voltage `@ {}`", vr.text)));
                }
                return Err(Error::at(&p.loc, format!("component port `{p}` cannot declare `{}`", sp.display_suffix().trim())));
            }
            match &b {
                Bind::Net(n) => {
                    let o = self.tick();
                    self.nets.name(*n, scope.depth, o, format!("{}{p}", scope.prefix));
                    self.nets.mark_explicit(*n);
                    self.label(scope.id, 0, *n, p.to_string());
                    if let Some(vr) = port_v {
                        if scope.depth == 0 {
                            self.nets.set_rail_voltage(*n, vr.clone(), p.to_string());
                        } else {
                            self.port_v_checks.push(PortVCheck {
                                nets: vec![*n],
                                allow: vr.clone(),
                                port: p.to_string(),
                                module: def.name.to_string(),
                                loc: call_loc.cloned().unwrap_or_else(|| p.loc.clone()),
                            });
                        }
                    }
                    if let Some(sp) = port_spec {
                        self.apply_net_spec(scope.file, &Shape::Net, &[*n], sp, (p.as_str(), &p.loc), false)?;
                    }
                }
                Bind::Bundle(shape, nets) => {
                    let leaves = self.defs.shape_leaves(shape);
                    let shape_vs = self.defs.shape_voltages(shape);
                    for (((ns, ds), n), sv) in leaves.iter().zip(nets).zip(shape_vs) {
                        let o = self.tick();
                        let net_name = if ns.is_empty() { format!("{}{p}", scope.prefix) } else { format!("{}{p}_{ns}", scope.prefix) };
                        self.nets.name(*n, scope.depth, o, net_name);
                        self.nets.mark_explicit(*n);
                        let label = format!("{p}{ds}");
                        self.label(scope.id, 0, *n, label.clone());
                        if let Some(vr) = port_v.cloned().or(sv) {
                            if scope.depth == 0 {
                                self.nets.set_rail_voltage(*n, vr, label);
                            } else {
                                self.port_v_checks.push(PortVCheck {
                                    nets: vec![*n],
                                    allow: vr,
                                    port: label,
                                    module: def.name.to_string(),
                                    loc: call_loc.cloned().unwrap_or_else(|| p.loc.clone()),
                                });
                            }
                        }
                    }
                    self.apply_net_spec(scope.file, shape, nets, port_spec.unwrap_or(&empty_spec), (p.as_str(), &p.loc), false)?;
                }
                Bind::Comp(ci) => self.scopes[scope.id].comps.push((p.to_string(), *ci)),
                Bind::CompArray(..) | Bind::Mod(..) | Bind::ModArray(..) | Bind::Val(_) => {}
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
            Stmt::Net { decls, ty, ty_len } => {
                let base_shape = match ty {
                    None => Shape::Net,
                    Some(t) => Shape::Iface(self.defs.resolve_kind(scope.file, t, Kind::Interface, &decls[0].name.loc)?),
                };
                let shared_len = match ty_len {
                    Some(e) => Some(self.eval_len(e, Some(scope))?),
                    None => None,
                };
                for d in decls {
                    let n = &d.name;
                    if scope.binds.contains_key(n.as_str()) {
                        return Err(Error::at(&n.loc, format!("`{n}` is already defined in this module")));
                    }
                    let own_len = match &d.len {
                        Some(e) => Some(self.eval_len(e, Some(scope))?),
                        None => shared_len,
                    };
                    let shape = match own_len {
                        Some(len) => Shape::Array(len, Box::new(base_shape.clone())),
                        None => base_shape.clone(),
                    };
                    if self.defs.shape_stride(&shape) > MAX_ARRAY_LEN * 4 {
                        return Err(Error::at(&n.loc, format!("net `{n}` exceeds maximum flattened signal count")));
                    }
                    let raw_stem = if let Some((exp, eloc)) = &d.export {
                        if !scope.seen_exports.insert(exp.clone()) {
                            return Err(Error::at(eloc, format!("net export name `{exp:?}` declared twice in this module")));
                        }
                        exp.as_str()
                    } else {
                        n.as_str()
                    };
                    let b = match shape {
                        Shape::Net => {
                            let id = self.nets.new_net();
                            self.nets.mark_explicit(id);
                            let o = self.tick();
                            self.nets.name(id, scope.depth, o, format!("{}{raw_stem}", scope.prefix));
                            self.label(scope.id, 1, id, n.to_string());
                            self.apply_net_spec(scope.file, &Shape::Net, &[id], &d.spec, (n.as_str(), &n.loc), true)?;
                            Bind::Net(id)
                        }
                        shape => {
                            let nets = self.new_bundle(&shape, scope.depth, &scope.prefix, raw_stem, d.export.is_some());
                            let leaves = self.defs.shape_leaves(&shape);
                            let shape_vs = self.defs.shape_voltages(&shape);
                            for (((_, ds), &id), sv) in leaves.iter().zip(&nets).zip(shape_vs) {
                                let label = format!("{n}{ds}");
                                self.label(scope.id, 1, id, label.clone());
                                if let Some(vr) = d.spec.voltage.clone().or(sv) {
                                    self.nets.set_rail_voltage(id, vr, label);
                                }
                            }
                            self.apply_net_spec(scope.file, &shape, &nets, &d.spec, (n.as_str(), &n.loc), false)?;
                            Bind::Bundle(shape, nets)
                        }
                    };
                    scope.binds.insert(n.to_string(), b);
                }
            }
            Stmt::Nc(nodes) => {
                for node in nodes {
                    for (ci, nums) in self.comp_pins(node, scope)? {
                        for n in nums {
                            self.comps[ci].nc.insert(n);
                        }
                    }
                }
            }
            Stmt::Bind { name, len, call, loc } => {
                if self.is_layout_builtin(scope.file, call) {
                    return Err(Error::at(loc, format!("layout directive `{}` does not produce a value to bind", show(&call.callee))));
                }
                if scope.binds.contains_key(name.as_str()) {
                    return Err(Error::at(loc, format!("`{name}` is already defined in this module")));
                }
                let b = match len {
                    None => self.call(call, Some((name.as_str(), name.as_str())), scope)?,
                    Some(len_expr) => {
                        let count = self.eval_len(len_expr, Some(scope))?;
                        self.call_array(call, name.as_str(), count, scope)?
                    }
                };
                scope.binds.insert(name.to_string(), b);
            }
            Stmt::Chain(ch) => {
                if let [Elem::Call(None, call)] = ch.elems.as_slice()
                    && self.is_layout_builtin(scope.file, call)
                {
                    return self.exec_layout_builtin(call, scope);
                }
                if let [Elem::Call(Some(n), call)] = ch.elems.as_slice()
                    && self.is_layout_builtin(scope.file, call)
                {
                    return Err(Error::at(&n.loc, format!("layout directive `{}` does not produce a value to bind", show(&call.callee))));
                }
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
                    let nm = name.as_ref().map(|n| (n.as_str(), n.as_str()));
                    let b = self.call(call, nm, scope)?;
                    if let Some(n) = name {
                        scope.binds.insert(n.to_string(), b);
                    }
                } else if let [only] = ch.elems.as_slice()
                    && let Some((total, call)) = self.peel_standalone_module_repeat(only, scope)?
                {
                    if let Some(e) = &call.ends {
                        return Err(Error::at(
                            &e.loc,
                            "`[p, q]` names the two ends of a part in a chain; this call is alone in its statement",
                        ));
                    }
                    let (id, _) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                    let mut rep_sids = Vec::with_capacity(total);
                    for _ in 0..total {
                        if let Bind::Mod(sid, _, _) = self.call_module(&id, call, None, None, scope)? {
                            rep_sids.push(sid);
                        }
                    }
                    if rep_sids.len() >= 2 {
                        self.layout.replicate_scopes.push((self.defs.modules[&id].name.to_string(), rep_sids));
                    }
                } else if matches!(ch.elems.as_slice(), [Elem::Node(_) | Elem::Tuple(..)]) {
                    return Err(Error::at(&ch.loc, "a node alone connects nothing"));
                } else {
                    let tree = self.pre(&ch.elems, scope)?;
                    if let Some(call) = tree.first().and_then(R::call_head) {
                        return Err(Error::at(
                            &call.loc,
                            format!("the chain starts on `{}`: its first end is left unconnected", show(&call.callee)),
                        ));
                    }
                    let width = self.width(&tree)?;
                    if self.tree_has_bundle_module(&tree, scope)? {
                        self.emit_vec(&tree, None, width, scope)?;
                    } else {
                        for k in 0..width {
                            self.emit(&tree, None, k, width, scope)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn peel_standalone_module_repeat<'c>(&self, elem: &'c Elem, scope: &Scope) -> Result<Option<(usize, &'c Call)>> {
        if !matches!(elem, Elem::Repeat(..)) {
            return Ok(None);
        }
        let mut cur = elem;
        let mut counts = Vec::new();
        while let Elem::Repeat(c_expr, inner, _) = cur {
            counts.push(c_expr);
            cur = inner;
        }
        let Elem::Call(None, call) = cur else { return Ok(None) };
        let (_, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
        if kind != Kind::Module {
            return Ok(None);
        }
        let mut total = 1usize;
        for c_expr in counts {
            let n = self.eval_int(c_expr, scope)?;
            if n < 0 {
                return Err(Error::at(c_expr.loc(), format!("repeat count must be at least 0, got {n}")));
            }
            total = total.saturating_mul(n as usize);
            if total > MAX_ARRAY_LEN {
                return Err(Error::at(c_expr.loc(), format!("repeat count {total} exceeds maximum ({MAX_ARRAY_LEN})")));
            }
        }
        Ok(Some((total, call)))
    }

    /// Instantiates a part or a module (`names`: `(lock_label, net_home_name)`).
    fn call(&mut self, call: &Call, names: Option<(&str, &str)>, scope: &mut Scope) -> Result<Bind> {
        let (id, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
        match kind {
            Kind::Part => self.call_part(&id, call, names, None, scope),
            Kind::Module => self.call_module(&id, call, names.map(|(l, _)| l), None, scope),
            Kind::Interface => Err(Error::at(
                &call.loc,
                format!("`{}` is an interface: declare one with `net x : {};`", show(&call.callee), show(&call.callee)),
            )),
            Kind::Netclass => Err(Error::at(
                &call.loc,
                format!("`{}` is a netclass: attach it to a net or port with `@ {}`", show(&call.callee), show(&call.callee)),
            )),
        }
    }

    /// Instantiates an explicit array binding `name[count] = Call(...)`.
    fn call_array(&mut self, call: &Call, base_name: &str, count: usize, scope: &mut Scope) -> Result<Bind> {
        let (id, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
        match kind {
            Kind::Part => {
                let mut cis = Vec::with_capacity(count);
                for k in 0..count {
                    let ql = format!("{base_name}[{k}]");
                    let qn = format!("{base_name}_{k}");
                    let Bind::Comp(ci) = self.call_part(&id, call, Some((&ql, &qn)), Some((k, count)), scope)? else { unreachable!() };
                    cis.push(ci);
                }
                Ok(Bind::CompArray(cis))
            }
            Kind::Module => self.call_module(&id, call, Some(base_name), Some(count), scope),
            Kind::Interface => Err(Error::at(
                &call.loc,
                format!("`{}` is an interface: declare one with `net {base_name}[{count}] : {};`", show(&call.callee), show(&call.callee)),
            )),
            Kind::Netclass => Err(Error::at(
                &call.loc,
                format!("`{}` is a netclass: attach it to a net or port with `@ {}`", show(&call.callee), show(&call.callee)),
            )),
        }
    }

    fn eval_int(&self, expr: &IntExpr, scope: &Scope) -> Result<i64> {
        match expr {
            IntExpr::Lit(v, _) => Ok(*v),
            IntExpr::Var(n) => match scope.binds.get(n.as_str()) {
                Some(Bind::Val(s)) => s.trim().parse::<i64>().map_err(|_| Error::at(&n.loc, format!("`{n}` is `{s}`, not an integer"))),
                Some(_) => Err(Error::at(&n.loc, format!("`{n}` is not an integer `const` value"))),
                None => Err(Error::at(&n.loc, format!("`{n}` is not defined"))),
            },
            IntExpr::Neg(inner, l) => self.eval_int(inner, scope)?.checked_neg().ok_or_else(|| Error::at(l, "integer overflow")),
            IntExpr::Bin(op, a, b, l) => {
                let lv = self.eval_int(a, scope)?;
                let rv = self.eval_int(b, scope)?;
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

    pub(crate) fn eval_scalar_arg(&self, v: &Value, _loc: &Loc, scope: &Scope) -> Result<String> {
        match v {
            Value::Text(t) => Ok(t.clone()),
            Value::Expr(e) => Ok(self.eval_int(e, scope)?.to_string()),
            Value::Node(n) if n.subs.is_empty() => match scope.binds.get(n.base.as_str()) {
                Some(Bind::Val(s)) => Ok(s.clone()),
                Some(_) => Err(Error::at(&n.loc, format!("`{}` is not a `const` value", n.base))),
                None => Ok(n.base.to_string()),
            },
            Value::Node(n) => Err(Error::at(&n.loc, "expected a value, found a pin reference")),
            Value::Tuple(_, l) => Err(Error::at(l, "expected a value, found a tuple")),
            Value::Array(_, l) => Err(Error::at(l, "expected a single value, found an array `[...]`")),
        }
    }

    fn call_part(
        &mut self,
        id: &DefId,
        call: &Call,
        names: Option<(&str, &str)>,
        elem_idx: Option<(usize, usize)>,
        scope: &mut Scope,
    ) -> Result<Bind> {
        let mut part = (*self.defs.part_checked(id)?).clone();
        let mut ref_ = None;
        let mut near_exempt = false;
        let mut pending_near: Option<(f64, Loc)> = None;
        let mut explicit_near: Vec<(usize, Vec<String>, f64)> = Vec::new();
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
            let (v_elem, v_loc) = match (v, elem_idx) {
                (Value::Array(vs, aloc), Some((idx, total))) => {
                    if vs.len() != total {
                        return Err(Error::at(aloc, format!("array argument has {} values, expected {total}", vs.len())));
                    }
                    (&vs[idx], aloc)
                }
                _ => (v, loc),
            };
            if k == "near" {
                match v_elem {
                    Value::Node(n) if n.subs.is_empty() && n.base.text == "false" => {
                        near_exempt = true;
                        pending_near = None;
                        explicit_near.clear();
                    }
                    Value::Node(n) if n.subs.is_empty() && n.base.text == "true" => {
                        return Err(Error::at(v_loc, "`near` takes a distance (`2.5mm`), a target (`u`, `u.VDD`), or `false`"));
                    }
                    Value::Text(_) => {
                        let s = self.eval_scalar_arg(v_elem, v_loc, scope)?;
                        let mm = parse_mm(&s)
                            .ok_or_else(|| Error::at(v_loc, format!("`near` expects distance in `mm`/`um`/`mil`, got `{s}`")))?;
                        pending_near = Some((mm, v_loc.clone()));
                    }
                    Value::Node(n)
                        if n.subs.is_empty()
                            && (!scope.binds.contains_key(n.base.as_str())
                                || matches!(scope.binds.get(n.base.as_str()), Some(Bind::Val(_)))) =>
                    {
                        let s = self.eval_scalar_arg(v_elem, v_loc, scope)?;
                        let mm = parse_mm(&s).ok_or_else(|| {
                            Error::at(v_loc, format!("`near`: `{s}` is neither a distance (`2.5mm`) nor a defined component or pin"))
                        })?;
                        pending_near = Some((mm, v_loc.clone()));
                    }
                    _ => {
                        let targets = self.resolve_comp_targets(v_elem, v_loc, scope)?;
                        if let Some((idx, total)) = elem_idx
                            && targets.len() == total
                        {
                            let (tc, tp) = &targets[idx];
                            explicit_near.push((*tc, tp.clone(), 3.0));
                        } else {
                            for (tc, tp) in targets {
                                explicit_near.push((tc, tp, 3.0));
                            }
                        }
                    }
                }
                continue;
            }
            if matches!(k.as_str(), "fitted" | "bom") {
                let flag = match v_elem {
                    Value::Node(n) if n.subs.is_empty() && matches!(n.base.text.as_str(), "true" | "false") => n.base.text == "true",
                    _ => return Err(Error::at(v_loc, format!("field `{k}` takes `true` or `false`"))),
                };
                if k == "fitted" {
                    part.fitted = Some(flag);
                } else {
                    part.in_bom = Some(flag);
                }
                continue;
            }
            let text = self.eval_scalar_arg(v_elem, v_loc, scope)?;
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
        let ci = self.comps.len();
        if let Some((ql, _)) = names {
            self.scopes[scope.id].comps.push((ql.to_string(), ci));
        }
        let part_swaps = if part.fitted.unwrap_or(true) { part.swappable_pins.clone() } else { Vec::new() };
        self.comps.push(Comp {
            scope: scope.id,
            name: names.map(|(ql, _)| ql.to_string()),
            home: (scope.depth, format!("{}{}", scope.prefix, names.map_or("", |(_, qn)| qn))),
            part,
            ref_,
            pin_net: BTreeMap::new(),
            nc: BTreeSet::new(),
            near_exempt,
            pending_near,
            loc: call.loc.clone(),
            end: call.end.clone(),
        });
        for (tc, tp, max_mm) in explicit_near {
            if tc != ci {
                self.layout.proximity.push(layout::RawProximity { comp: ci, comp_pads: Vec::new(), target: tc, target_pads: tp, max_mm });
            }
        }
        for (group, pads) in part_swaps {
            self.layout.pin_swaps.push(layout::RawPinSwap { comp: ci, group, pads, loc: call.loc.clone() });
        }
        Ok(Bind::Comp(ci))
    }

    fn call_module(
        &mut self,
        id: &DefId,
        call: &Call,
        name: Option<&str>,
        explicit_count: Option<usize>,
        scope: &mut Scope,
    ) -> Result<Bind> {
        enum PortPass {
            Scalar(Bind, Vec<PinAnchor>),
            Vec(Vec<(Bind, Vec<PinAnchor>)>),
        }

        let def = self.defs.modules[id];
        let mut raw_args: Vec<Option<(&Value, &Loc)>> = vec![None; def.ports.len()];
        let mut pos = 0;
        for a in &call.args {
            let (idx, v, loc) = match a {
                Arg::Pos(v) => {
                    pos += 1;
                    if pos > def.ports.len() {
                        return Err(Error::at(&call.loc, format!("`{}` has {} ports", def.name, def.ports.len())));
                    }
                    (pos - 1, v, &call.loc)
                }
                Arg::Named(k, v, l) => match def.ports.iter().position(|p| p.name == *k) {
                    Some(i) => (i, v, l),
                    None => return Err(Error::at(l, format!("`{}` has no port `{k}`", def.name))),
                },
            };
            if raw_args[idx].replace((v, loc)).is_some() {
                return Err(Error::at(&call.loc, format!("port `{}` connected twice", def.ports[idx].name)));
            }
        }

        let mut vec_width: Option<(usize, String)> = explicit_count.map(|n| (n, format!("{base}[{n}]", base = name.unwrap_or(""))));
        let mut set_vec = |n: usize, pname: &str, loc: &Loc| -> Result<()> {
            if n == 0 || n > MAX_ARRAY_LEN {
                return Err(Error::at(loc, format!("vectorized call count {n} out of range (1..={MAX_ARRAY_LEN})")));
            }
            match &vec_width {
                Some((prev, prev_src)) if *prev != n => Err(Error::at(
                    loc,
                    format!("vectorized arguments to `{}` have different lengths: {prev} (`{prev_src}`) and {n} (`{pname}`)", def.name),
                )),
                Some(_) => Ok(()),
                None => {
                    vec_width = Some((n, pname.to_string()));
                    Ok(())
                }
            }
        };

        // Pass 1: evaluate `const` parameters (scalar or `[v0, v1, ...]` array)
        let mut passes: Vec<Option<PortPass>> = (0..def.ports.len()).map(|_| None).collect();
        let mut const_scope = Scope::new(0, id.0, String::new(), 0);
        for (i, pd) in def.ports.iter().enumerate() {
            if let PortKind::Const { default } = &pd.kind {
                match raw_args[i] {
                    Some((Value::Array(vs, aloc), _)) => {
                        set_vec(vs.len(), pd.name.as_str(), aloc)?;
                        let mut vals = Vec::with_capacity(vs.len());
                        for it in vs {
                            vals.push((Bind::Val(self.eval_scalar_arg(it, aloc, scope)?), Vec::new()));
                        }
                        passes[i] = Some(PortPass::Vec(vals));
                    }
                    Some((v, loc)) => {
                        let s = self.eval_scalar_arg(v, loc, scope)?;
                        const_scope.binds.insert(pd.name.to_string(), Bind::Val(s.clone()));
                        passes[i] = Some(PortPass::Scalar(Bind::Val(s), Vec::new()));
                    }
                    None => {
                        if let Some(s) = default {
                            const_scope.binds.insert(pd.name.to_string(), Bind::Val(s.clone()));
                            passes[i] = Some(PortPass::Scalar(Bind::Val(s.clone()), Vec::new()));
                        }
                    }
                }
            }
        }
        let missing: Vec<&str> = def
            .ports
            .iter()
            .enumerate()
            .filter(|(i, _)| passes[*i].is_none() && raw_args[*i].is_none())
            .map(|(_, p)| p.name.as_str())
            .collect();
        if !missing.is_empty() {
            return Err(Error::at(&call.loc, format!("unconnected ports: {}", missing.join(", "))));
        }

        // Pass 2: evaluate electrical & component ports (scalar rank +0 or vectorized rank +1)
        for (i, pd) in def.ports.iter().enumerate() {
            if passes[i].is_some() {
                continue;
            }
            let (v, loc) = raw_args[i].unwrap();
            let pname = pd.name.as_str();
            let PortKind::Port { len, ty, ty_len, .. } = &pd.kind else { unreachable!() };
            match self.resolve_port_spec(id.0, &pd.name, len.as_ref(), ty.as_ref(), ty_len.as_ref(), Some(&const_scope))? {
                Err(pid) => {
                    let cis = self.resolve_comp_arg(v, loc, pname, &pid, scope)?;
                    match cis {
                        Ok(ci) => passes[i] = Some(PortPass::Scalar(Bind::Comp(ci), Vec::new())),
                        Err((list, aloc)) => {
                            set_vec(list.len(), pname, &aloc)?;
                            passes[i] = Some(PortPass::Vec(list.into_iter().map(|c| (Bind::Comp(c), Vec::new())).collect()));
                        }
                    }
                }
                Ok(Shape::Net) => {
                    let (conn, ancs) = self.value_conn_with_anchors(v, loc, pname, "a net", scope)?;
                    match conn {
                        Conn::Net(nid) => passes[i] = Some(PortPass::Scalar(Bind::Net(nid), ancs)),
                        Conn::Bundle(Shape::Array(n, elem), nets) if *elem == Shape::Net => {
                            set_vec(n, pname, loc)?;
                            passes[i] = Some(PortPass::Vec(nets.into_iter().zip(ancs).map(|(nid, a)| (Bind::Net(nid), vec![a])).collect()));
                        }
                        Conn::Bundle(..) => {
                            if let Value::Node(n) = v {
                                return Err(Error::at(&n.loc, format!("port `{pname}` takes a net, `{}` is a bundle", n.show())));
                            }
                            return Err(Error::at(loc, format!("port `{pname}` takes a net, found a tuple")));
                        }
                    }
                }
                Ok(want_shape) => {
                    let want_name = self.defs.shape_name(&want_shape);
                    let want_width = self.defs.shape_stride(&want_shape);
                    let (conn, ancs) = self.value_conn_with_anchors(v, loc, pname, &format!("a `{want_name}`"), scope)?;
                    match conn {
                        Conn::Net(_) => return Err(Error::at(loc, format!("port `{pname}` is a `{want_name}`, got a single net"))),
                        Conn::Bundle(got_shape, nets) => {
                            if self.shapes_compatible(&want_shape, &got_shape).is_ok() {
                                passes[i] = Some(PortPass::Scalar(Bind::Bundle(want_shape, nets), ancs));
                            } else if let Shape::Array(n, inner_got) = &got_shape
                                && self.shapes_compatible(&want_shape, inner_got).is_ok()
                            {
                                set_vec(*n, pname, loc)?;
                                let mut chunks = Vec::with_capacity(*n);
                                for k in 0..*n {
                                    chunks.push((
                                        Bind::Bundle(want_shape.clone(), nets[k * want_width..(k + 1) * want_width].to_vec()),
                                        ancs[k * want_width..(k + 1) * want_width].to_vec(),
                                    ));
                                }
                                passes[i] = Some(PortPass::Vec(chunks));
                            } else {
                                if matches!(got_shape, Shape::Tuple(_)) && nets.len() != want_width {
                                    return Err(Error::at(
                                        loc,
                                        format!("port `{pname}` is a `{want_name}` ({want_width} signals), the tuple has {}", nets.len()),
                                    ));
                                }
                                let got_name = self.defs.shape_name(&got_shape);
                                if self.defs.shape_stride(&got_shape) != want_width {
                                    return Err(Error::at(
                                        loc,
                                        format!(
                                            "port `{pname}` is a `{want_name}` ({want_width} signals), got `{got_name}` ({} signals)",
                                            nets.len()
                                        ),
                                    ));
                                }
                                return Err(Error::at(loc, format!("port `{pname}` is a `{want_name}`, got a `{got_name}`")));
                            }
                        }
                    }
                }
            }
        }

        let passes: Vec<PortPass> = passes.into_iter().map(Option::unwrap).collect();
        let total = vec_width.as_ref().map_or(1, |(n, _)| *n);
        let is_array = vec_width.is_some() && (total > 1 || explicit_count.is_some());
        let mut port_maps = Vec::with_capacity(total);
        let mut sids = Vec::with_capacity(total);

        for k in 0..total {
            let mut ports: Vec<Bind> = Vec::with_capacity(passes.len());
            let mut p_ancs: Vec<Vec<PinAnchor>> = Vec::with_capacity(passes.len());
            for p in &passes {
                let (b, a) = match p {
                    PortPass::Scalar(b, a) => (b.clone(), a.clone()),
                    PortPass::Vec(bs) => bs[k].clone(),
                };
                ports.push(b);
                p_ancs.push(a);
            }
            let (inst, si) = match name {
                Some(n) if is_array => (format!("{n}_{k}"), Inst::Named(format!("{n}[{k}]"))),
                Some(n) => (n.to_string(), Inst::Named(n.to_string())),
                None => {
                    let c = scope.anon.entry(def.name.to_string()).or_insert(0);
                    *c += 1;
                    (
                        format!("{}#{}", def.name, c),
                        Inst::Anon(
                            def.name.to_string(),
                            ports
                                .iter()
                                .filter_map(|b| match b {
                                    Bind::Net(n) => Some(Arg0::Net(*n)),
                                    Bind::Bundle(_, nets) => nets.first().map(|n| Arg0::Net(*n)),
                                    Bind::Comp(ci) => Some(Arg0::Comp(*ci)),
                                    Bind::Val(v) => Some(Arg0::Val(v.clone())),
                                    Bind::CompArray(..) | Bind::Mod(..) | Bind::ModArray(..) => None,
                                })
                                .collect(),
                        ),
                    )
                }
            };
            let sid = self.new_scope(Some(scope.id), id.0, si);
            sids.push(sid);
            let mut sub = Scope::new(sid, id.0, format!("{}{inst}.", scope.prefix), scope.depth + 1);
            for (pd, ancs) in def.ports.iter().zip(p_ancs) {
                if ancs.iter().any(Option::is_some) {
                    sub.port_anchors.insert(pd.name.to_string(), ancs);
                }
            }
            self.instantiate(def, &mut sub, ports, Some(&call.loc))?;
            let port_map = def
                .ports
                .iter()
                .filter_map(|pd| match &sub.binds[pd.name.as_str()] {
                    b @ (Bind::Net(_) | Bind::Bundle(..)) => Some((pd.name.to_string(), b.clone())),
                    _ => None,
                })
                .collect();
            port_maps.push(port_map);
        }

        if sids.len() >= 2 {
            self.layout.replicate_scopes.push((def.name.to_string(), sids.clone()));
        }

        if is_array {
            Ok(Bind::ModArray(sids, def.name.to_string(), port_maps))
        } else {
            Ok(Bind::Mod(sids[0], def.name.to_string(), port_maps.into_iter().next().unwrap()))
        }
    }

    fn resolve_comp_arg(
        &self,
        v: &Value,
        call_loc: &Loc,
        pname: &str,
        pid: &DefId,
        scope: &Scope,
    ) -> Result<std::result::Result<usize, (Vec<usize>, Loc)>> {
        let check_ci = |ci: usize, loc: &Loc, label: &str| -> Result<usize> {
            let part = &self.comps[ci].part;
            if !part.lineage.contains(pid) {
                return Err(Error::at(loc, format!("port `{pname}` takes a `{}`, `{label}` is a `{}`", self.defs.label(pid), part.name)));
            }
            Ok(ci)
        };
        match v {
            Value::Node(n) => match scope.binds.get(n.base.as_str()) {
                Some(Bind::Comp(ci)) if n.subs.is_empty() => Ok(Ok(check_ci(*ci, &n.loc, &n.base)?)),
                Some(Bind::CompArray(cis)) => match n.subs.as_slice() {
                    [] => {
                        for &ci in cis {
                            check_ci(ci, &n.loc, &n.base)?;
                        }
                        Ok(Err((cis.clone(), n.loc.clone())))
                    }
                    [Sub::Index { keep_outer: false, items, loc }] => {
                        if let [SliceItem::Single(idx_expr)] = items.as_slice() {
                            let idx = self.eval_index(idx_expr, cis.len(), scope)?;
                            Ok(Ok(check_ci(cis[idx], &n.loc, &n.show())?))
                        } else {
                            let idxs = self.eval_slice_indices(items, cis.len(), loc, scope)?;
                            let picked: Vec<usize> = idxs.into_iter().map(|i| cis[i]).collect();
                            for &ci in &picked {
                                check_ci(ci, &n.loc, &n.show())?;
                            }
                            Ok(Err((picked, n.loc.clone())))
                        }
                    }
                    _ => Err(Error::at(&n.loc, format!("port `{pname}` takes a `{}` component", self.defs.label(pid)))),
                },
                _ => Err(Error::at(&n.loc, format!("port `{pname}` takes a `{}` component", self.defs.label(pid)))),
            },
            Value::Array(vs, aloc) => {
                let mut list = Vec::with_capacity(vs.len());
                for it in vs {
                    match self.resolve_comp_arg(it, aloc, pname, pid, scope)? {
                        Ok(ci) => list.push(ci),
                        Err(_) => return Err(Error::at(aloc, format!("nested component array on port `{pname}`"))),
                    }
                }
                Ok(Err((list, aloc.clone())))
            }
            _ => Err(Error::at(call_loc, format!("port `{pname}` takes a `{}` component", self.defs.label(pid)))),
        }
    }

    fn value_conn_with_anchors(
        &mut self,
        v: &Value,
        call_loc: &Loc,
        pname: &str,
        expected: &str,
        scope: &mut Scope,
    ) -> Result<(Conn, Vec<PinAnchor>)> {
        match v {
            Value::Node(n) => self.node_with_anchors(n, scope),
            Value::Tuple(nodes, _) => self.tuple_with_anchors(nodes, scope),
            Value::Array(items, aloc) => {
                if items.len() > MAX_ARRAY_LEN {
                    return Err(Error::at(aloc, format!("array argument has {} elements (maximum {MAX_ARRAY_LEN})", items.len())));
                }
                let mut elem_shape: Option<Shape> = None;
                let mut flat_nets = Vec::new();
                let mut flat_ancs = Vec::new();
                for it in items {
                    let (c, ancs) = self.value_conn_with_anchors(it, aloc, pname, expected, scope)?;
                    let (sh, ns) = match c {
                        Conn::Net(nid) => (Shape::Net, vec![nid]),
                        Conn::Bundle(sh, ns) => (sh, ns),
                    };
                    elem_shape = Some(match elem_shape {
                        None => sh,
                        Some(acc) => match (&acc, &sh) {
                            (Shape::Net, Shape::Net) => Shape::Net,
                            (Shape::Net, _) | (_, Shape::Net) => {
                                return Err(Error::at(aloc, "array argument mixes single nets and bundles"));
                            }
                            _ => self.shapes_compatible(&acc, &sh).map_err(|msg| Error::at(aloc, msg))?,
                        },
                    });
                    flat_nets.extend(ns);
                    flat_ancs.extend(ancs);
                }
                Ok((Conn::Bundle(Shape::Array(items.len(), Box::new(elem_shape.unwrap())), flat_nets), flat_ancs))
            }
            Value::Text(t) => Err(Error::at(call_loc, format!("port `{pname}` takes {expected}, found `{t}`"))),
            Value::Expr(e) => Err(Error::at(e.loc(), format!("port `{pname}` takes {expected}, found an integer expression"))),
        }
    }

    pub(crate) fn value_conn(&mut self, v: &Value, call_loc: &Loc, pname: &str, expected: &str, scope: &mut Scope) -> Result<Conn> {
        self.value_conn_with_anchors(v, call_loc, pname, expected, scope).map(|(c, _)| c)
    }

    /// Checks whether two bundle shapes can be connected together, returning
    /// the more specific resolved `Shape`.
    fn shapes_compatible(&self, a: &Shape, b: &Shape) -> std::result::Result<Shape, String> {
        if a == b {
            return Ok(a.clone());
        }
        if matches!(a, Shape::Tuple(_)) || matches!(b, Shape::Tuple(_)) {
            let wa = self.defs.shape_stride(a);
            let wb = self.defs.shape_stride(b);
            if wa != wb {
                return Err(format!("bundles of different widths: {wa} and {wb}"));
            }
            return Ok(if matches!(a, Shape::Tuple(_)) { b.clone() } else { a.clone() });
        }
        // An untyped 1D wire array (`net x[N]` or `dq[0..N]`) matches an N-wire interface,
        // while two distinct named interfaces remain incompatible.
        let is_wire_array = |s: &Shape| matches!(s, Shape::Array(_, elem) if **elem == Shape::Net);
        if (is_wire_array(a) && matches!(b, Shape::Iface(_))) || (matches!(a, Shape::Iface(_)) && is_wire_array(b)) {
            let wa = self.defs.shape_stride(a);
            let wb = self.defs.shape_stride(b);
            if wa != wb {
                return Err(format!("bundles of different widths: {wa} and {wb}"));
            }
            return Ok(if matches!(a, Shape::Iface(_)) { a.clone() } else { b.clone() });
        }
        if let (Shape::Array(n1, e1), Shape::Array(n2, e2)) = (a, b) {
            if n1 != n2 {
                let wa = self.defs.shape_stride(a);
                let wb = self.defs.shape_stride(b);
                return Err(format!("bundles of different widths: {wa} and {wb}"));
            }
            let inner = self.shapes_compatible(e1, e2)?;
            return Ok(Shape::Array(*n1, Box::new(inner)));
        }
        Err(format!("bundles of different interfaces: `{}` and `{}`", self.defs.shape_name(a), self.defs.shape_name(b)))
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

    pub(crate) fn eval_slice_indices(&self, items: &[SliceItem], arr_len: usize, iloc: &Loc, scope: &Scope) -> Result<Vec<usize>> {
        let mut indices = Vec::new();
        for it in items {
            match it {
                SliceItem::Single(e) => indices.push(self.eval_index(e, arr_len, scope)?),
                SliceItem::Range { start, end, inclusive, loc } => {
                    let lo = self.eval_int(start, scope)?;
                    let hi_raw = self.eval_int(end, scope)?;
                    let hi = if *inclusive { hi_raw.checked_add(1).ok_or_else(|| Error::at(loc, "integer overflow"))? } else { hi_raw };
                    if lo < 0 {
                        return Err(Error::at(start.loc(), format!("negative slice start {lo}")));
                    }
                    if hi <= lo {
                        return Err(Error::at(loc, format!("empty slice `{}..{}`", lo, hi)));
                    }
                    if hi as usize > arr_len {
                        return Err(Error::at(end.loc(), format!("slice end {hi} out of bounds for length {arr_len}")));
                    }
                    indices.extend((lo as usize)..(hi as usize));
                }
            }
        }
        if indices.len() > MAX_ARRAY_LEN {
            return Err(Error::at(iloc, format!("slice selects {} elements (maximum {MAX_ARRAY_LEN})", indices.len())));
        }
        Ok(indices)
    }

    pub(crate) fn select_pure_subs_with_shape(
        &self,
        mut shape: Shape,
        mut indices: Vec<usize>,
        subs: &[Sub],
        owner: &str,
        scope: &Scope,
    ) -> Result<(Shape, Vec<usize>)> {
        for sub in subs {
            match sub {
                Sub::Field(fname) if fname.text == "join" => {
                    return Err(Error::at(&fname.loc, "cannot use `.join` in `nc`"));
                }
                Sub::Field(fname) => {
                    let (sh, ns) = self.project_field(&shape, &indices, fname, owner)?;
                    shape = sh;
                    indices = ns;
                }
                Sub::Chunks(k_expr, cloc) => {
                    let k = self.eval_len(k_expr, Some(scope))?;
                    let (arr_len, elem_shape) = match &shape {
                        Shape::Array(n, elem) => (*n, (**elem).clone()),
                        Shape::Tuple(n) => (*n, Shape::Net),
                        _ => {
                            return Err(Error::at(
                                cloc,
                                format!("`.chunks({k})` requires an array, found `{}`", self.defs.shape_name(&shape)),
                            ));
                        }
                    };
                    if arr_len % k != 0 {
                        return Err(Error::at(
                            cloc,
                            format!("cannot split length {arr_len} into chunks of {k} ({arr_len} is not divisible by {k})"),
                        ));
                    }
                    shape = Shape::Array(arr_len / k, Box::new(Shape::Array(k, Box::new(elem_shape))));
                }
                Sub::Index { keep_outer, items, loc } => {
                    let (sh, ns) = self.index_shape(&shape, &indices, (*keep_outer, items, loc), owner, scope)?;
                    shape = sh;
                    indices = ns;
                }
            }
        }
        Ok((shape, indices))
    }

    fn select_pure_subs(&self, shape: Shape, indices: Vec<usize>, subs: &[Sub], owner: &str, scope: &Scope) -> Result<Vec<usize>> {
        self.select_pure_subs_with_shape(shape, indices, subs, owner, scope).map(|(_, idx)| idx)
    }

    pub(crate) fn comp_pins(&self, node: &Node, scope: &Scope) -> Result<Vec<(usize, Vec<String>)>> {
        let (cis, rest) = match scope.binds.get(node.base.as_str()).cloned() {
            Some(Bind::Comp(ci)) => (vec![ci], node.subs.as_slice()),
            Some(Bind::CompArray(cis)) => match node.subs.first() {
                Some(Sub::Index { keep_outer: false, items, loc }) => {
                    let picked = if let [SliceItem::Single(idx_expr)] = items.as_slice() {
                        vec![cis[self.eval_index(idx_expr, cis.len(), scope)?]]
                    } else {
                        self.eval_slice_indices(items, cis.len(), loc, scope)?.into_iter().map(|i| cis[i]).collect()
                    };
                    (picked, &node.subs[1..])
                }
                _ => (cis, node.subs.as_slice()),
            },
            _ => return Err(Error::at(&node.loc, format!("`{}` is not a component", node.base))),
        };
        let Some(Sub::Field(first)) = rest.first() else {
            return Err(Error::at(&node.loc, format!("a pin or interface is needed: `{}.NAME`", node.base)));
        };
        let owner = format!("{}.{first}", node.base);
        let part_iface = self.comps[cis[0]].part.ifaces.iter().find(|i| i.name == first.text).cloned();
        let nums = if let Some(pi) = part_iface {
            let init: Vec<usize> = (0..pi.pins.len()).collect();
            let selected = self.select_pure_subs(pi.shape, init, &rest[1..], &owner, scope)?;
            let mut nums = Vec::new();
            for idx in selected {
                for num in self.comps[cis[0]].part.lookup(&pi.pins[idx]) {
                    if !nums.contains(&num) {
                        nums.push(num);
                    }
                }
            }
            nums
        } else {
            let all_nums = self.comps[cis[0]].part.lookup(first);
            if all_nums.is_empty() {
                let p = &self.comps[cis[0]].part;
                return Err(Error::at(&node.loc, format!("`{}` ({}) has no pin `{first}`; pins: {}", node.base, p.name, p.pin_names())));
            }
            match &rest[1..] {
                [] => all_nums,
                [Sub::Field(p), tail @ ..] if p.text == "pins" => {
                    let init: Vec<usize> = (0..all_nums.len()).collect();
                    let sh = Shape::Array(all_nums.len(), Box::new(Shape::Net));
                    let selected = self.select_pure_subs(sh, init, tail, &format!("{owner}.pins"), scope)?;
                    selected.into_iter().map(|i| all_nums[i].clone()).collect()
                }
                _ => return Err(Error::at(&node.loc, format!("`{owner}` is a single pin, it has no sub-signals"))),
            }
        };
        Ok(cis.into_iter().map(|ci| (ci, nums.clone())).collect())
    }

    fn is_wire_only_array(shape: &Shape) -> bool {
        match shape {
            Shape::Tuple(_) => true,
            Shape::Array(_, elem) => **elem == Shape::Net || Self::is_wire_only_array(elem),
            Shape::Net | Shape::Iface(_) => false,
        }
    }

    fn project_field<T: Clone>(&self, shape: &Shape, items: &[T], fname: &Name, owner: &str) -> Result<(Shape, Vec<T>)> {
        match shape {
            Shape::Iface(iid) => {
                let iface = &self.defs.ifaces[iid];
                let Some(f) = iface.fields.iter().find(|f| f.name == fname.text) else {
                    let avail: Vec<&str> = iface.fields.iter().map(|f| f.name.as_str()).collect();
                    return Err(Error::at(&fname.loc, format!("`{}` has no signal `{fname}`; signals: {}", iface.name, avail.join(", "))));
                };
                Ok((f.shape.clone(), items[f.offset..f.offset + f.stride].to_vec()))
            }
            Shape::Array(n, elem) => {
                if matches!(**elem, Shape::Net) {
                    return Err(Error::at(
                        &fname.loc,
                        format!("`{owner}` ({}) is a wire array, it has no `.{fname}`", self.defs.shape_name(shape)),
                    ));
                }
                let stride = self.defs.shape_stride(elem);
                let mut out_items = Vec::new();
                let mut out_elem = None;
                for k in 0..*n {
                    let (sub_sh, sub_ns) = self.project_field(elem, &items[k * stride..(k + 1) * stride], fname, owner)?;
                    out_elem = Some(sub_sh);
                    out_items.extend(sub_ns);
                }
                Ok((Shape::Array(*n, Box::new(out_elem.unwrap())), out_items))
            }
            Shape::Net | Shape::Tuple(_) => Err(Error::at(&fname.loc, format!("`{owner}` is a net, it has no `.{fname}`"))),
        }
    }

    fn index_shape<T: Clone>(
        &self,
        shape: &Shape,
        list: &[T],
        (keep_outer, items, iloc): (bool, &[SliceItem], &Loc),
        owner: &str,
        scope: &Scope,
    ) -> Result<(Shape, Vec<T>)> {
        if keep_outer {
            let Shape::Array(outer_n, inner_shape) = shape else {
                return Err(Error::at(
                    iloc,
                    format!("`[.., ...]` requires a 2D array (such as `.chunks(K)`), found `{}`", self.defs.shape_name(shape)),
                ));
            };
            let inner_stride = self.defs.shape_stride(inner_shape);
            let mut out_items = Vec::new();
            let mut out_inner = None;
            for k in 0..*outer_n {
                let (sub_sh, sub_ns) =
                    self.index_shape(inner_shape, &list[k * inner_stride..(k + 1) * inner_stride], (false, items, iloc), owner, scope)?;
                out_inner = Some(sub_sh);
                out_items.extend(sub_ns);
            }
            return Ok((Shape::Array(*outer_n, Box::new(out_inner.unwrap())), out_items));
        }

        let (arr_len, elem_shape, stride) = match shape {
            Shape::Array(n, elem) => (*n, (**elem).clone(), self.defs.shape_stride(elem)),
            Shape::Tuple(n) => (*n, Shape::Net, 1),
            Shape::Net => return Err(Error::at(iloc, format!("`{owner}` is a single net, not an array"))),
            Shape::Iface(iid) => {
                return Err(Error::at(iloc, format!("`{}` is an interface, not an array", self.defs.ifaces[iid].name)));
            }
        };
        if let [SliceItem::Single(idx_expr)] = items {
            let i = self.eval_index(idx_expr, arr_len, scope)?;
            Ok((elem_shape, list[i * stride..(i + 1) * stride].to_vec()))
        } else {
            let indices = self.eval_slice_indices(items, arr_len, iloc, scope)?;
            let mut picked = Vec::with_capacity(indices.len() * stride);
            for i in &indices {
                picked.extend_from_slice(&list[i * stride..(i + 1) * stride]);
            }
            Ok((Shape::Array(indices.len(), Box::new(elem_shape)), picked))
        }
    }

    /// Evaluates `.field`, `.join`, `.chunks(K)`, and `[...]` steps on `(shape, lanes)`.
    fn apply_subs_with_anchors(
        &mut self,
        mut shape: Shape,
        mut lanes: Vec<(usize, PinAnchor)>,
        subs: &[Sub],
        owner: &str,
        node_loc: &Loc,
        scope: &Scope,
    ) -> Result<(Conn, Vec<PinAnchor>)> {
        for sub in subs {
            match sub {
                Sub::Field(fname) if fname.text == "join" && matches!(shape, Shape::Array(..) | Shape::Tuple(..)) => {
                    if !Self::is_wire_only_array(&shape) {
                        return Err(Error::at(
                            &fname.loc,
                            format!("cannot `.join` `{}`: project a single wire signal first before joining", self.defs.shape_name(&shape)),
                        ));
                    }
                    let first = lanes[0].0;
                    for &(n, _) in &lanes[1..] {
                        self.nets.union(first, n);
                    }
                    let joined_anchor = match &lanes[0].1 {
                        Some((ci0, _, _)) if lanes.iter().all(|(_, a)| matches!(a, Some((ci, _, _)) if ci == ci0)) => {
                            let mut pads = Vec::new();
                            for (_, a) in &lanes {
                                if let Some((_, ps, _)) = a {
                                    for p in ps {
                                        if !pads.contains(p) {
                                            pads.push(p.clone());
                                        }
                                    }
                                }
                            }
                            Some((*ci0, pads, false))
                        }
                        _ => None,
                    };
                    shape = Shape::Net;
                    lanes = vec![(first, joined_anchor)];
                }
                Sub::Field(fname) => {
                    let (sh, ns) = self.project_field(&shape, &lanes, fname, owner)?;
                    shape = sh;
                    lanes = ns;
                }
                Sub::Chunks(k_expr, cloc) => {
                    let k = self.eval_len(k_expr, Some(scope))?;
                    let (arr_len, elem_shape) = match &shape {
                        Shape::Array(n, elem) => (*n, (**elem).clone()),
                        Shape::Tuple(n) => (*n, Shape::Net),
                        _ => {
                            return Err(Error::at(
                                cloc,
                                format!("`.chunks({k})` requires an array, found `{}`", self.defs.shape_name(&shape)),
                            ));
                        }
                    };
                    if arr_len % k != 0 {
                        return Err(Error::at(
                            cloc,
                            format!("cannot split length {arr_len} into chunks of {k} ({arr_len} is not divisible by {k})"),
                        ));
                    }
                    shape = Shape::Array(arr_len / k, Box::new(Shape::Array(k, Box::new(elem_shape))));
                }
                Sub::Index { keep_outer, items, loc } => {
                    let (sh, ns) = self.index_shape(&shape, &lanes, (*keep_outer, items, loc), owner, scope)?;
                    shape = sh;
                    lanes = ns;
                }
            }
        }
        let _ = node_loc;
        let (nets, anchors): (Vec<usize>, Vec<PinAnchor>) = lanes.into_iter().unzip();
        match shape {
            Shape::Net => Ok((Conn::Net(nets[0]), anchors)),
            other => Ok((Conn::Bundle(other, nets), anchors)),
        }
    }

    fn apply_subs(
        &mut self,
        shape: Shape,
        nets: Vec<usize>,
        subs: &[Sub],
        owner: &str,
        node_loc: &Loc,
        scope: &Scope,
    ) -> Result<(Conn, Vec<PinAnchor>)> {
        let lanes = nets.into_iter().map(|n| (n, None)).collect();
        self.apply_subs_with_anchors(shape, lanes, subs, owner, node_loc, scope)
    }

    fn comp_single_node(
        &mut self,
        ci: usize,
        base_label: &str,
        subs: &[Sub],
        node_loc: &Loc,
        scope: &Scope,
    ) -> Result<(Conn, Vec<PinAnchor>)> {
        let Some(first_sub) = subs.first() else {
            return Err(Error::at(node_loc, format!("`{base_label}` is a component: name the pin, `{base_label}.NAME`")));
        };
        let Sub::Field(first) = first_sub else {
            return Err(Error::at(node_loc, format!("`{base_label}` is a component: name a pin or interface before `[...]`")));
        };
        let part_iface = self.comps[ci].part.ifaces.iter().find(|i| i.name == first.text).cloned();
        if let Some(pi) = part_iface {
            let mut lanes = Vec::with_capacity(pi.pins.len());
            let mut nets = Vec::with_capacity(pi.pins.len());
            for p in &pi.pins {
                let pad_nums = self.comps[ci].part.lookup(p);
                let nid = self.pin_conn(ci, p).expect("interface pins are checked at definition");
                nets.push(nid);
                lanes.push((nid, Some((ci, pad_nums, false))));
            }
            let leaves = self.defs.shape_leaves(&pi.shape);
            let (depth, home) = self.comps[ci].home.clone();
            for ((ns, _), n) in leaves.iter().zip(&nets) {
                let o = self.tick();
                let label = if ns.is_empty() { format!("{home}.{first}") } else { format!("{home}.{first}_{ns}") };
                self.nets.name_weak(*n, depth, o, label);
            }
            let owner = format!("{base_label}.{first}");
            self.apply_net_spec(pi.file, &pi.shape, &nets, &pi.spec, (&owner, node_loc), false)?;
            return self.apply_subs_with_anchors(pi.shape, lanes, &subs[1..], &owner, node_loc, scope);
        }
        let nums = self.comps[ci].part.lookup(first);
        if nums.is_empty() {
            let p = &self.comps[ci].part;
            let ifs: Vec<&str> = p.ifaces.iter().map(|i| i.name.as_str()).collect();
            let extra = if ifs.is_empty() { String::new() } else { format!("; interfaces: {}", ifs.join(", ")) };
            return Err(Error::at(node_loc, format!("`{base_label}` ({}) has no pin `{first}`; pins: {}{extra}", p.name, p.pin_names())));
        }
        if let Some(Sub::Field(second)) = subs.get(1)
            && second.text == "pins"
        {
            let (depth, home) = self.comps[ci].home.clone();
            let mut lanes = Vec::with_capacity(nums.len());
            for num in &nums {
                let n = self.pin_net(ci, num);
                let o = self.tick();
                self.nets.name_weak(n, depth, o, format!("{home}.{num}"));
                lanes.push((n, Some((ci, vec![num.clone()], true))));
            }
            let shape = Shape::Array(lanes.len(), Box::new(Shape::Net));
            let owner = format!("{base_label}.{first}.pins");
            return self.apply_subs_with_anchors(shape, lanes, &subs[2..], &owner, node_loc, scope);
        }
        if subs.len() > 1 {
            return Err(Error::at(node_loc, format!("`{base_label}.{first}`: too many `.` levels")));
        }
        let n = self.pin_conn(ci, first).expect("nums checked non-empty");
        let (depth, home) = self.comps[ci].home.clone();
        let o = self.tick();
        self.nets.name_weak(n, depth, o, format!("{home}.{first}"));
        Ok((Conn::Net(n), vec![Some((ci, nums, false))]))
    }

    /// Resolves a node to a net or a bundle plus optional per-lane pin anchors.
    fn node_with_anchors(&mut self, node: &Node, scope: &mut Scope) -> Result<(Conn, Vec<PinAnchor>)> {
        let subs = node.subs.as_slice();
        match scope.binds.get(node.base.as_str()).cloned() {
            Some(Bind::Net(n)) => {
                let anc = scope.port_anchors.get(node.base.as_str()).and_then(|v| v.first().cloned()).unwrap_or(None);
                self.apply_subs_with_anchors(Shape::Net, vec![(n, anc)], subs, node.base.as_str(), &node.loc, scope)
            }
            Some(Bind::Bundle(shape, nets)) => {
                let lanes = match scope.port_anchors.get(node.base.as_str()) {
                    Some(ancs) if ancs.len() == nets.len() => nets.into_iter().zip(ancs.iter().cloned()).collect(),
                    _ => nets.into_iter().map(|n| (n, None)).collect(),
                };
                self.apply_subs_with_anchors(shape, lanes, subs, node.base.as_str(), &node.loc, scope)
            }
            Some(Bind::Comp(ci)) => self.comp_single_node(ci, node.base.as_str(), subs, &node.loc, scope),
            Some(Bind::CompArray(mut cis)) => {
                let mut rest = subs;
                let mut owner = node.base.text.clone();
                if let Some(Sub::Index { keep_outer: false, items, loc }) = rest.first() {
                    if let [SliceItem::Single(idx_expr)] = items.as_slice() {
                        let i = self.eval_index(idx_expr, cis.len(), scope)?;
                        let lbl = format!("{owner}[{i}]");
                        return self.comp_single_node(cis[i], &lbl, &rest[1..], &node.loc, scope);
                    }
                    let idxs = self.eval_slice_indices(items, cis.len(), loc, scope)?;
                    cis = idxs.into_iter().map(|i| cis[i]).collect();
                    rest = &rest[1..];
                }
                let Some(Sub::Field(first)) = rest.first() else {
                    return Err(Error::at(
                        &node.loc,
                        format!("`{owner}` is a component array: index an element or project a pin, `{owner}.NAME`"),
                    ));
                };
                owner = format!("{owner}.{first}");
                let part_iface = self.comps[cis[0]].part.ifaces.iter().find(|i| i.name == first.text).cloned();
                if let Some(pi) = part_iface {
                    let leaves = self.defs.shape_leaves(&pi.shape);
                    let mut all_lanes = Vec::with_capacity(cis.len() * pi.pins.len());
                    for &ci in &cis {
                        let (depth, home) = self.comps[ci].home.clone();
                        let mut ci_nets = Vec::with_capacity(pi.pins.len());
                        for (p, (ns, _)) in pi.pins.iter().zip(&leaves) {
                            let pad_nums = self.comps[ci].part.lookup(p);
                            let n = self.pin_conn(ci, p).expect("interface pins are checked at definition");
                            let o = self.tick();
                            let label = if ns.is_empty() { format!("{home}.{first}") } else { format!("{home}.{first}_{ns}") };
                            self.nets.name_weak(n, depth, o, label);
                            ci_nets.push(n);
                            all_lanes.push((n, Some((ci, pad_nums, false))));
                        }
                        self.apply_net_spec(pi.file, &pi.shape, &ci_nets, &pi.spec, (&format!("{home}.{first}"), &node.loc), false)?;
                    }
                    let shape = Shape::Array(cis.len(), Box::new(pi.shape));
                    return self.apply_subs_with_anchors(shape, all_lanes, &rest[1..], &owner, &node.loc, scope);
                }
                let nums = self.comps[cis[0]].part.lookup(first);
                if nums.is_empty() {
                    let p = &self.comps[cis[0]].part;
                    let ifs: Vec<&str> = p.ifaces.iter().map(|i| i.name.as_str()).collect();
                    let extra = if ifs.is_empty() { String::new() } else { format!("; interfaces: {}", ifs.join(", ")) };
                    return Err(Error::at(
                        &node.loc,
                        format!("`{}` ({}) has no pin `{first}`; pins: {}{extra}", node.base, p.name, p.pin_names()),
                    ));
                }
                if let Some(Sub::Field(second)) = rest.get(1)
                    && second.text == "pins"
                {
                    let mut all_pads = Vec::with_capacity(cis.len() * nums.len());
                    for &ci in &cis {
                        let (depth, home) = self.comps[ci].home.clone();
                        for num in &nums {
                            let n = self.pin_net(ci, num);
                            let o = self.tick();
                            self.nets.name_weak(n, depth, o, format!("{home}.{num}"));
                            all_pads.push((n, Some((ci, vec![num.clone()], true))));
                        }
                    }
                    let shape = Shape::Array(cis.len(), Box::new(Shape::Array(nums.len(), Box::new(Shape::Net))));
                    return self.apply_subs_with_anchors(shape, all_pads, &rest[2..], &format!("{owner}.pins"), &node.loc, scope);
                }
                let mut pin_lanes = Vec::with_capacity(cis.len());
                for &ci in &cis {
                    let ci_nums = self.comps[ci].part.lookup(first);
                    let n = self.pin_conn(ci, first).expect("nums checked non-empty");
                    let (depth, home) = self.comps[ci].home.clone();
                    let o = self.tick();
                    self.nets.name_weak(n, depth, o, format!("{home}.{first}"));
                    pin_lanes.push((n, Some((ci, ci_nums, false))));
                }
                let shape = Shape::Array(cis.len(), Box::new(Shape::Net));
                self.apply_subs_with_anchors(shape, pin_lanes, &rest[1..], &owner, &node.loc, scope)
            }
            Some(Bind::Mod(_, m, ports)) => {
                let Some(Sub::Field(first)) = subs.first() else {
                    return Err(Error::at(&node.loc, format!("`{}` is a `{m}` module: name the port", node.base)));
                };
                let Some(port_bind) = ports.get(first.as_str()) else {
                    return Err(Error::at(&first.loc, format!("module `{m}` has no port `{first}`")));
                };
                let owner = format!("{}.{first}", node.base);
                match port_bind {
                    Bind::Net(n) => self.apply_subs(Shape::Net, vec![*n], &subs[1..], &owner, &node.loc, scope),
                    Bind::Bundle(shape, nets) => self.apply_subs(shape.clone(), nets.clone(), &subs[1..], &owner, &node.loc, scope),
                    _ => unreachable!(),
                }
            }
            Some(Bind::ModArray(_, m, mut insts)) => {
                let mut rest = subs;
                if let Some(Sub::Index { keep_outer: false, items, loc }) = rest.first() {
                    if let [SliceItem::Single(idx_expr)] = items.as_slice() {
                        let i = self.eval_index(idx_expr, insts.len(), scope)?;
                        let ports = &insts[i];
                        let Some(Sub::Field(first)) = rest.get(1) else {
                            return Err(Error::at(&node.loc, format!("`{}[{i}]` is a `{m}` module: name the port", node.base)));
                        };
                        let Some(port_bind) = ports.get(first.as_str()) else {
                            return Err(Error::at(&first.loc, format!("module `{m}` has no port `{first}`")));
                        };
                        let owner = format!("{}[{i}].{first}", node.base);
                        return match port_bind {
                            Bind::Net(n) => self.apply_subs(Shape::Net, vec![*n], &rest[2..], &owner, &node.loc, scope),
                            Bind::Bundle(shape, nets) => self.apply_subs(shape.clone(), nets.clone(), &rest[2..], &owner, &node.loc, scope),
                            _ => unreachable!(),
                        };
                    }
                    let idxs = self.eval_slice_indices(items, insts.len(), loc, scope)?;
                    insts = idxs.into_iter().map(|i| insts[i].clone()).collect();
                    rest = &rest[1..];
                }
                let Some(Sub::Field(first)) = rest.first() else {
                    return Err(Error::at(&node.loc, format!("`{}` is a `{m}` module array: name a port", node.base)));
                };
                let mut all_nets = Vec::new();
                let mut elem_shape = None;
                for ports in &insts {
                    let Some(port_bind) = ports.get(first.as_str()) else {
                        return Err(Error::at(&first.loc, format!("module `{m}` has no port `{first}`")));
                    };
                    match port_bind {
                        Bind::Net(n) => {
                            elem_shape = Some(Shape::Net);
                            all_nets.push(*n);
                        }
                        Bind::Bundle(sh, ns) => {
                            elem_shape = Some(sh.clone());
                            all_nets.extend_from_slice(ns);
                        }
                        _ => unreachable!(),
                    }
                }
                let owner = format!("{}.{first}", node.base);
                let shape = Shape::Array(insts.len(), Box::new(elem_shape.unwrap()));
                self.apply_subs(shape, all_nets, &rest[1..], &owner, &node.loc, scope)
            }
            Some(Bind::Val(_)) => Err(Error::at(&node.loc, format!("`{}` is a `const` value, not a net or component", node.base))),
            None if subs.is_empty() => {
                // implicit net: a new name used as a node
                let id = self.nets.new_net();
                let o = self.tick();
                self.nets.name(id, scope.depth, o, format!("{}{}", scope.prefix, node.base));
                self.nets.implicit_loc[id] = Some((node.base.to_string(), node.loc.clone()));
                self.label(scope.id, 1, id, node.base.to_string());
                scope.binds.insert(node.base.to_string(), Bind::Net(id));
                Ok((Conn::Net(id), vec![None]))
            }
            None => Err(Error::at(&node.loc, format!("`{}` is not defined", node.base))),
        }
    }

    fn tuple_with_anchors(&mut self, nodes: &[Node], scope: &mut Scope) -> Result<(Conn, Vec<PinAnchor>)> {
        let mut nets = Vec::new();
        let mut anchors = Vec::new();
        for n in nodes {
            let (c, a) = self.node_with_anchors(n, scope)?;
            match c {
                Conn::Net(id) => nets.push(id),
                Conn::Bundle(_, sub_nets) => nets.extend(sub_nets),
            }
            anchors.extend(a);
        }
        Ok((Conn::Bundle(Shape::Tuple(nets.len()), nets), anchors))
    }

    fn pre_elem<'c>(&mut self, e: &'c Elem, scope: &mut Scope) -> Result<R<'c>> {
        Ok(match e {
            Elem::Node(n) => {
                let (c, a) = self.node_with_anchors(n, scope)?;
                R::Conn(c, a, n.loc.clone())
            }
            Elem::Tuple(ns, l) => {
                let (c, a) = self.tuple_with_anchors(ns, scope)?;
                R::Conn(c, a, l.clone())
            }
            Elem::Call(name, call) => {
                if self.is_layout_builtin(scope.file, call) {
                    return Err(Error::at(&call.loc, format!("layout directive `{}` must be a standalone statement", show(&call.callee))));
                }
                let (_, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                if !matches!(kind, Kind::Part | Kind::Module) {
                    let art = if kind == Kind::Interface { "an" } else { "a" };
                    return Err(Error::at(
                        &call.loc,
                        format!("`{}` is {art} {}, not a two-terminal part or module", show(&call.callee), kind_name(kind)),
                    ));
                }
                R::Call(name.as_ref().map(|n| n.to_string()), call)
            }
            Elem::Branch(ch) => R::Branch(self.pre(&ch.elems, scope)?, ch.loc.clone()),
            Elem::Repeat(count_expr, inner_elem, l) => {
                let inner_r = self.pre_elem(inner_elem, scope)?;
                let raw_n = self.eval_int(count_expr, scope)?;
                let min = if inner_r.is_branch() { 0 } else { 1 };
                if raw_n < min {
                    return Err(Error::at(count_expr.loc(), format!("repeat count must be at least {min}, got {raw_n}")));
                }
                if raw_n as usize > MAX_ARRAY_LEN {
                    return Err(Error::at(count_expr.loc(), format!("repeat count {raw_n} exceeds maximum ({MAX_ARRAY_LEN})")));
                }
                R::Repeat(raw_n as usize, Box::new(inner_r), l.clone())
            }
        })
    }

    /// Resolves every node of a chain once, before any copy is emitted.
    fn pre<'c>(&mut self, elems: &'c [Elem], scope: &mut Scope) -> Result<Vec<R<'c>>> {
        let mut out = Vec::with_capacity(elems.len());
        for e in elems {
            out.push(self.pre_elem(e, scope)?);
        }
        if let Some(call) = out.last().and_then(R::call_head)
            && (out.len() > 1 || matches!(elems.first(), Some(Elem::Call(..) | Elem::Repeat(..))))
        {
            return Err(Error::at(&call.loc, format!("the chain ends on `{}`: its second end is left unconnected", show(&call.callee))));
        }
        Ok(out)
    }

    /// How many copies of the chain: 1, or the flattened width of its bundles.
    fn width(&self, tree: &[R]) -> Result<usize> {
        fn walk(t: &[R], out: &mut Vec<(Shape, usize, Loc)>) {
            for r in t {
                match r {
                    R::Conn(Conn::Bundle(shape, nets), _, l) => out.push((shape.clone(), nets.len(), l.clone())),
                    R::Branch(b, _) => walk(b, out),
                    R::Repeat(_, inner, _) => walk(std::slice::from_ref(inner), out),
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
                    R::Conn(c, _, l) => {
                        if let Some(p) = cur {
                            let one_is_bundle = matches!(p, Conn::Bundle(..)) != matches!(c, Conn::Bundle(..));
                            if one_is_bundle {
                                return Err(Error::at(
                                    l,
                                    "cannot join a single net directly to a bundle: use a part or select a signal (or `.join` to tie an array together)",
                                ));
                            }
                        }
                        cur = Some(c);
                    }
                    R::Call(..) => cur = None,
                    R::Branch(b, _) => direct(b, cur)?,
                    R::Repeat(_, inner, _) => {
                        if inner.is_branch() {
                            direct(std::slice::from_ref(inner), cur)?;
                        } else {
                            cur = None;
                        }
                    }
                }
            }
            Ok(())
        }
        direct(tree, None)?;
        let mut bs = Vec::new();
        walk(tree, &mut bs);
        let Some((mut acc_shape, w, _)) = bs.first().cloned() else { return Ok(1) };
        for (sh, n, l) in &bs[1..] {
            if *n != w && (matches!(acc_shape, Shape::Tuple(_)) || matches!(sh, Shape::Tuple(_))) {
                return Err(Error::at(l, format!("bundles of different widths: {w} and {n}")));
            }
            match self.shapes_compatible(&acc_shape, sh) {
                Ok(merged) => acc_shape = merged,
                Err(msg) => return Err(Error::at(l, msg)),
            }
            if *n != w {
                return Err(Error::at(l, format!("bundles of different widths: {w} and {n}")));
            }
        }
        Ok(w)
    }

    fn module_chain_end_shape(&self, id: &DefId, call: &Call) -> Result<(usize, usize, Shape)> {
        let def = self.defs.modules[id];
        let Some(ends_spec) = call.ends.as_deref().or(def.ends.as_deref()) else {
            return Err(Error::at(
                &call.loc,
                format!(
                    "module `{}` has no `ends(...)`: declare `module {}(...) ends(a, b)` or name two ports `{}(...)[a, b]`",
                    def.name,
                    def.name,
                    show(&call.callee)
                ),
            ));
        };
        let find_port = |n: &Name| -> Result<usize> {
            def.ports.iter().position(|p| p.name == *n).ok_or_else(|| Error::at(&n.loc, format!("module `{}` has no port `{n}`", def.name)))
        };
        let li = find_port(&ends_spec.left)?;
        let ri = find_port(&ends_spec.right)?;
        if li == ri {
            return Err(Error::at(&ends_spec.loc, format!("both ends of `{}` are port `{}`", show(&call.callee), ends_spec.left)));
        }
        let mut const_scope = Scope::new(0, id.0, String::new(), 0);
        for pd in &def.ports {
            if let PortKind::Const { default: Some(d) } = &pd.kind {
                const_scope.binds.insert(pd.name.to_string(), Bind::Val(d.clone()));
            }
        }
        let port_shape = |idx: usize, eloc: &Loc| -> Result<Shape> {
            let pd = &def.ports[idx];
            match &pd.kind {
                PortKind::Const { .. } => {
                    Err(Error::at(eloc, format!("`const` parameter `{}` cannot be an end of `{}`", pd.name, def.name)))
                }
                PortKind::Port { len, ty, ty_len, .. } => {
                    match self.resolve_port_spec(id.0, &pd.name, len.as_ref(), ty.as_ref(), ty_len.as_ref(), Some(&const_scope))? {
                        Ok(sh) => Ok(sh),
                        Err(_) => Err(Error::at(eloc, format!("component port `{}` cannot be an end of `{}`", pd.name, def.name))),
                    }
                }
            }
        };
        let lsh = port_shape(li, &ends_spec.left.loc)?;
        let rsh = port_shape(ri, &ends_spec.right.loc)?;
        if lsh != rsh {
            return Err(Error::at(
                &ends_spec.loc,
                format!(
                    "ends `{}` (`{}`) and `{}` (`{}`) of `{}` must have the same type",
                    def.ports[li].name,
                    self.defs.shape_name(&lsh),
                    def.ports[ri].name,
                    self.defs.shape_name(&rsh),
                    def.name
                ),
            ));
        }
        Ok((li, ri, lsh))
    }

    fn tree_has_bundle_module(&self, tree: &[R], scope: &Scope) -> Result<bool> {
        for r in tree {
            match r {
                R::Call(_, call) => {
                    let (id, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                    if kind == Kind::Module {
                        let (_, _, sh) = self.module_chain_end_shape(&id, call)?;
                        if self.defs.shape_stride(&sh) > 1 {
                            return Ok(true);
                        }
                    }
                }
                R::Branch(b, _) => {
                    if self.tree_has_bundle_module(b, scope)? {
                        return Ok(true);
                    }
                }
                R::Repeat(_, inner, _) => {
                    if self.tree_has_bundle_module(std::slice::from_ref(inner), scope)? {
                        return Ok(true);
                    }
                }
                R::Conn(..) => {}
            }
        }
        Ok(false)
    }

    #[allow(clippy::too_many_arguments)]
    fn call_module_chain_step(
        &mut self,
        id: &DefId,
        call: &Call,
        name: Option<&str>,
        (li, ri, lbind, rbind): (usize, usize, Bind, Bind),
        left_anchors: Vec<PinAnchor>,
        (c_idx, copies): (usize, usize),
        scope: &mut Scope,
    ) -> Result<Bind> {
        let def = self.defs.modules[id];
        let non_ends: Vec<usize> = (0..def.ports.len()).filter(|&i| i != li && i != ri).collect();
        let mut raw_args: Vec<Option<(&Value, &Loc)>> = vec![None; def.ports.len()];
        let mut pos = 0;
        for a in &call.args {
            let (idx, v, loc) = match a {
                Arg::Pos(v) => {
                    if pos >= non_ends.len() {
                        return Err(Error::at(
                            &call.loc,
                            format!(
                                "`{}` takes {} non-end argument(s) in a chain (its two ends are connected by `--`)",
                                def.name,
                                non_ends.len()
                            ),
                        ));
                    }
                    let idx = non_ends[pos];
                    pos += 1;
                    (idx, v, &call.loc)
                }
                Arg::Named(k, v, l) => match def.ports.iter().position(|p| p.name == *k) {
                    Some(i) if i == li || i == ri => {
                        return Err(Error::at(l, format!("port `{k}` of `{}` is connected by the chain (`ends`)", def.name)));
                    }
                    Some(i) => (i, v, l),
                    None => return Err(Error::at(l, format!("`{}` has no port `{k}`", def.name))),
                },
            };
            if raw_args[idx].replace((v, loc)).is_some() {
                return Err(Error::at(&call.loc, format!("port `{}` connected twice", def.ports[idx].name)));
            }
        }

        let mut ports: Vec<Option<Bind>> = vec![None; def.ports.len()];
        ports[li] = Some(lbind);
        ports[ri] = Some(rbind);
        let mut const_scope = Scope::new(0, id.0, String::new(), 0);
        for &i in &non_ends {
            let pd = &def.ports[i];
            if let PortKind::Const { default } = &pd.kind {
                let val = match raw_args[i] {
                    Some((Value::Array(vs, aloc), _)) if copies > 1 => {
                        if vs.len() != copies {
                            return Err(Error::at(aloc, format!("array argument has {} values, expected {copies}", vs.len())));
                        }
                        Some(self.eval_scalar_arg(&vs[c_idx], aloc, scope)?)
                    }
                    Some((v, vloc)) => Some(self.eval_scalar_arg(v, vloc, scope)?),
                    None => default.clone(),
                };
                if let Some(s) = val {
                    const_scope.binds.insert(pd.name.to_string(), Bind::Val(s.clone()));
                    ports[i] = Some(Bind::Val(s));
                }
            }
        }

        let missing: Vec<&str> =
            non_ends.iter().filter(|&&i| ports[i].is_none() && raw_args[i].is_none()).map(|&i| def.ports[i].name.as_str()).collect();
        if !missing.is_empty() {
            return Err(Error::at(&call.loc, format!("`{}`: unconnected ports: {}", def.name, missing.join(", "))));
        }

        for &i in &non_ends {
            if ports[i].is_some() {
                continue;
            }
            let pd = &def.ports[i];
            let pname = &pd.name;
            let PortKind::Port { len, ty, ty_len, .. } = &pd.kind else { unreachable!() };
            let (v, loc) = raw_args[i].unwrap();
            match self.resolve_port_spec(id.0, pname, len.as_ref(), ty.as_ref(), ty_len.as_ref(), Some(&const_scope))? {
                Err(pid) => match self.resolve_comp_arg(v, loc, pname, &pid, scope)? {
                    Ok(ci) => ports[i] = Some(Bind::Comp(ci)),
                    Err((cis, aloc)) if copies > 1 => {
                        if cis.len() != copies {
                            return Err(Error::at(&aloc, format!("component array has {} elements, expected {copies}", cis.len())));
                        }
                        ports[i] = Some(Bind::Comp(cis[c_idx]));
                    }
                    Err((_, aloc)) => return Err(Error::at(&aloc, format!("port `{pname}` takes a single component"))),
                },
                Ok(Shape::Net) => {
                    let conn = self.value_conn(v, loc, pname, "a single net", scope)?;
                    match conn {
                        Conn::Net(nid) => ports[i] = Some(Bind::Net(nid)),
                        Conn::Bundle(Shape::Array(n, inner), nets) if *inner == Shape::Net && copies > 1 => {
                            if n != copies {
                                return Err(Error::at(loc, format!("port `{pname}` array has {n} nets, expected {copies}")));
                            }
                            ports[i] = Some(Bind::Net(nets[c_idx]));
                        }
                        Conn::Bundle(sh, _) => {
                            return Err(Error::at(loc, format!("port `{pname}` is a single net, got `{}`", self.defs.shape_name(&sh))));
                        }
                    }
                }
                Ok(want_shape) => {
                    let want_width = self.defs.shape_stride(&want_shape);
                    let want_name = self.defs.shape_name(&want_shape);
                    let conn = self.value_conn(v, loc, pname, &format!("a `{want_name}`"), scope)?;
                    match conn {
                        Conn::Net(_) => return Err(Error::at(loc, format!("port `{pname}` is a `{want_name}`, got a single net"))),
                        Conn::Bundle(got_shape, nets) => {
                            if self.shapes_compatible(&want_shape, &got_shape).is_ok() {
                                ports[i] = Some(Bind::Bundle(want_shape, nets));
                            } else if let Shape::Array(n, inner_got) = &got_shape
                                && self.shapes_compatible(&want_shape, inner_got).is_ok()
                                && copies > 1
                            {
                                if *n != copies {
                                    return Err(Error::at(loc, format!("port `{pname}` array has {n} elements, expected {copies}")));
                                }
                                ports[i] = Some(Bind::Bundle(want_shape, nets[c_idx * want_width..(c_idx + 1) * want_width].to_vec()));
                            } else {
                                let got_name = self.defs.shape_name(&got_shape);
                                return Err(Error::at(loc, format!("port `{pname}` is a `{want_name}`, got a `{got_name}`")));
                            }
                        }
                    }
                }
            }
        }

        let ports: Vec<Bind> = ports.into_iter().map(Option::unwrap).collect();
        let (inst, si) = match name {
            Some(n) => (n.to_string(), Inst::Named(n.to_string())),
            None => {
                let c = scope.anon.entry(def.name.to_string()).or_insert(0);
                *c += 1;
                (
                    format!("{}#{}", def.name, c),
                    Inst::Anon(
                        def.name.to_string(),
                        ports
                            .iter()
                            .filter_map(|b| match b {
                                Bind::Net(n) => Some(Arg0::Net(*n)),
                                Bind::Bundle(_, nets) => nets.first().map(|n| Arg0::Net(*n)),
                                Bind::Comp(ci) => Some(Arg0::Comp(*ci)),
                                Bind::Val(v) => Some(Arg0::Val(v.clone())),
                                Bind::CompArray(..) | Bind::Mod(..) | Bind::ModArray(..) => None,
                            })
                            .collect(),
                    ),
                )
            }
        };
        let sid = self.new_scope(Some(scope.id), id.0, si);
        let mut sub = Scope::new(sid, id.0, format!("{}{inst}.", scope.prefix), scope.depth + 1);
        if left_anchors.iter().any(Option::is_some) {
            sub.port_anchors.insert(def.ports[li].name.to_string(), left_anchors);
        }
        self.instantiate(def, &mut sub, ports, Some(&call.loc))?;
        let port_map = def
            .ports
            .iter()
            .filter_map(|pd| match &sub.binds[pd.name.as_str()] {
                b @ (Bind::Net(_) | Bind::Bundle(..)) => Some((pd.name.to_string(), b.clone())),
                _ => None,
            })
            .collect();
        Ok(Bind::Mod(sid, def.name.to_string(), port_map))
    }

    fn connect_chain_conn(&mut self, prev: Option<&ChainHead>, new_net: usize, new_anchor: PinAnchor) -> ChainHead {
        if let Some(ch) = prev {
            self.nets.union(ch.net, new_net);
            if let (Some((p_ci, right_pad)), Some((t_ci, t_pads, from_pins))) = (&ch.pending_part, &new_anchor)
                && *p_ci != *t_ci
            {
                if *from_pins {
                    self.layout.from_pins_expansion.insert(*p_ci);
                }
                if let Some((mm, _)) = self.comps[*p_ci].pending_near.take() {
                    self.layout.proximity.push(layout::RawProximity {
                        comp: *p_ci,
                        comp_pads: vec![right_pad.clone()],
                        target: *t_ci,
                        target_pads: t_pads.clone(),
                        max_mm: mm,
                    });
                }
            }
        }
        ChainHead { net: new_net, pin_anchor: new_anchor, pending_part: None }
    }

    fn emit_part_step(
        &mut self,
        name: Option<&str>,
        call: &Call,
        left_in: Option<&ChainHead>,
        width: usize,
        scope: &mut Scope,
    ) -> Result<ChainHead> {
        if name.is_some() && width > 1 {
            return Err(Error::at(&call.loc, "a named part in a bundle chain would be created once per signal"));
        }
        let b = self.call(call, name.map(|n| (n, n)), scope)?;
        let Bind::Comp(ci) = b else { unreachable!() };
        if let Some(n) = name {
            if scope.binds.contains_key(n) {
                return Err(Error::at(&call.loc, format!("`{n}` is already defined in this module")));
            }
            scope.binds.insert(n.to_string(), Bind::Comp(ci));
        }
        let nums: Vec<String> = self.comps[ci].part.pins.iter().map(|p| p.number.clone()).collect();
        if nums.len() != 2 {
            return Err(Error::at(
                &call.loc,
                format!("`{}` has {} pins: a chain needs a two-terminal part", show(&call.callee), nums.len()),
            ));
        }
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
        if let Some(ch) = left_in {
            self.nets.union(ch.net, a);
            if let Some((t_ci, t_pads, from_pins)) = &ch.pin_anchor
                && *t_ci != ci
            {
                if *from_pins {
                    self.layout.from_pins_expansion.insert(ci);
                }
                if let Some((mm, _)) = self.comps[ci].pending_near.take() {
                    self.layout.proximity.push(layout::RawProximity {
                        comp: ci,
                        comp_pads: vec![ends.0],
                        target: *t_ci,
                        target_pads: t_pads.clone(),
                        max_mm: mm,
                    });
                }
            }
        }
        Ok(ChainHead { net: b, pin_anchor: Some((ci, vec![ends.1.clone()], false)), pending_part: Some((ci, ends.1)) })
    }

    fn emit_one(&mut self, r: &R<'_>, cur: &mut Option<ChainHead>, k: usize, width: usize, scope: &mut Scope) -> Result<()> {
        match r {
            R::Conn(c, anchors, _) => {
                let (id, anchor) = match c {
                    Conn::Net(n) => (*n, anchors[0].clone()),
                    Conn::Bundle(_, nets) => (nets[k], anchors[k].clone()),
                };
                *cur = Some(self.connect_chain_conn(cur.as_ref(), id, anchor));
            }
            R::Call(name, call) => {
                let (id, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                if kind == Kind::Module {
                    if name.is_some() && width > 1 {
                        return Err(Error::at(&call.loc, "a named module in a bundle chain would be created once per signal"));
                    }
                    let (li, ri, _) = self.module_chain_end_shape(&id, call)?;
                    let left_net = cur.as_ref().map_or_else(|| self.nets.new_net(), |ch| ch.net);
                    let left_anc = vec![cur.as_ref().and_then(|ch| ch.pin_anchor.clone())];
                    let right_net = self.nets.new_net();
                    let b = self.call_module_chain_step(
                        &id,
                        call,
                        name.as_deref(),
                        (li, ri, Bind::Net(left_net), Bind::Net(right_net)),
                        left_anc,
                        (k, width),
                        scope,
                    )?;
                    if let Some(n) = name {
                        if scope.binds.contains_key(n.as_str()) {
                            return Err(Error::at(&call.loc, format!("`{n}` is already defined in this module")));
                        }
                        scope.binds.insert(n.clone(), b);
                    }
                    *cur = Some(ChainHead { net: right_net, pin_anchor: None, pending_part: None });
                } else {
                    *cur = Some(self.emit_part_step(name.as_deref(), call, cur.as_ref(), width, scope)?);
                }
            }
            R::Branch(sub, l) => {
                if cur.is_none() {
                    return Err(Error::at(l, "a branch `[...]` must start from a node"));
                }
                self.emit(sub, cur.clone(), k, width, scope)?;
            }
            R::Repeat(count, inner, l) => {
                if inner.is_branch() && cur.is_none() {
                    return Err(Error::at(l, "a branch `[...]` must start from a node"));
                }
                for _ in 0..*count {
                    self.emit_one(inner, cur, k, width, scope)?;
                }
            }
        }
        Ok(())
    }

    fn emit_vec_one(&mut self, r: &R<'_>, cur: &mut Option<(bool, Vec<ChainHead>)>, width: usize, scope: &mut Scope) -> Result<()> {
        match r {
            R::Conn(c, anchors, loc) => match c {
                Conn::Net(id) => {
                    if let Some((is_bundle, _)) = cur
                        && *is_bundle
                    {
                        return Err(Error::at(
                            loc,
                            "cannot join a single net directly to a bundle: use a part or select a signal (or `.join` to tie an array together)",
                        ));
                    }
                    let mut next = Vec::with_capacity(width);
                    for k in 0..width {
                        let prev_k = cur.as_ref().map(|(_, v)| &v[k]);
                        next.push(self.connect_chain_conn(prev_k, *id, anchors[0].clone()));
                    }
                    *cur = Some((false, next));
                }
                Conn::Bundle(_, nets) => {
                    if let Some((is_bundle, _)) = cur
                        && !*is_bundle
                    {
                        return Err(Error::at(
                            loc,
                            "cannot join a single net directly to a bundle: use a part or select a signal (or `.join` to tie an array together)",
                        ));
                    }
                    let mut next = Vec::with_capacity(width);
                    for (k, &nid) in nets.iter().enumerate() {
                        let prev_k = cur.as_ref().map(|(_, v)| &v[k]);
                        next.push(self.connect_chain_conn(prev_k, nid, anchors[k].clone()));
                    }
                    *cur = Some((true, next));
                }
            },
            R::Call(name, call) => {
                let (id, kind) = self.defs.resolve(scope.file, &call.callee, &call.loc)?;
                let (prev_is_bundle, prev) = cur.clone().unwrap_or_else(|| {
                    (false, (0..width).map(|_| ChainHead { net: self.nets.new_net(), pin_anchor: None, pending_part: None }).collect())
                });
                if kind == Kind::Module {
                    let (li, ri, end_shape) = self.module_chain_end_shape(&id, call)?;
                    let stride = self.defs.shape_stride(&end_shape);
                    if stride > 1 {
                        if !prev_is_bundle {
                            return Err(Error::at(
                                &call.loc,
                                format!(
                                    "cannot connect a single net directly to bundle end `{}` of `{}`",
                                    self.defs.shape_name(&end_shape),
                                    show(&call.callee)
                                ),
                            ));
                        }
                        if !width.is_multiple_of(stride) {
                            return Err(Error::at(
                                &call.loc,
                                format!("chain width {width} is not divisible by `{}` end width {stride}", show(&call.callee)),
                            ));
                        }
                        let copies = width / stride;
                        if name.is_some() && copies > 1 {
                            return Err(Error::at(&call.loc, "a named module in a bundle chain would be created once per bundle"));
                        }
                        let mut next = Vec::with_capacity(width);
                        let mut rep_sids = Vec::with_capacity(copies);
                        for c_idx in 0..copies {
                            let left_slice = &prev[c_idx * stride..(c_idx + 1) * stride];
                            let left_nets: Vec<usize> = left_slice.iter().map(|ch| ch.net).collect();
                            let left_ancs: Vec<PinAnchor> = left_slice.iter().map(|ch| ch.pin_anchor.clone()).collect();
                            let right_nets: Vec<usize> = (0..stride).map(|_| self.nets.new_net()).collect();
                            for &rn in &right_nets {
                                next.push(ChainHead { net: rn, pin_anchor: None, pending_part: None });
                            }
                            let b = self.call_module_chain_step(
                                &id,
                                call,
                                name.as_deref(),
                                (li, ri, Bind::Bundle(end_shape.clone(), left_nets), Bind::Bundle(end_shape.clone(), right_nets)),
                                left_ancs,
                                (c_idx, copies),
                                scope,
                            )?;
                            if let Bind::Mod(sid, _, _) = &b {
                                rep_sids.push(*sid);
                            }
                            if let Some(n) = name {
                                if scope.binds.contains_key(n.as_str()) {
                                    return Err(Error::at(&call.loc, format!("`{n}` is already defined in this module")));
                                }
                                scope.binds.insert(n.clone(), b);
                            }
                        }
                        if rep_sids.len() >= 2 {
                            self.layout.replicate_scopes.push((self.defs.modules[&id].name.to_string(), rep_sids));
                        }
                        *cur = Some((true, next));
                        return Ok(());
                    }
                    if name.is_some() && width > 1 {
                        return Err(Error::at(&call.loc, "a named module in a bundle chain would be created once per signal"));
                    }
                    let mut next = Vec::with_capacity(width);
                    let mut rep_sids = Vec::with_capacity(width);
                    for (k, left_ch) in prev.iter().enumerate() {
                        let right_net = self.nets.new_net();
                        next.push(ChainHead { net: right_net, pin_anchor: None, pending_part: None });
                        let b = self.call_module_chain_step(
                            &id,
                            call,
                            name.as_deref(),
                            (li, ri, Bind::Net(left_ch.net), Bind::Net(right_net)),
                            vec![left_ch.pin_anchor.clone()],
                            (k, width),
                            scope,
                        )?;
                        if let Bind::Mod(sid, _, _) = &b {
                            rep_sids.push(*sid);
                        }
                        if let Some(n) = name {
                            if scope.binds.contains_key(n.as_str()) {
                                return Err(Error::at(&call.loc, format!("`{n}` is already defined in this module")));
                            }
                            scope.binds.insert(n.clone(), b);
                        }
                    }
                    if rep_sids.len() >= 2 {
                        self.layout.replicate_scopes.push((self.defs.modules[&id].name.to_string(), rep_sids));
                    }
                    *cur = Some((prev_is_bundle, next));
                } else {
                    let mut next = Vec::with_capacity(width);
                    for left_ch in &prev {
                        next.push(self.emit_part_step(name.as_deref(), call, Some(left_ch), width, scope)?);
                    }
                    *cur = Some((prev_is_bundle, next));
                }
            }
            R::Branch(sub, l) => {
                if cur.is_none() {
                    return Err(Error::at(l, "a branch `[...]` must start from a node"));
                }
                self.emit_vec(sub, cur.clone(), width, scope)?;
            }
            R::Repeat(count, inner, l) => {
                if inner.is_branch() && cur.is_none() {
                    return Err(Error::at(l, "a branch `[...]` must start from a node"));
                }
                for _ in 0..*count {
                    self.emit_vec_one(inner, cur, width, scope)?;
                }
            }
        }
        Ok(())
    }

    fn emit_vec(&mut self, tree: &[R], start: Option<(bool, Vec<ChainHead>)>, width: usize, scope: &mut Scope) -> Result<()> {
        let mut cur = start;
        for r in tree {
            self.emit_vec_one(r, &mut cur, width, scope)?;
        }
        Ok(())
    }

    /// Emits copy `k` of a chain: bundles contribute their k-th signal, single
    /// nets are shared by every copy, parts are instantiated once per copy.
    fn emit(&mut self, tree: &[R], start: Option<ChainHead>, k: usize, width: usize, scope: &mut Scope) -> Result<()> {
        let mut cur = start;
        for r in tree {
            self.emit_one(r, &mut cur, k, width, scope)?;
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
            if let Some((_, ref nloc)) = c.pending_near {
                errs.push(Error::at(
                    nloc,
                    format!(
                        "`near` distance on `{}` has no adjacent component pin in its chain; wire directly from a pin (`u.VDD -- {}(..., near = 2.5mm) -- gnd`) or name the target (`near = u`)",
                        c.part.name, c.part.name
                    ),
                ));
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
        let rail_map = match self.check_voltages(&roots, &members, &names, &refs, &single_roots) {
            Ok(m) => m,
            Err(mut e) => {
                let also = std::mem::take(&mut e.also);
                errs.push(e);
                errs.extend(also);
                HashMap::new()
            }
        };
        let layout_ir = match layout::build_layout_ir(&mut self, &roots, &members, &names, &refs, &rail_map) {
            Ok(ir) => ir,
            Err(mut e) => {
                let also = std::mem::take(&mut e.also);
                errs.push(e);
                errs.extend(also);
                layout::LayoutIr::default()
            }
        };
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
            let mut file_chain = Vec::new();
            let mut cur = Some(c.scope);
            while let Some(sid) = cur {
                let fi = self.scopes[sid].file;
                if file_chain.last() != Some(&fi) {
                    file_chain.push(fi);
                }
                cur = self.scopes[sid].parent;
            }
            file_chain.reverse();
            let prefix = c.part.field("prefix").filter(|p| !p.is_empty()).unwrap_or_else(|| split_ref(&refs[i]).0).to_string();
            comps.push(OutComp {
                ref_: refs[i].clone(),
                prefix,
                path: keys[i].clone(),
                part: c.part.name.clone(),
                part_id: c.part.lineage.last().cloned().unwrap_or_default(),
                lineage: c.part.lineage.clone(),
                bom_fields: Vec::new(),
                fitted: c.part.fitted.unwrap_or(true),
                in_bom: c.part.in_bom.unwrap_or(true),
                source_fitted: c.part.fitted,
                source_in_bom: c.part.in_bom,
                near_exempt: c.near_exempt,
                from_pins: self.layout.from_pins_expansion.contains(&i),
                file_chain,
                lib_id: c.part.lib_id.clone(),
                fields: c.part.fields.iter().filter(|(k, v)| k != "prefix" && !v.is_empty()).cloned().collect(),
                symbol_pins: c.part.pins.iter().map(|p| (p.number.clone(), p.name.clone().unwrap_or_default(), p.dir.clone())).collect(),
                pins,
                nc: c.nc.iter().cloned().collect(),
                loc: c.loc.clone(),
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
        let mut net_voltages = BTreeMap::new();
        for (r, vr) in rail_map {
            if let Some(name) = names.get(&r) {
                net_voltages.insert(name.clone(), vr);
            }
        }
        Ok(Design {
            top: top.to_string(),
            ports,
            comps,
            nets,
            net_voltages,
            layout: layout_ir,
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

    #[test]
    fn module_const_parameters_and_defaults() {
        let d = run(r#"
module Divider(top, mid, gnd, const r_top, const r_bot = 10k) {
  top -- R(r_top) -- mid -- R(r_bot) -- gnd;
}
module Scaled(a, b, const k) {
  a -- R(2 * k + 1) -- b;
}
module Root(VIN, A, B, GND) {
  Divider(VIN, A, GND, 33k);
  Divider(VIN, B, GND, r_top = 100k, r_bot = "49.9k 0.1%");
  Scaled(A, B, 5);
}
"#)
        .unwrap();
        let vals: Vec<&str> = d.comps.iter().map(|c| c.field("value").unwrap_or("")).collect();
        assert_eq!(vals, ["33k", "10k", "100k", "49.9k 0.1%", "11"]);
        // Distinct const values disambiguate anonymous module lock paths without `#n`
        assert!(d.comps[0].path.contains("33k"), "got path: {}", d.comps[0].path);
        assert!(d.comps[2].path.contains("100k"), "got path: {}", d.comps[2].path);

        // Missing required const parameter, const used as net, net used as const
        assert!(err("module M(a, b, const r) { a -- R(r) -- b; } module Root(A, B) { M(A, B); }").contains("unconnected ports: r"));
        assert!(err("module M(a, const r) { a -- R(1k) -- r; } module Root(A) { M(A, 1k); }").contains("is a `const` value"));
        assert!(err("module M(a, b) { a -- R(b) -- b; } module Root(A, B) { M(A, B); }").contains("is not a `const` value"));
    }

    #[test]
    fn arrays_nested_interfaces_slicing_and_pins() {
        let d = run(r#"
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }
interface DiffPair { p; n; }
interface LaneGroup {
  dq[4] : Io;
  dqs[2] : DiffPair;
}
part Transceiver = kicad "Lib:Tx" {
  prefix = "U";
  pins 1, 2, 3, 4, 5, 6, 7, 8 : Io;
  pin VCC = 9, 10, 11 : PowerIn;
  pin GND = 12 : PowerIn;
  iface lane: LaneGroup = (
    dq = (1, 2, 3, 4),
    dqs = ((p = 5, n = 6), (n = 8, p = 7)),
  );
}
part Pack4 = kicad "Lib:Pack4" {
  prefix = "RN";
  pins 1, 2, 3, 4, 5, 6, 7, 8 : Passive;
  iface a[4] = (1, 2, 3, 4);
  iface b[4] = (8, 7, 6, 5);
}
module PullArray(lines[n], rail, const n, const r = 4.7k) {
  lines -- R(r) -- rail;
}
module PairTerm(ck: DiffPair[2]) {
  ck[0].p -- R(100) -- ck[0].n;
  ck[1].p -- R(100) -- ck[1].n;
}
module Root(VCC, GND, OUT[4], CK[2]: DiffPair) {
  u = Transceiver();
  u.VCC ~ VCC;
  u.GND ~ GND;
  // Physical-pad expansion: 3 pads on VCC -> 3 decoupling capacitors
  u.VCC.pins -- C(100nF) -- GND;

  net mid[4];
  rn = Pack4();
  // Gather + slice + series pack
  u.lane.dq[0, 2, 1, 3] ~ rn.a;
  rn.b[0..2] ~ mid[0..=1];
  rn.b[2..4] ~ mid[2..4];
  PullArray(mid, VCC, n = 4);
  mid ~ OUT;

  // Nested interface array -> module expecting DiffPair[2]
  PairTerm(u.lane.dqs);
  u.lane.dqs ~ CK;
}
"#)
        .unwrap();

        // 1 Transceiver + 3 C(100nF) + 1 Pack4 + 4 R(4.7k) + 2 R(100) = 11 components
        assert_eq!(d.comps.len(), 11);
        let cap_count = d.comps.iter().filter(|c| c.part == "C").count();
        assert_eq!(cap_count, 3);
        let pull_count = d.comps.iter().filter(|c| c.field("value") == Some("4.7k")).count();
        assert_eq!(pull_count, 4);

        // Top-level array & nested-iface port names
        let net_names: BTreeSet<&str> = d.nets.iter().map(|(name, _)| name.as_str()).collect();
        for expected in ["OUT_0", "OUT_1", "OUT_2", "OUT_3", "CK_0_p", "CK_0_n", "CK_1_p", "CK_1_n"] {
            assert!(net_names.contains(expected), "missing net {expected} in {net_names:?}");
        }

        // Gather permutation check: u.1->rn.1->rn.8->OUT_0, u.3->rn.2->rn.7->OUT_1, u.2->rn.3->rn.6->OUT_2
        let u_ref = &d.comps[0].ref_;
        let rn_ref = &d.comps.iter().find(|c| c.part == "Pack4").unwrap().ref_;
        let net_of_pin = |ref_: &str, pin: &str| -> &str {
            d.nets.iter().find(|(_, pins)| pins.iter().any(|(r, p)| r == ref_ && p == pin)).map(|(name, _)| name.as_str()).unwrap()
        };
        assert_eq!(net_of_pin(rn_ref, "8"), "OUT_0");
        assert_eq!(net_of_pin(rn_ref, "7"), "OUT_1");
        assert_eq!(net_of_pin(rn_ref, "6"), "OUT_2");
        assert_eq!(net_of_pin(rn_ref, "5"), "OUT_3");
        // u.3 was gathered into slot 1 -> connected to rn.2
        assert_eq!(net_of_pin(u_ref, "3"), net_of_pin(rn_ref, "2"));
        assert_eq!(net_of_pin(u_ref, "2"), net_of_pin(rn_ref, "3"));

        // Circular interface rejection
        assert!(err("interface A { b: B; } interface B { a: A; } module Root() {}").contains("circular interface"));
        // Out-of-bounds index and slice
        assert!(err("module Root(A[4]) { A[4] -- R(1k) -- A[0]; }").contains("out of bounds"));
        assert!(err("module Root(A[4]) { A[2..5] -- R(1k) -- A[0..3]; }").contains("out of bounds"));
        assert!(err("module Root(A[4]) { A[2..2] -- R(1k) -- A[0]; }").contains("empty slice"));
        // Distinct 2-signal interfaces remain incompatible
        assert!(
            err("interface I2c { sda; scl; } interface Dp { p; n; } module Root(a: I2c, b: Dp) { a ~ b; }")
                .contains("different interfaces")
        );
    }

    #[test]
    fn vectorial_projections_chunks_comp_arrays_and_module_broadcast() {
        let d = run(r#"
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }
part L = kicad "Device:L" { prefix = "L"; pins 1, 2 : Passive; }
part Hole = kicad "Mechanical:MountingHole_Pad" { prefix = "H"; pin 1 = 1 : Passive; }
part Ws = kicad "Lib:Ws" {
  prefix = "D";
  pin VDD = 1 : PowerIn;
  pin GND = 2 : PowerIn;
  pin FDIN = 3 : In;
  pin DI = 4 : In;
  pin DO = 5 : Out;
}
part Pack4 = kicad "Lib:Pack4" {
  prefix = "RN";
  pins 1, 2, 3, 4, 5, 6, 7, 8 : Passive;
  iface a[4] = (2, 1, 4, 3);
  iface b[4] = (7, 8, 5, 6);
}
interface DiffPair { p; n; }
part Mcu = kicad "Lib:Mcu" {
  prefix = "U";
  pin VDD33 = 1, 2, 3 : PowerIn;
  pin VDDIO = 4, 5 : PowerIn;
  pin VDD33A = 6 : PowerIn;
  pin GND = 7 : PowerIn;
  pins 8, 9, 10, 11 : Io;
  iface ck[2]: DiffPair = ((8, 9), (10, 11));
}
module DecoupleBank(rail, gnd, const n) {
  rail -- n * [C(100nF) -- gnd];
}
module DqPack(fpga_side[4], dimm_side[4]) {
  rn = Pack4(15R);
  rn.a ~ fpga_side;
  rn.b ~ dimm_side;
}
module Buck(vin, vout, gnd, const r_bot) {
  vin -- R(100k) -- vout -- R(r_bot) -- gnd;
}
module GroundedHole(gnd) {
  h = Hole();
  h.1 ~ gnd;
}
module Root(VIN, VOUT, V1, V2, V3V3, GND, DIN, FP_DQ[16], DM_DQ[16]) {
  // 4 parallel input caps + 2 series inductors + 0 optional caps
  VIN -- 4 * [C(10uF) -- GND] -- 2 * L(1uH) -- VOUT;
  DecoupleBank(VOUT, GND, 0);

  // Physical-pad tuple splat across multiple pin groups (3 + 2 + 1 = 6 caps)
  u = Mcu();
  u.GND ~ GND;
  V3V3 ~ u.VDD33 ~ u.VDDIO ~ u.VDD33A;
  (u.VDD33.pins, u.VDDIO.pins, u.VDD33A.pins) -- C(100nF) -- GND;

  // Field projection over array of sub-interfaces: `u.ck.p` and `u.ck.n`
  u.ck.p -- R(100) -- u.ck.n;

  // `.chunks(8)[.., ...]` + vectorized module call (2 * 2 = 4 Pack4 arrays)
  DqPack(FP_DQ.chunks(8)[.., 0, 1, 4, 5], DM_DQ.chunks(8)[.., 0, 1, 4, 5]);
  DqPack(FP_DQ.chunks(8)[.., 2, 3, 6, 7], DM_DQ.chunks(8)[.., 2, 3, 6, 7]);

  // Vectorized module call with `[...]` array arguments on nets and `const`
  Buck(V3V3, [V1, V2], GND, r_bot = [120k, 49.9k]);

  // Component array + `.join` + slice boundary wiring (3-stage WS2816A chain)
  net d[2];
  led[3] = Ws();
  V3V3 ~ led.VDD.join;
  GND  ~ led.GND.join;
  (GND, DIN, d[0]) ~ led.FDIN;
  (DIN, d) ~ led.DI;
  led[0..2].DO ~ d;
  nc led[2].DO;

  // Standalone module repeat multiplier: 3 mounting holes
  3 * GroundedHole(GND);
}
"#)
        .unwrap();

        let count_part = |name: &str, val: Option<&str>| {
            d.comps.iter().filter(|c| c.part == name && val.is_none_or(|v| c.field("value") == Some(v))).count()
        };
        assert_eq!(count_part("C", Some("10uF")), 4);
        assert_eq!(count_part("L", Some("1uH")), 2);
        assert_eq!(count_part("C", Some("100nF")), 6);
        assert_eq!(count_part("R", Some("100")), 2);
        assert_eq!(count_part("Pack4", Some("15R")), 4);
        assert_eq!(count_part("R", Some("120k")), 1);
        assert_eq!(count_part("R", Some("49.9k")), 1);
        assert_eq!(count_part("Ws", None), 3);
        assert_eq!(count_part("Hole", None), 3);

        // Component array elements get distinct stable bracketed lock paths
        let paths: BTreeSet<&str> = d.comps.iter().map(|c| c.path.as_str()).collect();
        for expected in ["led[0]", "led[1]", "led[2]"] {
            assert!(paths.contains(expected), "missing lock path {expected} in {paths:?}");
        }
        assert_eq!(paths.len(), d.comps.len());

        // Error checks: indivisible chunks, mismatched vectorized arg lengths, `.join` on interfaces
        assert!(err("module Root(A[6]) { A.chunks(4)[.., 0] -- R(1k) -- A[0..1]; }").contains("not divisible by 4"));
        assert!(
            err("module M(a, b) { a -- R(1k) -- b; } module Root(A[2], B[3]) { M(A, B); }")
                .contains("vectorized arguments to `M` have different lengths: 2 (`a`) and 3 (`b`)")
        );
        assert!(err("interface Dp { p; n; } module Root(ck[2]: Dp, G) { ck.join -- R(1k) -- G; }").contains("cannot `.join`"));
        assert!(err("module Root(A, B) { A -- 0 * R(1k) -- B; }").contains("repeat count must be at least 1"));
    }

    #[test]
    fn aliases_dirs_nc_on_interfaces_and_export_net_names() {
        let d = run(r#"
interface DiffPair { p; n; }
part RawChip = kicad "Lib:RawChip" {
  prefix = "U";
  pin "PA5/ADC5/DAC2" = 1 : Unspecified;
  pin PG = 2 : Unspecified;
  pin "TX1+" = 3 : Unspecified;
  pin "TX1-" = 4 : Unspecified;
  pins 5, 6, 7, 8 : Unspecified;
  alias PA5, ADC5, DAC2 = "PA5/ADC5/DAC2";
}
part MyChip = RawChip {
  alias vsense = PA5 : In;
  dir PG : Od;
  iface tx1 : DiffPair = ("TX1+", "TX1-");
  iface cb[4] = (5, 6, 7, 8);
}
module Root() {
  net v3v3 "+3.3V", gnd "GND_PWR";
  u = MyChip();
  v3v3 -- R(10k, tol = "0.1%") -- u.vsense -- R(10k, fitted = false) -- gnd;
  v3v3 -- R(100k) -- u.PG;
  nc u.tx1, u.cb[0..2], u.cb[2..4];
}
"#)
        .unwrap();

        let net_names: BTreeSet<&str> = d.nets.iter().map(|(n, _)| n.as_str()).collect();
        assert!(net_names.contains("+3.3V"), "missing +3.3V in {net_names:?}");
        assert!(net_names.contains("GND_PWR"), "missing GND_PWR in {net_names:?}");

        let chip = d.comps.iter().find(|c| c.part == "MyChip").unwrap();
        let nc_set: BTreeSet<&str> = chip.nc.iter().map(String::as_str).collect();
        assert_eq!(nc_set, BTreeSet::from(["3", "4", "5", "6", "7", "8"]));

        // `dir PG : Od` enforces ERC: driving `u.PG` with a push-pull `PowerOut` (`Reg.VOUT`) must fail!
        let fighting = err(r#"
part Raw = kicad "Lib:Raw" { prefix = "U"; pin PG = 1 : Unspecified; }
part Refined = Raw { dir PG : Od; }
module Root(VIN, GND) {
  r = Reg(); r.VIN ~ VIN; r.GND ~ GND;
  u = Refined(); u.PG ~ r.VOUT;
}
"#);
        assert!(fighting.contains("several outputs driving it"), "got: {fighting}");

        // Duplicate export net names in the same module are rejected
        assert!(err("module Root() { net a \"+3V3\", b \"+3V3\"; }").contains("declared twice"));
    }

    #[test]
    fn two_terminal_modules_in_chains_and_interface_exports() {
        let d = run(r#"
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }
part L = kicad "Device:L" { prefix = "L"; pins 1, 2 : Passive; }
interface DiffPair { p; n; }
interface PowerRails {
  v3v3 "+3.3V";
  v1v5 "1V5";
}

module PiFilter(a, b, gnd, const l = 1uH, const c = 1uF) ends(a, b) {
  a -- [C(c) -- gnd] -- L(l) -- [C(c) -- gnd] -- b;
}

module AcCouple(a, b, const c = 100nF) ends(a, b) {
  a -- C(c) -- b;
}

module DiffTerm(a: DiffPair, b: DiffPair) ends(a, b) {
  a -- R(33R) -- b;
  b.p -- R(100R) -- b.n;
}

module Root(TX_IN[2]: DiffPair, TX_OUT[2]: DiffPair, GND) {
  net rails : PowerRails;
  rails.v3v3 -- 2 * PiFilter(GND, l = 2.2uH) -- rails.v1v5;
  TX_IN -- DiffTerm() -- AcCouple() -- TX_OUT;
}
"#)
        .unwrap();

        let net_names: BTreeSet<&str> = d.nets.iter().map(|(n, _)| n.as_str()).collect();
        assert!(net_names.contains("+3.3V") && net_names.contains("1V5"), "got: {net_names:?}");

        let count = |part: &str, val: &str| d.comps.iter().filter(|c| c.part == part && c.field("value") == Some(val)).count();
        assert_eq!(count("L", "2.2uH"), 2);
        assert_eq!(count("C", "1uF"), 4);
        assert_eq!(count("R", "33R"), 4);
        assert_eq!(count("R", "100R"), 2);
        assert_eq!(count("C", "100nF"), 4);

        // Reject scalar net directly into bundle-ended module
        assert!(
            err(r#"
interface DiffPair { p; n; }
module D(a: DiffPair, b: DiffPair) ends(a, b) { a -- R(10R) -- b; }
module Root(V, OUT: DiffPair) { V -- D() -- OUT; }
"#)
            .contains("cannot connect a single net directly to bundle end")
        );
        // Reject module without `ends` placed in chain without `[a, b]`
        assert!(err("module M(a, b) { a -- R(1k) -- b; } module Root(A, B) { A -- M() -- B; }").contains("has no `ends(...)`"));
    }

    #[test]
    fn voltage_rails_ports_pins_and_supply_domains_erc() {
        use crate::ast::parse_volts;
        assert_eq!(parse_volts("0V"), Some(0.0));
        assert_eq!(parse_volts("3.3V"), Some(3.3));
        assert_eq!(parse_volts("3V3"), Some(3.3));
        assert_eq!(parse_volts("750mV"), Some(0.75));
        assert_eq!(parse_volts("-12V"), Some(-12.0));
        assert_eq!(parse_volts("1.2kV"), Some(1200.0));
        assert_eq!(parse_volts("100nF"), None);
        assert_eq!(parse_volts("50"), None);

        // Valid multi-domain board: 1.8V UHSIF domain + 3.3V UART domain + 0V/3.3V CMOS straps
        let ok_src = r#"
interface PowerRails {
  v3v3 "+3.3V" @ 3.3V;
  v1v8 "1V8"   @ 1.8V;
}
part Buck1A = kicad "Lib:Buck" {
  prefix = "U";
  pin VIN = 1 @ 2.5V..5.5V : PowerIn;
  pin VOUT = 2 : PowerOut;
  pin GND = 3 @ 0V : PowerIn;
}
part Chip = kicad "Lib:Chip" {
  prefix = "U";
  pin VDD33 = 1 : PowerIn;
  pin VIO18 = 2 : PowerIn;
  pin GND   = 3 @ 0V : PowerIn;
  pin D0    = 4 : Io;
  pin TX    = 5 : Out;
  pin RX    = 6 : In;
  pin STRAP = 7 : In;
  pin LOW18 = 8 : In;
  domain VIO18 : D0, LOW18;
  domain VDD33 : TX, RX, STRAP;
}
module SubBuck(vin @ 2.5V..5.5V, vout, gnd @ 0V) {
  b = Buck1A();
  b.VIN ~ vin; b.VOUT ~ vout; b.GND ~ gnd;
}
module Root() {
  net GND @ 0V;
  net rails : PowerRails;
  rails.v3v3 -- R(10k) -- GND;
  SubBuck(rails.v3v3, rails.v1v8, GND);
  a = Chip(); b = Chip();
  rails.v3v3 ~ a.VDD33 ~ b.VDD33;
  rails.v1v8 ~ a.VIO18 ~ b.VIO18;
  GND ~ a.GND ~ b.GND ~ a.LOW18 ~ b.LOW18;
  a.D0 ~ b.D0;
  a.TX ~ b.RX; b.TX ~ a.RX;
  a.STRAP ~ GND;
  b.STRAP ~ rails.v3v3;
}
"#;
        let d = run(ok_src).unwrap();
        assert_eq!(d.net_voltages.get("+3.3V").map(|v| v.min), Some(3.3));
        assert_eq!(d.net_voltages.get("1V8").map(|v| v.min), Some(1.8));
        assert_eq!(d.net_voltages.get("GND").map(|v| v.min), Some(0.0));

        // 1. Shorted conflicting rails
        assert!(err("module Root() { net a @ 3.3V, b @ 1.8V; a ~ b; }").contains("shorts conflicting voltages"));

        // 2. Submodule port `@` window exceeded
        let port_bad = r#"
module Buck(vin @ 2.5V..5.5V, gnd @ 0V) { vin -- R(10k) -- gnd; }
module Root() { net vsys @ 5V..9V, gnd @ 0V; Buck(vsys, gnd); }
"#;
        assert!(err(port_bad).contains("port `vin` of `Buck` allows `2.5V..5.5V`, but net vsys is `5V..9V`"));

        // 3. Explicit part pin `@` window exceeded
        let pin_bad = r#"
part Ldo = kicad "Lib:Ldo" { prefix = "U"; pin VIN = 1 @ 2.5V..5.5V : PowerIn; pin GND = 2 @ 0V : PowerIn; }
module Root() { net vsys @ 9V, gnd @ 0V; u = Ldo(); u.VIN ~ vsys; u.GND ~ gnd; }
"#;
        assert!(err(pin_bad).contains("allows `2.5V..5.5V`, but net vsys is `9V`"));

        // 4. Cross-chip I/O domain mismatch (3.3V driver into 1.8V bank)
        let dom_bad = r#"
part Mcu = kicad "Lib:M" {
  prefix = "U";
  pin VDD = 1 : PowerIn; pin IO = 2 : Out;
  domain VDD : IO;
}
part Fpga = kicad "Lib:F" {
  prefix = "U";
  pin VCCIO = 1 : PowerIn; pin IO = 2 : In;
  domain VCCIO : IO;
}
module Root() {
  net v3v3 @ 3.3V, v1v8 @ 1.8V;
  m = Mcu();  m.VDD ~ v3v3;
  f = Fpga(); f.VCCIO ~ v1v8;
  m.IO ~ f.IO;
}
"#;
        assert!(err(dom_bad).contains("connects incompatible voltage domains"));

        // 5. 5V-tolerant input override in a 3.3V domain accepts a 5V driver
        let ft_ok = r#"
part Driver5V = kicad "Lib:D" { prefix = "U"; pin VDD = 1 : PowerIn; pin TX = 2 : Out; domain VDD : TX; }
part Mcu3V3   = kicad "Lib:M" {
  prefix = "U";
  pin VDD = 1 : PowerIn; pin RX = 2 : In;
  dir RX @ 0V..5.5V;
  domain VDD : RX;
}
module Root() {
  net v5 @ 5V, v3v3 @ 3.3V, gnd @ 0V;
  v5 -- R(10k) -- gnd;
  v3v3 -- R(10k) -- gnd;
  d = Driver5V(); d.VDD ~ v5;
  m = Mcu3V3();   m.VDD ~ v3v3;
  d.TX ~ m.RX;
}
"#;
        assert!(run(ft_ok).is_ok());

        // 6. Strapping a 1.8V domain pin directly to a 3.3V rail fails
        let strap_bad = r#"
part Fpga = kicad "Lib:F" { prefix = "U"; pin VCCIO = 1 : PowerIn; pin CFG = 2 : In; domain VCCIO : CFG; }
module Root() {
  net v3v3 @ 3.3V, v1v8 @ 1.8V;
  f = Fpga(); f.VCCIO ~ v1v8; f.CFG ~ v3v3;
}
"#;
        assert!(err(strap_bad).contains("is in `VCCIO` domain (`1.8V`), cannot connect directly to net v3v3 (`3.3V`)"));
    }

    #[test]
    fn layout_netclass_near_match_xnet_swappable_and_hint_warnings() {
        use crate::ast::{parse_farads, parse_mm, parse_ohms, parse_ps};
        use crate::manifest::HintLevel;

        assert_eq!(parse_ohms("90ohm", false), Some(90.0));
        assert_eq!(parse_ohms("50Ω", false), Some(50.0));
        assert_eq!(parse_ohms("49R9", true), Some(49.9));
        assert_eq!(parse_ohms("100nF", true), None);
        assert_eq!(parse_mm("2.5mm"), Some(2.5));
        assert_eq!(parse_mm("150um"), Some(0.15));
        assert_eq!(parse_ps("10ps"), Some(10.0));
        assert_eq!(parse_ps("0.5ns"), Some(500.0));
        assert!((parse_farads("100nF").unwrap() - 1e-7).abs() < 1e-18);
        assert!((parse_farads("4u7").unwrap() - 4.7e-6).abs() < 1e-15);

        let src = r#"
interface DiffPair { p; n; }
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }

netclass PowerPlane {
  route     = plane;
  clearance = 0.2mm;
}

netclass UsbSs {
  diff_impedance = 90ohm;
  skew           = 0.15mm;
  max_vias       = 2;
  return_vias    = true;
}

part RPack4 = kicad "Device:R_Pack04" {
  prefix = "R";
  pins 1, 2, 3, 4, 5, 6, 7, 8 : Passive;
  iface a[4] = (1, 2, 3, 4);
  iface b[4] = (8, 7, 6, 5);
  swappable(a, b);
}

part Fpga = kicad "Lib:Fpga" {
  prefix = "U";
  pin VDD  = 1, 2 : PowerIn;
  pin VIO  = 3    : PowerIn;
  pin GND  = 4    : PowerIn;
  pin SENSE = 5   : In;
  pin SW    = 6   : Out;
  pin DQ0  = 10 : Io; pin DQ1 = 11 : Io; pin DQ2 = 12 : Io; pin DQ3 = 13 : Io;
  pin DQ4  = 14 : Io; pin DQ5 = 15 : Io; pin DQ6 = 16 : Io; pin DQ7 = 17 : Io;
  pin TXP  = 20 : Out; pin TXN = 21 : Out;
  pin RXP  = 22 : In;  pin RXN = 23 : In;
  iface dq[8] = (DQ0, DQ1, DQ2, DQ3, DQ4, DQ5, DQ6, DQ7);
  iface tx @ UsbSs : DiffPair = (TXP, TXN);
  iface rx @ UsbSs : DiffPair = (RXP, RXN);
  domain VIO : dq, SENSE;
}

module Root(EXT_TX: DiffPair, EXT_RX: DiffPair, DIMM_DQ[8]) {
  net v3v3 "+3.3V" @ 3.3V @ PowerPlane, v1v8 "1V8" @ 1.8V @ PowerPlane, gnd "GND" @ 0V @ PowerPlane;
  net clk @ 50ohm;

  u = Fpga();
  u.VDD ~ v3v3;
  u.VIO ~ v1v8;
  u.GND ~ gnd;
  u.VDD.pins -- C(100nF, near = 2.0mm) -- gnd;
  v1v8 -- C(100nF, near = u.VIO) -- gnd;
  v3v3 -- C(100nF, near = false) -- gnd;

  // AC-coupled SuperSpeed TX -> discovers `pair_series` & XNets
  u.tx -- C(100nF, near = 2.5mm) -- EXT_TX;
  u.rx ~ EXT_RX;
  swappable(EXT_TX, EXT_RX);

  // 2x 4-channel resistor packs + 2D `.chunks(4)` broadcasted `match` & `swappable`
  rn0 = RPack4(15R);
  rn1 = RPack4(15R);
  u.dq[0..4] ~ rn0.a;  rn0.b ~ DIMM_DQ[0..4];
  u.dq[4..8] ~ rn1.a;  rn1.b ~ DIMM_DQ[4..8];
  match(u.dq.chunks(4), tol = 1.2mm, name = "lane");
  swappable(u.dq.chunks(4), name = "dq_swap");

  u.SW -- R(33R, near = 2.0mm) -- clk -- R(10k) -- gnd;
  u.SENSE -- R(10k) -- v1v8;
  keep_away(u.SW, u.SENSE, 2.0mm);
  kelvin(u.SENSE, v1v8);
  flow(u, rn0);
}
"#;
        let mut d = run(src).unwrap();
        erc::check_layout_hints(&mut d, HintLevel::Error).expect("zero missing layout hints");

        // Pad-exact `.pins` proximity: two caps paired with physical pads `"1"` and `"2"` of `U1`
        let vdd_prox: Vec<_> = d.layout.proximity.iter().filter(|p| p.ref_.starts_with('C') && p.near == "U1" && p.max_mm == 2.0).collect();
        assert_eq!(vdd_prox.len(), 2);
        assert_eq!(vdd_prox[0].near_pads, vec!["1"]);
        assert_eq!(vdd_prox[1].near_pads, vec!["2"]);

        // Paired AC-coupling caps on `DiffPair`
        assert_eq!(d.layout.pair_series.len(), 1);
        // 2x broadcasted 4-wire XNet match groups (`[u.dq_k, DIMM_DQ_k]`)
        assert_eq!(d.layout.match_groups.len(), 2);
        assert_eq!(d.layout.match_groups[0].name, "lane_0");
        assert_eq!(d.layout.match_groups[0].members.len(), 4);
        assert!(d.layout.match_groups[0].members.iter().all(|m| m.len() == 2 && m[0].starts_with("u.dq_")));
        // 2x 4-pin intra-nibble swap groups + 2x RPack4 pack channel swap entries + 2x DiffPair polarity swaps
        assert_eq!(d.layout.swappable_pins.len(), 2);
        assert_eq!(d.layout.swappable_packs.len(), 2);
        assert_eq!(d.layout.swappable_polarity.len(), 2);
        assert_eq!(d.layout.keep_away.len(), 1);
        assert_eq!(d.layout.kelvin.len(), 1);
        assert_eq!(d.layout.flows.len(), 1);

        // Reject `swappable` across incompatible voltage domains (1.8V vs 3.3V)
        let bad_swap = r#"
part Chip = kicad "Lib:C" {
  prefix = "U";
  pin V18 = 1 : PowerIn; pin V33 = 2 : PowerIn;
  pin A = 3 : Io; pin B = 4 : Io;
  domain V18 : A;
  domain V33 : B;
}
module Root(X, Y) {
  net v18 @ 1.8V, v33 @ 3.3V;
  u = Chip(); u.V18 ~ v18; u.V33 ~ v33;
  u.A ~ X; u.B ~ Y;
  swappable(u.A, u.B);
}
"#;
        assert!(err(bad_swap).contains("mixes incompatible voltage domains"));

        // Reject `keep_away` on shorted nets
        assert!(err("module Root(A, B) { A ~ B; A -- R(1k) -- B; keep_away(A, B, 2mm); }").contains("share the same net"));

        // Missing-hint detection (DiffPair without impedance + bypass cap without `near`)
        let mut missing_d = run(r#"
interface DiffPair { p; n; }
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }
module Root(DP: DiffPair) {
  net v3 @ 3.3V, gnd @ 0V;
  v3 -- C(100nF) -- gnd;
  DP.p -- R(100R) -- DP.n;
}
"#)
        .unwrap();
        let hint_err = erc::check_layout_hints(&mut missing_d, HintLevel::Error).unwrap_err().to_string();
        assert!(hint_err.contains("differential pair `DP`") && hint_err.contains("no target impedance"), "got: {hint_err}");
        assert!(hint_err.contains("bypass capacitor has no `near` placement hint"), "got: {hint_err}");
    }
}
