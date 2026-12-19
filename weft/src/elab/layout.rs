//! First-class layout, electromagnetic, timing, crosstalk, placement, and
//! autorouter pin-swap intent: elaboration structures, built-in module
//! directives (`near`, `match`, `keep_away`, `flow`, `kelvin`, `swappable`),
//! XNet discovery across inline series passives, and tool-agnostic IR output.

use super::{Bind, Conn, Elab, Kind, Scope, Shape};
use crate::ast::{Arg, Call, Node, Sub, Value, parse_mm, parse_ps};
use crate::diag::{Error, Loc, Result};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub const LAYOUT_BUILTINS: &[&str] = &["near", "match", "keep_away", "flow", "kelvin", "swappable"];

pub const NETCLASS_FIELDS: &[&str] = &[
    "impedance",
    "diff_impedance",
    "skew",
    "width",
    "min_width",
    "diff_gap",
    "clearance",
    "via_diameter",
    "via_drill",
    "max_vias",
    "route",
    "return_vias",
    "layers",
];

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Netclass {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub impedance_ohm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_impedance_ohm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skew_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skew_ps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub width_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_width_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_gap_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clearance_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_diameter_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via_drill_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_vias: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_vias: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawDiffPair {
    pub(crate) p: usize,
    pub(crate) n: usize,
    pub(crate) label: String,
    pub(crate) loc: Loc,
}

#[derive(Clone, Debug)]
pub(crate) struct RawProximity {
    pub(crate) comp: usize,
    pub(crate) comp_pads: Vec<String>,
    pub(crate) target: usize,
    pub(crate) target_pads: Vec<String>,
    pub(crate) max_mm: f64,
}

#[derive(Clone, Debug)]
pub(crate) struct RawMatchGroup {
    pub(crate) name: String,
    pub(crate) nets: Vec<usize>,
    pub(crate) tol_mm: Option<f64>,
    pub(crate) tol_ps: Option<f64>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawKeepAway {
    pub(crate) a: Vec<usize>,
    pub(crate) b: Vec<usize>,
    pub(crate) gap_mm: f64,
    pub(crate) loc: Loc,
}

#[derive(Clone, Debug)]
pub(crate) struct RawFlow {
    pub(crate) name: String,
    pub(crate) stages: Vec<Vec<usize>>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawKelvin {
    pub(crate) comp: usize,
    pub(crate) pad: String,
    pub(crate) target_net: Option<usize>,
    pub(crate) target_comp: Option<usize>,
}

#[derive(Clone, Debug)]
pub(crate) struct RawPinSwap {
    pub(crate) comp: usize,
    pub(crate) group: String,
    pub(crate) pads: Vec<String>,
    pub(crate) loc: Loc,
}

#[derive(Clone, Debug)]
pub(crate) struct RawPolaritySwap {
    pub(crate) p: usize,
    pub(crate) n: usize,
}

#[derive(Default)]
pub(crate) struct RawLayout {
    pub(crate) diff_pairs: Vec<RawDiffPair>,
    pub(crate) proximity: Vec<RawProximity>,
    pub(crate) matches: Vec<RawMatchGroup>,
    pub(crate) keep_away: Vec<RawKeepAway>,
    pub(crate) flows: Vec<RawFlow>,
    pub(crate) kelvin: Vec<RawKelvin>,
    pub(crate) pin_swaps: Vec<RawPinSwap>,
    pub(crate) polarity_swaps: Vec<RawPolaritySwap>,
    /// Broadcasted / arrayed module channel scope groups: `(module_name, vec_of_scope_ids)`.
    pub(crate) replicate_scopes: Vec<(String, Vec<usize>)>,
    /// Components instantiated via `.pins` expansion (must specify `near`).
    pub(crate) from_pins_expansion: BTreeSet<usize>,
}

// ---------------------------------------------------------------- IR output

#[derive(Clone, Debug, Default, Serialize)]
pub struct LayoutIr {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub netclasses: Vec<Netclass>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub net_assignments: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub single_ended_ohm: BTreeMap<String, f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub diff_pairs: Vec<DiffPairIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub xnets: Vec<XNetIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pair_series: Vec<[String; 2]>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub match_groups: Vec<MatchGroupIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub proximity: Vec<ProximityIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub flows: Vec<FlowIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub kelvin: Vec<KelvinIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keep_away: Vec<KeepAwayIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub swappable_pins: Vec<PinSwapIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub swappable_packs: Vec<PackSwapIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub swappable_polarity: Vec<PolaritySwapIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rooms: Vec<RoomIr>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub replicate: Vec<ReplicateIr>,
}

impl LayoutIr {
    pub fn is_empty(&self) -> bool {
        self.netclasses.is_empty()
            && self.net_assignments.is_empty()
            && self.single_ended_ohm.is_empty()
            && self.diff_pairs.is_empty()
            && self.match_groups.is_empty()
            && self.proximity.is_empty()
            && self.flows.is_empty()
            && self.kelvin.is_empty()
            && self.keep_away.is_empty()
            && self.swappable_pins.is_empty()
            && self.swappable_packs.is_empty()
            && self.swappable_polarity.is_empty()
    }

    /// Whether explicit `.kicad_dru` DRC rules exist to emit alongside `.kicad_sch`.
    pub fn has_dru_rules(&self) -> bool {
        !self.netclasses.is_empty()
            || !self.single_ended_ohm.is_empty()
            || self.diff_pairs.iter().any(|dp| dp.diff_impedance_ohm.is_some() || dp.skew_mm.is_some() || dp.skew_ps.is_some())
            || !self.match_groups.is_empty()
            || !self.keep_away.is_empty()
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct DiffPairIr {
    pub name: String,
    pub p: String,
    pub n: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff_impedance_ohm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skew_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skew_ps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_vias: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub netclass: Option<String>,
    #[serde(skip)]
    pub loc: Loc,
}

#[derive(Clone, Debug, Serialize)]
pub struct XNetIr {
    pub nets: Vec<String>,
    pub components: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct MatchGroupIr {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tol_mm: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tol_ps: Option<f64>,
    /// Each member is either a single net `[net]` or an XNet `[net_a, net_b, ...]` across series passives.
    pub members: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ProximityIr {
    #[serde(rename = "ref")]
    pub ref_: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pads: Vec<String>,
    pub near: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub near_pads: Vec<String>,
    pub max_mm: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct FlowIr {
    pub name: String,
    pub stages: Vec<Vec<String>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct KelvinIr {
    #[serde(rename = "ref")]
    pub ref_: String,
    pub pad: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_net: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct KeepAwayIr {
    pub a: Vec<String>,
    pub b: Vec<String>,
    pub gap_mm: f64,
}

#[derive(Clone, Debug, Serialize)]
pub struct PinSwapIr {
    #[serde(rename = "ref")]
    pub ref_: String,
    pub group: String,
    pub pins: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PackSwapIr {
    #[serde(rename = "ref")]
    pub ref_: String,
    pub channels: Vec<[String; 2]>,
}

#[derive(Clone, Debug, Serialize)]
pub struct PolaritySwapIr {
    pub p: String,
    pub n: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct RoomIr {
    pub name: String,
    pub refs: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct ReplicateIr {
    pub module: String,
    pub channels: Vec<Vec<String>>,
}

// ---------------------------------------------------------------- directive evaluation

impl<'a> Elab<'a> {
    pub(crate) fn is_layout_builtin(&self, file: usize, call: &Call) -> bool {
        call.callee.segs.len() == 1
            && !call.callee.names[0].quoted
            && LAYOUT_BUILTINS.contains(&call.callee.segs[0].as_str())
            && self.defs.lookup(file, &call.callee).is_none()
    }

    pub(crate) fn apply_net_spec(
        &mut self,
        file: usize,
        shape: &Shape,
        nets: &[usize],
        spec: &crate::ast::NetSpec,
        (stem, loc): (&str, &Loc),
        apply_voltage: bool,
    ) -> Result<()> {
        if apply_voltage && let Some(vr) = &spec.voltage {
            for &nid in nets {
                self.nets.set_rail_voltage(nid, vr.clone(), stem.to_string());
            }
        }
        self.apply_em_only(file, shape, nets, spec, stem)?;
        self.apply_shape_em_specs(shape, nets, stem, loc)
    }

    pub(crate) fn apply_em_only(
        &mut self,
        file: usize,
        shape: &Shape,
        nets: &[usize],
        spec: &crate::ast::NetSpec,
        stem: &str,
    ) -> Result<()> {
        if let Some((path, cloc)) = &spec.class {
            let cid = self.defs.resolve_kind(file, path, Kind::Netclass, cloc)?;
            let nc = &self.defs.netclasses[&cid];
            for &nid in nets {
                self.nets.set_netclass(nid, cid.clone(), cloc.clone());
                if let Some(se) = nc.impedance_ohm {
                    self.nets.set_se_impedance(nid, se, cloc.clone());
                }
            }
            if let Some(dz) = nc.diff_impedance_ohm {
                self.set_diff_ohm_in_shape(shape, nets, dz, cloc);
            }
        }
        if let Some((ohms, txt, iloc)) = &spec.impedance {
            if self.shape_contains_diff_pair(shape) {
                self.set_diff_ohm_in_shape(shape, nets, *ohms, iloc);
            } else if matches!(shape, Shape::Iface(iid) if !self.defs.is_diff_pair_iface(iid)) {
                return Err(Error::at(
                    iloc,
                    format!(
                        "inline impedance `@ {txt}` applies to single nets, wire arrays, or `DiffPair`s; tag individual signals of interface `{}` (`{stem}`)",
                        self.defs.shape_name(shape)
                    ),
                ));
            } else {
                for &nid in nets {
                    self.nets.set_se_impedance(nid, *ohms, iloc.clone());
                }
            }
        }
        Ok(())
    }

    pub(crate) fn shape_contains_diff_pair(&self, shape: &Shape) -> bool {
        match shape {
            Shape::Iface(iid) => self.defs.is_diff_pair_iface(iid),
            Shape::Array(_, inner) => self.shape_contains_diff_pair(inner),
            Shape::Net | Shape::Tuple(_) => false,
        }
    }

    fn set_diff_ohm_in_shape(&mut self, shape: &Shape, nets: &[usize], diff_ohm: f64, loc: &Loc) {
        match shape {
            Shape::Iface(iid) if self.defs.is_diff_pair_iface(iid) && nets.len() == 2 => {
                self.nets.set_diff_impedance(nets[0], diff_ohm, loc.clone());
                self.nets.set_diff_impedance(nets[1], diff_ohm, loc.clone());
            }
            Shape::Iface(iid) => {
                let iface = &self.defs.ifaces[iid];
                for f in &iface.fields {
                    self.set_diff_ohm_in_shape(&f.shape, &nets[f.offset..f.offset + f.stride], diff_ohm, loc);
                }
            }
            Shape::Array(n, inner) => {
                let stride = self.defs.shape_stride(inner);
                for k in 0..*n {
                    self.set_diff_ohm_in_shape(inner, &nets[k * stride..(k + 1) * stride], diff_ohm, loc);
                }
            }
            Shape::Net | Shape::Tuple(_) => {}
        }
    }

    /// Recursively records `DiffPair`s and applies `IfaceField` EM specs (`@ UsbSs`, `@ 90ohm`).
    pub(crate) fn apply_shape_em_specs(&mut self, shape: &Shape, nets: &[usize], stem: &str, loc: &Loc) -> Result<()> {
        match shape {
            Shape::Iface(iid) if self.defs.is_diff_pair_iface(iid) && nets.len() == 2 => {
                self.layout.diff_pairs.push(RawDiffPair { p: nets[0], n: nets[1], label: stem.to_string(), loc: loc.clone() });
            }
            Shape::Iface(iid) => {
                let fields = self.defs.ifaces[iid].fields.clone();
                for f in &fields {
                    let sub = &nets[f.offset..f.offset + f.stride];
                    let f_stem = format!("{stem}.{}", f.name);
                    self.apply_em_only(f.file, &f.shape, sub, &f.spec, &f_stem)?;
                    self.apply_shape_em_specs(&f.shape, sub, &f_stem, loc)?;
                }
            }
            Shape::Array(n, inner) => {
                let stride = self.defs.shape_stride(inner);
                for k in 0..*n {
                    self.apply_shape_em_specs(inner, &nets[k * stride..(k + 1) * stride], &format!("{stem}[{k}]"), loc)?;
                }
            }
            Shape::Net | Shape::Tuple(_) => {}
        }
        Ok(())
    }

    /// Collects all component indices instantiated within `sid` or its descendant scopes.
    pub(crate) fn comps_in_scope_tree(&self, root_sid: usize) -> Vec<usize> {
        let mut sids = BTreeSet::from([root_sid]);
        let mut changed = true;
        while changed {
            changed = false;
            for (sid, s) in self.scopes.iter().enumerate() {
                if let Some(p) = s.parent
                    && sids.contains(&p)
                    && sids.insert(sid)
                {
                    changed = true;
                }
            }
        }
        self.comps.iter().enumerate().filter_map(|(ci, c)| sids.contains(&c.scope).then_some(ci)).collect()
    }

    /// Resolves a node or value into `(comp_idx, optional_pads)` targets for `near` / `flow` / `kelvin`.
    pub(crate) fn resolve_comp_targets(&self, v: &Value, loc: &Loc, scope: &Scope) -> Result<Vec<(usize, Vec<String>)>> {
        match v {
            Value::Node(n) => self.resolve_node_comp_targets(n, scope),
            Value::Tuple(ns, _) => {
                let mut out = Vec::new();
                for n in ns {
                    out.extend(self.resolve_node_comp_targets(n, scope)?);
                }
                Ok(out)
            }
            Value::Array(vs, aloc) => {
                let mut out = Vec::new();
                for it in vs {
                    out.extend(self.resolve_comp_targets(it, aloc, scope)?);
                }
                Ok(out)
            }
            _ => Err(Error::at(loc, "expected a component, pin, or module instance")),
        }
    }

    pub(crate) fn resolve_node_comp_targets(&self, node: &Node, scope: &Scope) -> Result<Vec<(usize, Vec<String>)>> {
        let Some(bind) = scope.binds.get(node.base.as_str()).cloned() else {
            return Err(Error::at(&node.loc, format!("`{}` is not defined", node.base)));
        };
        match bind {
            Bind::Comp(ci) if node.subs.is_empty() => Ok(vec![(ci, Vec::new())]),
            Bind::CompArray(cis) if node.subs.is_empty() => Ok(cis.into_iter().map(|ci| (ci, Vec::new())).collect()),
            Bind::Comp(_) | Bind::CompArray(_) => {
                if let [Sub::Index { keep_outer: false, items, loc }] = node.subs.as_slice()
                    && let Some(Bind::CompArray(cis)) = scope.binds.get(node.base.as_str())
                {
                    if let [crate::ast::SliceItem::Single(idx_expr)] = items.as_slice() {
                        let idx = self.eval_index(idx_expr, cis.len(), scope)?;
                        return Ok(vec![(cis[idx], Vec::new())]);
                    }
                    let idxs = self.eval_slice_indices(items, cis.len(), loc, scope)?;
                    return Ok(idxs.into_iter().map(|i| (cis[i], Vec::new())).collect());
                }
                self.comp_pins(node, scope)
            }
            Bind::Mod(sid, _, _) if node.subs.is_empty() => {
                Ok(self.comps_in_scope_tree(sid).into_iter().map(|ci| (ci, Vec::new())).collect())
            }
            Bind::ModArray(sids, _, _) if node.subs.is_empty() => {
                let mut out = Vec::new();
                for sid in sids {
                    out.extend(self.comps_in_scope_tree(sid).into_iter().map(|ci| (ci, Vec::new())));
                }
                Ok(out)
            }
            Bind::ModArray(sids, _, _) => {
                if let [Sub::Index { keep_outer: false, items, loc }] = node.subs.as_slice() {
                    if let [crate::ast::SliceItem::Single(idx_expr)] = items.as_slice() {
                        let idx = self.eval_index(idx_expr, sids.len(), scope)?;
                        return Ok(self.comps_in_scope_tree(sids[idx]).into_iter().map(|ci| (ci, Vec::new())).collect());
                    }
                    let idxs = self.eval_slice_indices(items, sids.len(), loc, scope)?;
                    let mut out = Vec::new();
                    for i in idxs {
                        out.extend(self.comps_in_scope_tree(sids[i]).into_iter().map(|ci| (ci, Vec::new())));
                    }
                    return Ok(out);
                }
                Err(Error::at(&node.loc, format!("`{}` does not resolve to a component", node.show())))
            }
            _ => Err(Error::at(&node.loc, format!("`{}` is a net, not a component or pin", node.show()))),
        }
    }

    pub(crate) fn exec_layout_builtin(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        if let Some(e) = &call.ends {
            return Err(Error::at(&e.loc, format!("layout directive `{}` does not take `[p, q]` ends", call.callee[0])));
        }
        match call.callee[0].as_str() {
            "near" => self.exec_near(call, scope),
            "match" => self.exec_match(call, scope),
            "keep_away" => self.exec_keep_away(call, scope),
            "flow" => self.exec_flow(call, scope),
            "kelvin" => self.exec_kelvin(call, scope),
            "swappable" => self.exec_swappable(call, scope),
            _ => unreachable!(),
        }
    }

    fn exec_near(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        let mut pos = Vec::new();
        let mut max_mm: Option<f64> = None;
        for a in &call.args {
            match a {
                Arg::Pos(v) => pos.push(v),
                Arg::Named(k, v, l) if k == "max" => {
                    let s = self.eval_scalar_arg(v, l, scope)?;
                    let mm = parse_mm(&s).ok_or_else(|| Error::at(l, format!("expected distance in `mm`/`um`/`mil`, got `{s}`")))?;
                    max_mm = Some(mm);
                }
                Arg::Named(k, _, l) => return Err(Error::at(l, format!("`near` has no argument `{k}` (valid: `max`)"))),
            }
        }
        if pos.len() < 2 || pos.len() > 3 {
            return Err(Error::at(&call.loc, "`near` takes `(subject, target, [max_mm])`"));
        }
        if pos.len() == 3 {
            if max_mm.is_some() {
                return Err(Error::at(&call.loc, "`max` distance specified twice in `near`"));
            }
            let s = self.eval_scalar_arg(pos[2], &call.loc, scope)?;
            max_mm = Some(parse_mm(&s).ok_or_else(|| Error::at(&call.loc, format!("expected distance in `mm`/`um`/`mil`, got `{s}`")))?);
        }
        let dist = max_mm.unwrap_or(3.0);
        let subjs = self.resolve_comp_targets(pos[0], &call.loc, scope)?;
        let targs = self.resolve_comp_targets(pos[1], &call.loc, scope)?;
        if subjs.len() > 1 && targs.len() == subjs.len() {
            for ((sc, sp), (tc, tp)) in subjs.into_iter().zip(targs) {
                if sc != tc {
                    self.layout.proximity.push(RawProximity { comp: sc, comp_pads: sp, target: tc, target_pads: tp, max_mm: dist });
                }
            }
        } else {
            for (sc, sp) in &subjs {
                for (tc, tp) in &targs {
                    if sc != tc {
                        self.layout.proximity.push(RawProximity {
                            comp: *sc,
                            comp_pads: sp.clone(),
                            target: *tc,
                            target_pads: tp.clone(),
                            max_mm: dist,
                        });
                    }
                }
            }
        }
        Ok(())
    }

    fn exec_match(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        let mut pos = Vec::new();
        let mut tol_mm = None;
        let mut tol_ps = None;
        let mut group_name = None;
        for a in &call.args {
            match a {
                Arg::Pos(v) => pos.push(v),
                Arg::Named(k, v, l) if k == "tol" => {
                    let s = self.eval_scalar_arg(v, l, scope)?;
                    if let Some(mm) = parse_mm(&s) {
                        tol_mm = Some(mm);
                    } else if let Some(ps) = parse_ps(&s) {
                        tol_ps = Some(ps);
                    } else {
                        return Err(Error::at(l, format!("`tol` expects length (`1.2mm`, `150um`) or delay (`10ps`, `0.5ns`), got `{s}`")));
                    }
                }
                Arg::Named(k, v, l) if k == "name" => {
                    group_name = Some(self.eval_scalar_arg(v, l, scope)?);
                }
                Arg::Named(k, _, l) => return Err(Error::at(l, format!("`match` has no argument `{k}` (valid: `tol`, `name`)"))),
            }
        }
        if pos.is_empty() {
            return Err(Error::at(&call.loc, "`match` requires at least one bus or signal argument"));
        }
        if tol_mm.is_none() && tol_ps.is_none() {
            tol_mm = Some(1.0);
        }

        // Evaluate each positional argument into `(Shape, flat_nets)`
        let mut args_resolved: Vec<(Shape, Vec<usize>)> = Vec::with_capacity(pos.len());
        let mut broadcast_n: Option<usize> = None;
        for v in &pos {
            let conn = self.value_conn(v, &call.loc, "match", "a signal or bundle", scope)?;
            let (sh, ns) = match conn {
                Conn::Net(nid) => (Shape::Net, vec![nid]),
                Conn::Bundle(sh, ns) => (sh, ns),
            };
            // A 2D `Array(N, Array(..))` (e.g. `dq.chunks(8)` or `[bus0, bus1]`) triggers outer-dimension broadcasting across `N` groups!
            if let Shape::Array(n, inner) = &sh
                && matches!(**inner, Shape::Array(..))
            {
                if let Some(prev) = broadcast_n
                    && prev != *n
                {
                    return Err(Error::at(&call.loc, format!("`match` broadcasted arguments have different group counts: {prev} and {n}")));
                }
                broadcast_n = Some(*n);
            }
            args_resolved.push((sh, ns));
        }

        let base_name = group_name.unwrap_or_else(|| {
            let idx = self.layout.matches.len() + 1;
            let pfx = scope.prefix.trim_end_matches('.');
            if pfx.is_empty() { format!("match_{idx}") } else { format!("{pfx}_match_{idx}") }
        });

        if let Some(n_groups) = broadcast_n {
            for g in 0..n_groups {
                let mut nets = Vec::new();
                for (sh, ns) in &args_resolved {
                    match sh {
                        Shape::Array(n, inner) if *n == n_groups => {
                            let stride = self.defs.shape_stride(inner);
                            nets.extend_from_slice(&ns[g * stride..(g + 1) * stride]);
                        }
                        Shape::Array(n, inner) if matches!(**inner, Shape::Array(..)) => {
                            return Err(Error::at(&call.loc, format!("`match` argument has {n} groups, expected {n_groups}")));
                        }
                        _ => nets.extend_from_slice(ns),
                    }
                }
                if nets.len() < 2 {
                    return Err(Error::at(&call.loc, "`match` group has fewer than 2 signals to match"));
                }
                self.layout.matches.push(RawMatchGroup { name: format!("{base_name}_{g}"), nets, tol_mm, tol_ps });
            }
        } else {
            let mut nets = Vec::new();
            for (_, ns) in args_resolved {
                nets.extend(ns);
            }
            if nets.len() < 2 {
                return Err(Error::at(&call.loc, "`match` requires at least 2 signals to match"));
            }
            self.layout.matches.push(RawMatchGroup { name: base_name, nets, tol_mm, tol_ps });
        }
        Ok(())
    }

    fn exec_keep_away(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        let mut pos = Vec::new();
        let mut gap_mm = None;
        for a in &call.args {
            match a {
                Arg::Pos(v) => pos.push(v),
                Arg::Named(k, v, l) if k == "gap" => {
                    let s = self.eval_scalar_arg(v, l, scope)?;
                    gap_mm = Some(parse_mm(&s).ok_or_else(|| Error::at(l, format!("expected gap in `mm`/`um`/`mil`, got `{s}`")))?);
                }
                Arg::Named(k, _, l) => return Err(Error::at(l, format!("`keep_away` has no argument `{k}` (valid: `gap`)"))),
            }
        }
        if pos.len() < 2 || pos.len() > 3 {
            return Err(Error::at(&call.loc, "`keep_away` takes `(aggressor, victim, gap_mm)`"));
        }
        if pos.len() == 3 {
            if gap_mm.is_some() {
                return Err(Error::at(&call.loc, "`gap` specified twice in `keep_away`"));
            }
            let s = self.eval_scalar_arg(pos[2], &call.loc, scope)?;
            gap_mm = Some(parse_mm(&s).ok_or_else(|| Error::at(&call.loc, format!("expected gap in `mm`/`um`/`mil`, got `{s}`")))?);
        }
        let Some(gap) = gap_mm else {
            return Err(Error::at(&call.loc, "`keep_away` requires a clearance gap (e.g. `keep_away(sw, fb, 2.0mm);`)"));
        };
        let ca = self.value_conn(pos[0], &call.loc, "keep_away", "a net or pin", scope)?.nets();
        let cb = self.value_conn(pos[1], &call.loc, "keep_away", "a net or pin", scope)?.nets();
        self.layout.keep_away.push(RawKeepAway { a: ca, b: cb, gap_mm: gap, loc: call.loc.clone() });
        Ok(())
    }

    fn exec_flow(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        let mut stages = Vec::new();
        let mut flow_name = None;
        for a in &call.args {
            match a {
                Arg::Pos(v) => {
                    let targets = self.resolve_comp_targets(v, &call.loc, scope)?;
                    let mut comps = Vec::new();
                    for (ci, _) in targets {
                        if !comps.contains(&ci) {
                            comps.push(ci);
                        }
                    }
                    if comps.is_empty() {
                        return Err(Error::at(&call.loc, "`flow` stage resolved to no components"));
                    }
                    stages.push(comps);
                }
                Arg::Named(k, v, l) if k == "name" => {
                    flow_name = Some(self.eval_scalar_arg(v, l, scope)?);
                }
                Arg::Named(k, _, l) => return Err(Error::at(l, format!("`flow` has no argument `{k}` (valid: `name`)"))),
            }
        }
        if stages.len() < 2 {
            return Err(Error::at(&call.loc, "`flow` requires at least 2 ordered component stages (`flow(j, esd, mux);`)"));
        }
        let name = flow_name.unwrap_or_else(|| {
            let idx = self.layout.flows.len() + 1;
            let pfx = scope.prefix.trim_end_matches('.');
            if pfx.is_empty() { format!("flow_{idx}") } else { format!("{pfx}_flow_{idx}") }
        });
        self.layout.flows.push(RawFlow { name, stages });
        Ok(())
    }

    fn exec_kelvin(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        if call.args.len() != 2 || call.args.iter().any(|a| matches!(a, Arg::Named(..))) {
            return Err(Error::at(&call.loc, "`kelvin` takes `(sense_pin, target_net_or_comp)`"));
        }
        let Arg::Pos(Value::Node(sense_node)) = &call.args[0] else {
            return Err(Error::at(&call.loc, "first argument to `kelvin` must be a component sense pin (e.g. `u.VOSNS`, `u.FB`)"));
        };
        let sense_pins = self.comp_pins(sense_node, scope)?;
        let Arg::Pos(target_val) = &call.args[1] else { unreachable!() };
        let (target_comp, target_net) = match self.resolve_comp_targets(target_val, &call.loc, scope) {
            Ok(ts) if !ts.is_empty() => (Some(ts[0].0), None),
            _ => {
                let ns = self.value_conn(target_val, &call.loc, "kelvin", "a net or component", scope)?.nets();
                (None, ns.first().copied())
            }
        };
        for (ci, pads) in sense_pins {
            for pad in pads {
                self.layout.kelvin.push(RawKelvin { comp: ci, pad, target_net, target_comp });
            }
        }
        Ok(())
    }

    fn exec_swappable(&mut self, call: &Call, scope: &mut Scope) -> Result<()> {
        let mut pos = Vec::new();
        let mut group_name = None;
        for a in &call.args {
            match a {
                Arg::Pos(v) => pos.push(v),
                Arg::Named(k, v, l) if k == "name" => {
                    group_name = Some(self.eval_scalar_arg(v, l, scope)?);
                }
                Arg::Named(k, _, l) => return Err(Error::at(l, format!("`swappable` has no argument `{k}` (valid: `name`)"))),
            }
        }
        if pos.is_empty() {
            return Err(Error::at(&call.loc, "`swappable` requires pin, bus, or `DiffPair` arguments"));
        }

        // Case 1: `DiffPair` P/N polarity swappability (`swappable(ss_tx, ss_rx);`)
        let mut all_diff_pairs = true;
        let mut dp_nets = Vec::new();
        for v in &pos {
            match self.value_conn(v, &call.loc, "swappable", "pins or DiffPair", scope) {
                Ok(Conn::Bundle(sh, ns)) if self.shape_contains_diff_pair(&sh) => {
                    for &[p, n] in ns.as_chunks::<2>().0 {
                        dp_nets.push((p, n));
                    }
                }
                _ => {
                    all_diff_pairs = false;
                    break;
                }
            }
        }
        if all_diff_pairs && !dp_nets.is_empty() {
            for (p, n) in dp_nets {
                self.layout.polarity_swaps.push(RawPolaritySwap { p, n });
            }
            return Ok(());
        }

        // Case 2: Component pin swap groups (`swappable(fpga.uhsif.d);`, `swappable(fpga.dq.chunks(8));`, `swappable(u.PA1, u.PA2);`)
        let mut groups: Vec<(usize, String, Vec<String>)> = Vec::new();
        for v in &pos {
            match v {
                Value::Node(n) => self.collect_node_pin_swaps(n, group_name.as_deref(), scope, &mut groups)?,
                Value::Tuple(ns, _) => {
                    let mut flat: Option<(usize, Vec<String>)> = None;
                    for n in ns {
                        for (ci, pads) in self.comp_pins(n, scope)? {
                            match &mut flat {
                                None => flat = Some((ci, pads)),
                                Some((eci, epads)) if *eci == ci => {
                                    for p in pads {
                                        if !epads.contains(&p) {
                                            epads.push(p);
                                        }
                                    }
                                }
                                Some(_) => {
                                    return Err(Error::at(&n.loc, "`swappable` pins in one group must belong to the same component"));
                                }
                            }
                        }
                    }
                    if let Some((ci, pads)) = flat {
                        let gname =
                            group_name.clone().unwrap_or_else(|| format!("swap_{}", self.layout.pin_swaps.len() + groups.len() + 1));
                        groups.push((ci, gname, pads));
                    }
                }
                _ => return Err(Error::at(&call.loc, "`swappable` expects component pins/interfaces or `DiffPair` bundles")),
            }
        }

        // Merge multiple scalar pin arguments `swappable(u.P1, u.P2, u.P3)` into one group
        if pos.len() > 1 && groups.iter().all(|g| g.2.len() == 1) {
            let ci0 = groups[0].0;
            if groups.iter().any(|g| g.0 != ci0) {
                return Err(Error::at(&call.loc, "`swappable` pins in one group must belong to the same component"));
            }
            let mut merged = Vec::new();
            for (_, _, pads) in groups {
                for p in pads {
                    if !merged.contains(&p) {
                        merged.push(p);
                    }
                }
            }
            let gname = group_name.unwrap_or_else(|| format!("swap_{}", self.layout.pin_swaps.len() + 1));
            groups = vec![(ci0, gname, merged)];
        }

        for (ci, group, pads) in groups {
            if pads.len() < 2 {
                return Err(Error::at(&call.loc, "`swappable` group must contain at least 2 pins"));
            }
            self.layout.pin_swaps.push(RawPinSwap { comp: ci, group, pads, loc: call.loc.clone() });
        }
        Ok(())
    }

    fn collect_node_pin_swaps(
        &self,
        node: &Node,
        explicit_name: Option<&str>,
        scope: &Scope,
        out: &mut Vec<(usize, String, Vec<String>)>,
    ) -> Result<()> {
        // Check if `node` evaluates to a 2D chunked pin array (e.g. `fpga.dq.chunks(8)` -> 8 independent byte-lane swap groups!)
        let Some(bind) = scope.binds.get(node.base.as_str()) else {
            return Err(Error::at(&node.loc, format!("`{}` is not defined", node.base)));
        };
        if let Bind::Comp(ci) = bind
            && let [Sub::Field(first), rest @ ..] = node.subs.as_slice()
            && let Some(pi) = self.comps[*ci].part.ifaces.iter().find(|i| i.name == first.text).cloned()
        {
            let init: Vec<usize> = (0..pi.pins.len()).collect();
            let (final_shape, selected) = self.select_pure_subs_with_shape(pi.shape, init, rest, &node.show(), scope)?;
            if let Shape::Array(outer_n, inner) = &final_shape
                && matches!(**inner, Shape::Array(..))
            {
                let stride = self.defs.shape_stride(inner);
                for g in 0..*outer_n {
                    let mut pads = Vec::new();
                    for &idx in &selected[g * stride..(g + 1) * stride] {
                        for num in self.comps[*ci].part.lookup(&pi.pins[idx]) {
                            if !pads.contains(&num) {
                                pads.push(num);
                            }
                        }
                    }
                    let stem = explicit_name.map_or_else(|| format!("{}_{g}", first.text), |n| format!("{n}_{g}"));
                    out.push((*ci, stem, pads));
                }
                return Ok(());
            }
        }
        let resolved = self.comp_pins(node, scope)?;
        for (k, (ci, pads)) in resolved.into_iter().enumerate() {
            let base = explicit_name.map(str::to_string).unwrap_or_else(|| node.show().replace(['.', '[', ']'], "_"));
            let gname = if k == 0 { base } else { format!("{base}_{k}") };
            out.push((ci, gname, pads));
        }
        Ok(())
    }
}

impl Conn {
    pub(crate) fn nets(&self) -> Vec<usize> {
        match self {
            Conn::Net(id) => vec![*id],
            Conn::Bundle(_, ns) => ns.clone(),
        }
    }
}

/// Helper used during `finish()` to build `LayoutIr` after union-find, XNet
/// discovery, designator assignment, and domain validation.
pub(crate) fn build_layout_ir(
    elab: &mut Elab<'_>,
    roots: &[usize],
    members: &BTreeMap<usize, Vec<(usize, String)>>,
    names: &HashMap<usize, String>,
    refs: &[String],
    rail_map: &HashMap<usize, crate::ast::VRange>,
) -> Result<LayoutIr> {
    let mut errs = Vec::new();

    // 1. Check conflicting impedances on unioned nets and propagate across XNets.
    for &r in roots {
        let se = &elab.nets.se_ohm[r];
        if let Some((z0, _)) = se.first() {
            for (zk, lock) in &se[1..] {
                if (z0 - zk).abs() > 1e-6 {
                    let net = names.get(&r).map_or("_", String::as_str);
                    errs.push(Error::at(lock, format!("net {net} has conflicting impedances: `{z0}ohm` and `{zk}ohm`")));
                }
            }
        }
        let df = &elab.nets.diff_ohm[r];
        if let Some((z0, _)) = df.first() {
            for (zk, lock) in &df[1..] {
                if (z0 - zk).abs() > 1e-6 {
                    let net = names.get(&r).map_or("_", String::as_str);
                    errs.push(Error::at(lock, format!("net {net} has conflicting differential impedances: `{z0}ohm` and `{zk}ohm`")));
                }
            }
        }
    }

    // 2. Discover inline 2-pin series passives (XNets): neither side is a power/ground rail.
    let is_rail_or_gnd = |r: usize| -> bool {
        if rail_map.contains_key(&r) {
            return true;
        }
        let nm = names.get(&r).map_or("", String::as_str);
        matches!(nm, "GND" | "AGND" | "PGND" | "VSS")
    };

    // adjacency: net_root -> Vec<(other_root, comp_idx)>
    let mut xnet_adj: HashMap<usize, Vec<(usize, usize)>> = HashMap::new();
    // 2-pin passives bridging `(ra, rb)`: `(comp_idx, ra, rb)`
    let mut series_2pin: Vec<(usize, usize, usize)> = Vec::new();

    for (ci, c) in elab.comps.iter().enumerate() {
        if !c.part.fitted.unwrap_or(true) {
            continue;
        }
        if c.part.pins.len() == 2 && c.part.pins.iter().all(|p| p.dir == "Passive") && c.pin_net.len() == 2 {
            let mut it = c.pin_net.values();
            let ra = elab.nets.find(*it.next().unwrap());
            let rb = elab.nets.find(*it.next().unwrap());
            if ra != rb && !is_rail_or_gnd(ra) && !is_rail_or_gnd(rb) {
                xnet_adj.entry(ra).or_default().push((rb, ci));
                xnet_adj.entry(rb).or_default().push((ra, ci));
                series_2pin.push((ci, ra, rb));
            }
        } else if !c.part.swappable_packs.is_empty() {
            for pack in &c.part.swappable_packs {
                for (pa, pb) in pack {
                    if let (Some(&na), Some(&nb)) = (c.pin_net.get(pa), c.pin_net.get(pb)) {
                        let ra = elab.nets.find(na);
                        let rb = elab.nets.find(nb);
                        if ra != rb && !is_rail_or_gnd(ra) && !is_rail_or_gnd(rb) {
                            xnet_adj.entry(ra).or_default().push((rb, ci));
                            xnet_adj.entry(rb).or_default().push((ra, ci));
                        }
                    }
                }
            }
        }
    }

    // Connected components in `xnet_adj` -> XNets + propagate netclass & impedance across series passives!
    let mut visited_x: BTreeSet<usize> = BTreeSet::new();
    let mut root_to_xnet: HashMap<usize, usize> = HashMap::new();
    let mut xnet_groups: Vec<(Vec<usize>, Vec<usize>)> = Vec::new();
    for &r in roots {
        if !xnet_adj.contains_key(&r) || !visited_x.insert(r) {
            continue;
        }
        let mut q = vec![r];
        let mut x_roots = vec![r];
        let mut x_comps = Vec::new();
        while let Some(cur) = q.pop() {
            if let Some(nbrs) = xnet_adj.get(&cur) {
                for &(nxt, ci) in nbrs {
                    if !x_comps.contains(&ci) {
                        x_comps.push(ci);
                    }
                    if visited_x.insert(nxt) {
                        x_roots.push(nxt);
                        q.push(nxt);
                    }
                }
            }
        }
        // Propagate netclass / SE impedance / diff impedance across the XNet
        let cls = x_roots.iter().find_map(|&xr| elab.nets.netclass[xr].first().cloned());
        let se = x_roots.iter().find_map(|&xr| elab.nets.se_ohm[xr].first().cloned());
        let df = x_roots.iter().find_map(|&xr| elab.nets.diff_ohm[xr].first().cloned());
        for &xr in &x_roots {
            if elab.nets.netclass[xr].is_empty()
                && let Some((ref cid, ref l)) = cls
            {
                elab.nets.netclass[xr].push((cid.clone(), l.clone()));
            }
            if elab.nets.se_ohm[xr].is_empty()
                && let Some((z, ref l)) = se
            {
                elab.nets.se_ohm[xr].push((z, l.clone()));
            }
            if elab.nets.diff_ohm[xr].is_empty()
                && let Some((z, ref l)) = df
            {
                elab.nets.diff_ohm[xr].push((z, l.clone()));
            }
            root_to_xnet.insert(xr, xnet_groups.len());
        }
        xnet_groups.push((x_roots, x_comps));
    }

    // 3. Validate `keep_away` pairs (must not share the same unioned net!)
    let mut keep_away_ir = Vec::new();
    for ka in &elab.layout.keep_away {
        let mut a_roots = BTreeSet::new();
        for &n in &ka.a {
            a_roots.insert(elab.nets.find(n));
        }
        let mut b_roots = BTreeSet::new();
        for &n in &ka.b {
            let rb = elab.nets.find(n);
            if a_roots.contains(&rb) {
                let nm = names.get(&rb).map_or("_", String::as_str);
                errs.push(Error::at(&ka.loc, format!("`keep_away`: aggressor and victim share the same net `{nm}`")));
            }
            b_roots.insert(rb);
        }
        let a_names: Vec<String> = a_roots.into_iter().filter_map(|r| names.get(&r).cloned()).collect();
        let b_names: Vec<String> = b_roots.into_iter().filter_map(|r| names.get(&r).cloned()).collect();
        if !a_names.is_empty() && !b_names.is_empty() {
            keep_away_ir.push(KeepAwayIr { a: a_names, b: b_names, gap_mm: ka.gap_mm });
        }
    }

    if !errs.is_empty() {
        return Err(Error::many(errs));
    }

    // 4. Collect used netclasses, net assignments, and single-ended impedances
    let mut used_classes: BTreeMap<String, Netclass> = BTreeMap::new();
    let mut net_assignments: BTreeMap<String, String> = BTreeMap::new();
    let mut single_ended_ohm: BTreeMap<String, f64> = BTreeMap::new();
    for &r in roots {
        let Some(nm) = names.get(&r) else { continue };
        if let Some((cid, _)) = elab.nets.netclass[r].first() {
            let nc = &elab.defs.netclasses[cid];
            used_classes.entry(nc.name.clone()).or_insert_with(|| nc.clone());
            net_assignments.insert(nm.clone(), nc.name.clone());
        }
        if let Some((z, _)) = elab.nets.se_ohm[r].first()
            && elab.nets.diff_ohm[r].is_empty()
        {
            single_ended_ohm.insert(nm.clone(), *z);
        }
    }

    // 5. Deduplicate active differential pairs
    let external: BTreeSet<usize> = elab.top_ports.clone().into_iter().map(|n| elab.nets.find(n)).collect();
    let mut seen_dp: BTreeSet<(usize, usize)> = BTreeSet::new();
    let mut diff_pairs_ir = Vec::new();
    let mut dp_set: BTreeSet<(usize, usize)> = BTreeSet::new();
    let raw_dps = elab.layout.diff_pairs.clone();
    for dp in raw_dps {
        let rp = elab.nets.find(dp.p);
        let rn = elab.nets.find(dp.n);
        let cnt_p = members.get(&rp).map_or(0, Vec::len) + usize::from(external.contains(&rp));
        let cnt_n = members.get(&rn).map_or(0, Vec::len) + usize::from(external.contains(&rn));
        if rp == rn || cnt_p < 2 || cnt_n < 2 {
            continue;
        }
        let key = if rp < rn { (rp, rn) } else { (rn, rp) };
        dp_set.insert((rp, rn));
        dp_set.insert((rn, rp));
        if !seen_dp.insert(key) {
            continue;
        }
        let (Some(np), Some(nn)) = (names.get(&rp), names.get(&rn)) else { continue };
        let cls = elab.nets.netclass[rp].first().or_else(|| elab.nets.netclass[rn].first()).map(|(cid, _)| &elab.defs.netclasses[cid]);
        let diff_z = elab.nets.diff_ohm[rp]
            .first()
            .or_else(|| elab.nets.diff_ohm[rn].first())
            .map(|(z, _)| *z)
            .or_else(|| cls.and_then(|c| c.diff_impedance_ohm));
        diff_pairs_ir.push(DiffPairIr {
            name: dp.label,
            p: np.clone(),
            n: nn.clone(),
            diff_impedance_ohm: diff_z,
            skew_mm: cls.and_then(|c| c.skew_mm),
            skew_ps: cls.and_then(|c| c.skew_ps),
            return_vias: cls.and_then(|c| c.return_vias),
            netclass: cls.map(|c| c.name.clone()),
            loc: dp.loc,
        });
    }

    // 6. XNets & `pair_series` (paired AC-coupling caps / series resistors on a DiffPair)
    let mut xnets_ir = Vec::new();
    for (x_roots, x_comps) in &xnet_groups {
        let mut x_nets: Vec<String> = x_roots.iter().filter_map(|r| names.get(r).cloned()).collect();
        x_nets.sort();
        let mut c_refs: Vec<String> = x_comps.iter().map(|&ci| refs[ci].clone()).collect();
        c_refs.sort();
        if x_nets.len() >= 2 {
            xnets_ir.push(XNetIr { nets: x_nets, components: c_refs });
        }
    }
    let mut pair_series = Vec::new();
    let mut used_ps = BTreeSet::new();
    for i in 0..series_2pin.len() {
        if used_ps.contains(&i) {
            continue;
        }
        let (ci1, a1, b1) = series_2pin[i];
        for (j, &(ci2, a2, b2)) in series_2pin.iter().enumerate().skip(i + 1) {
            if used_ps.contains(&j) || elab.comps[ci1].part.name != elab.comps[ci2].part.name {
                continue;
            }
            let paired =
                (dp_set.contains(&(a1, a2)) && dp_set.contains(&(b1, b2))) || (dp_set.contains(&(a1, b2)) && dp_set.contains(&(b1, a2)));
            if paired {
                used_ps.insert(i);
                used_ps.insert(j);
                let mut pair = [refs[ci1].clone(), refs[ci2].clone()];
                pair.sort();
                pair_series.push(pair);
                break;
            }
        }
    }

    // 7. Match groups (expanding members across XNets in hop order from the matched root!)
    let mut match_groups_ir = Vec::new();
    let raw_matches = elab.layout.matches.clone();
    for mg in raw_matches {
        let mut seen_member = BTreeSet::new();
        let mut members_ir = Vec::new();
        for nid in mg.nets {
            let r = elab.nets.find(nid);
            if let Some(&xi) = root_to_xnet.get(&r) {
                if seen_member.insert((true, xi)) {
                    let mut bfs = std::collections::VecDeque::from([r]);
                    let mut vis = BTreeSet::from([r]);
                    let mut x_nets = Vec::new();
                    while let Some(cur) = bfs.pop_front() {
                        if let Some(nm) = names.get(&cur) {
                            x_nets.push(nm.clone());
                        }
                        if let Some(nbrs) = xnet_adj.get(&cur) {
                            let mut next_roots: Vec<usize> = nbrs.iter().map(|&(nr, _)| nr).collect();
                            next_roots.sort_by_key(|nr| names.get(nr).cloned().unwrap_or_default());
                            for nr in next_roots {
                                if vis.insert(nr) {
                                    bfs.push_back(nr);
                                }
                            }
                        }
                    }
                    if !x_nets.is_empty() {
                        members_ir.push(x_nets);
                    }
                }
            } else if seen_member.insert((false, r))
                && let Some(nm) = names.get(&r)
            {
                members_ir.push(vec![nm.clone()]);
            }
        }
        if members_ir.len() >= 2 {
            match_groups_ir.push(MatchGroupIr { name: mg.name, tol_mm: mg.tol_mm, tol_ps: mg.tol_ps, members: members_ir });
        }
    }

    // 8. Proximity (`near`), Flows, Kelvin
    let mut proximity_ir = Vec::new();
    let mut seen_prox = BTreeSet::new();
    for pr in &elab.layout.proximity {
        let r_from = refs[pr.comp].clone();
        let r_to = refs[pr.target].clone();
        if r_from == r_to {
            continue;
        }
        let mut p_from = pr.comp_pads.clone();
        p_from.sort();
        let mut p_to = pr.target_pads.clone();
        p_to.sort();
        if seen_prox.insert((r_from.clone(), p_from.clone(), r_to.clone(), p_to.clone())) {
            proximity_ir.push(ProximityIr { ref_: r_from, pads: p_from, near: r_to, near_pads: p_to, max_mm: pr.max_mm });
        }
    }

    let flows_ir: Vec<FlowIr> = elab
        .layout
        .flows
        .iter()
        .map(|fl| FlowIr {
            name: fl.name.clone(),
            stages: fl.stages.iter().map(|st| st.iter().map(|&ci| refs[ci].clone()).collect()).collect(),
        })
        .collect();

    let kelvin_ir: Vec<KelvinIr> = elab
        .layout
        .kelvin
        .iter()
        .map(|kv| {
            let t_net = kv.target_net.map(|n| elab.nets.find(n)).and_then(|r| names.get(&r).cloned());
            let t_ref = kv.target_comp.map(|ci| refs[ci].clone());
            KelvinIr { ref_: refs[kv.comp].clone(), pad: kv.pad.clone(), target_net: t_net, target_ref: t_ref }
        })
        .collect();

    // 9. Swappable pins, resistor packs, and polarity swaps
    let mut swappable_pins = Vec::new();
    for ps in &elab.layout.pin_swaps {
        let c = &elab.comps[ps.comp];
        let mut pins = Vec::new();
        for pad in &ps.pads {
            let net_nm = c.pin_net.get(pad).map(|&n| elab.nets.find(n)).and_then(|r| names.get(&r).cloned()).unwrap_or_default();
            pins.push((pad.clone(), net_nm));
        }
        swappable_pins.push(PinSwapIr { ref_: refs[ps.comp].clone(), group: ps.group.clone(), pins });
    }
    let mut swappable_packs = Vec::new();
    for (ci, c) in elab.comps.iter().enumerate() {
        if !c.part.fitted.unwrap_or(true) {
            continue;
        }
        for pack in &c.part.swappable_packs {
            let channels: Vec<[String; 2]> = pack.iter().map(|(a, b)| [a.clone(), b.clone()]).collect();
            swappable_packs.push(PackSwapIr { ref_: refs[ci].clone(), channels });
        }
    }
    let mut swappable_polarity = Vec::new();
    let mut seen_pol = BTreeSet::new();
    let raw_pols = elab.layout.polarity_swaps.clone();
    for pol in raw_pols {
        let rp = elab.nets.find(pol.p);
        let rn = elab.nets.find(pol.n);
        if let (Some(np), Some(nn)) = (names.get(&rp), names.get(&rn))
            && seen_pol.insert((np.clone(), nn.clone()))
        {
            swappable_polarity.push(PolaritySwapIr { p: np.clone(), n: nn.clone() });
        }
    }

    // 10. Functional rooms & broadcasted channel replication from `module` hierarchy
    let mut room_map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (ci, c) in elab.comps.iter().enumerate() {
        if !c.part.fitted.unwrap_or(true) {
            continue;
        }
        let room = scope_room_path(&elab.scopes, c.scope);
        if !room.is_empty() {
            room_map.entry(room).or_default().push(refs[ci].clone());
        }
    }
    let rooms: Vec<RoomIr> = room_map.into_iter().filter(|(_, rs)| rs.len() >= 2).map(|(name, refs)| RoomIr { name, refs }).collect();

    let mut replicate = Vec::new();
    let raw_rep = elab.layout.replicate_scopes.clone();
    for (mname, sids) in raw_rep {
        if sids.len() < 2 {
            continue;
        }
        let channels: Vec<Vec<String>> = sids
            .iter()
            .map(|&sid| {
                elab.comps_in_scope_tree(sid)
                    .into_iter()
                    .filter(|&ci| elab.comps[ci].part.fitted.unwrap_or(true))
                    .map(|ci| refs[ci].clone())
                    .collect()
            })
            .collect();
        let len0 = channels[0].len();
        if len0 >= 2 && channels.iter().all(|ch| ch.len() == len0) {
            replicate.push(ReplicateIr { module: mname, channels });
        }
    }

    Ok(LayoutIr {
        netclasses: used_classes.into_values().collect(),
        net_assignments,
        single_ended_ohm,
        diff_pairs: diff_pairs_ir,
        xnets: xnets_ir,
        pair_series,
        match_groups: match_groups_ir,
        proximity: proximity_ir,
        flows: flows_ir,
        kelvin: kelvin_ir,
        keep_away: keep_away_ir,
        swappable_pins,
        swappable_packs,
        swappable_polarity,
        rooms,
        replicate,
    })
}

fn scope_room_path(scopes: &[super::ScopeInfo], mut sid: usize) -> String {
    let mut parts = Vec::new();
    while let Some(parent) = scopes[sid].parent {
        match &scopes[sid].inst {
            super::Inst::Named(n) => parts.push(n.clone()),
            super::Inst::Anon(m, _) => parts.push(m.clone()),
            super::Inst::Top => {}
        }
        sid = parent;
    }
    parts.reverse();
    parts.join("/")
}
