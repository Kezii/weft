//! Electrical & connectivity checks: unconnected pins, `nc` conflicts,
//! per-net pin direction rules, rail voltage conflicts, pin/port voltage
//! bounds, IC supply-domain compatibility, and passive voltage ratings.

use super::{Design, Elab, OutComp};
use crate::ast::{V_EPS, VRange, format_volts, parse_farads, parse_volts};
use crate::diag::{Error, Loc, Result};
use crate::manifest::HintLevel;
use std::collections::{BTreeMap, BTreeSet, HashMap};

impl Elab<'_> {
    /// Pin directions on each net (spec §9). Errors only for what cannot
    /// work: outputs fighting (`Out`, `PowerOut`, and `Out` against an open
    /// collector/emitter), a pin marked `Nc` (not connected inside the part)
    /// wired to something, and inputs that nothing drives. A net reaching a
    /// port of the top module is driven from outside the sheet. `Unspecified`
    /// and `Free` pins are not checked and count as possible drivers.
    pub(crate) fn check_directions(
        &mut self,
        members: &BTreeMap<usize, Vec<(usize, String)>>,
        names: &HashMap<usize, String>,
        refs: &[String],
        skip_roots: &BTreeSet<usize>,
    ) -> Result<()> {
        let external: BTreeSet<usize> = self.top_ports.clone().into_iter().map(|n| self.nets.find(n)).collect();
        let mut errs = Vec::new();
        for (r, list) in members {
            if skip_roots.contains(r) {
                continue;
            }
            let net = names.get(r).map_or("_", String::as_str);
            let pins: Vec<(usize, String, String, &str)> = list
                .iter()
                .map(|(ci, num)| {
                    let p = self.comps[*ci].part.pins.iter().find(|x| &x.number == num);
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
    pub(crate) fn check_unconnected(
        &mut self,
        members: &BTreeMap<usize, Vec<(usize, String)>>,
        external: &BTreeSet<usize>,
        single_roots: &BTreeSet<usize>,
    ) -> Result<()> {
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
                    members.get(&r).is_some_and(|m| m.len() >= 2)
                        || self.nets.explicit[r]
                        || external.contains(&r)
                        || single_roots.contains(&r)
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
                let pin = if crate::lex::is_ident(pin) { format!(".{pin}") } else { format!("[{pin:?}]") };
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

    /// Checks declared rail voltage shorts, submodule port `@` bounds, explicit
    /// part pin `@` bounds, and IC supply `domain` compatibility. Returns the
    /// resolved rail voltages by union-find root for `Design.net_voltages`.
    pub(crate) fn check_voltages(
        &mut self,
        roots: &[usize],
        members: &BTreeMap<usize, Vec<(usize, String)>>,
        names: &HashMap<usize, String>,
        refs: &[String],
        skip_roots: &BTreeSet<usize>,
    ) -> std::result::Result<HashMap<usize, VRange>, Error> {
        let mut errs = Vec::new();
        let mut seen = BTreeSet::new();
        let mut push_err = |loc: &crate::diag::Loc, msg: String| {
            if seen.insert(format!("{:?} {msg}", loc)) {
                errs.push(Error::at(loc, msg));
            }
        };

        // 1. Resolve rail voltages per union-find root and detect shorted rails.
        let mut rail_map: HashMap<usize, VRange> = HashMap::new();
        for &r in roots {
            if skip_roots.contains(&r) {
                continue;
            }
            let decls = &self.nets.rail_v[r];
            let Some((v0, orig0)) = decls.first() else { continue };
            let mut conflict = false;
            for (vk, origk) in &decls[1..] {
                if !v0.approx_eq(vk) {
                    conflict = true;
                    let net = names.get(&r).map_or("_", String::as_str);
                    push_err(
                        &vk.loc,
                        format!("net {net} shorts conflicting voltages: `{}` ({orig0}) and `{}` ({origk})", v0.text, vk.text),
                    );
                }
            }
            if !conflict {
                rail_map.insert(r, v0.clone());
            }
        }

        // 2. Submodule port `@` voltage windows.
        let port_checks: Vec<(Vec<usize>, VRange, String, String, crate::diag::Loc)> = self
            .port_v_checks
            .iter()
            .map(|c| {
                let rs: Vec<usize> = c.nets.iter().map(|&n| self.nets.find(n)).collect();
                (rs, c.allow.clone(), c.port.clone(), c.module.clone(), c.loc.clone())
            })
            .collect();
        for (rs, allow, port, module, loc) in port_checks {
            for r in rs {
                if let Some(rv) = rail_map.get(&r)
                    && !allow.contains(rv)
                {
                    let net = names.get(&r).map_or("_", String::as_str);
                    push_err(&loc, format!("port `{port}` of `{module}` allows `{}`, but net {net} is `{}`", allow.text, rv.text));
                }
            }
        }

        // 3. Explicit part pin `@` voltage windows.
        for ci in 0..self.comps.len() {
            let mut checked_labels = BTreeSet::new();
            let pin_nets: Vec<(String, String, Option<VRange>, usize)> = self.comps[ci]
                .part
                .pins
                .iter()
                .filter_map(|p| {
                    let &nid = self.comps[ci].pin_net.get(&p.number)?;
                    let label = p.name.clone().filter(|s| !s.is_empty() && s != "~").unwrap_or_else(|| p.number.clone());
                    Some((p.number.clone(), label, p.voltage.clone(), nid))
                })
                .collect();
            for (_, label, allow, nid) in pin_nets {
                let Some(allow) = allow else { continue };
                let r = self.nets.find(nid);
                if let Some(rv) = rail_map.get(&r)
                    && !allow.contains(rv)
                    && checked_labels.insert((label.clone(), r))
                {
                    let net = names.get(&r).map_or("_", String::as_str);
                    push_err(&self.comps[ci].loc, format!("{}.{label} allows `{}`, but net {net} is `{}`", refs[ci], allow.text, rv.text));
                }
            }
        }

        // 4. IC supply `domain` resolution and net compatibility.
        let mut comp_domains: HashMap<(usize, String), VRange> = HashMap::new();
        for ci in 0..self.comps.len() {
            let mut supplies: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for (_, sup_label, sup_nums) in &self.comps[ci].part.domains {
                supplies.entry(sup_label.clone()).or_insert_with(|| sup_nums.clone());
            }
            for (sup_label, sup_nums) in supplies {
                let mut found: Vec<(usize, VRange)> = Vec::new();
                for num in &sup_nums {
                    if let Some(&nid) = self.comps[ci].pin_net.get(num) {
                        let r = self.nets.find(nid);
                        if let Some(rv) = rail_map.get(&r)
                            && !found.iter().any(|(er, _)| *er == r)
                        {
                            found.push((r, rv.clone()));
                        }
                    }
                }
                if let Some((r0, v0)) = found.first() {
                    let mut bad = false;
                    for (rk, vk) in &found[1..] {
                        if !v0.approx_eq(vk) {
                            bad = true;
                            let n0 = names.get(r0).map_or("_", String::as_str);
                            let nk = names.get(rk).map_or("_", String::as_str);
                            push_err(
                                &self.comps[ci].loc,
                                format!(
                                    "{}.{sup_label} pads sit on conflicting voltages: `{}` ({n0}) and `{}` ({nk})",
                                    refs[ci], v0.text, vk.text
                                ),
                            );
                        }
                    }
                    if !bad {
                        comp_domains.insert((ci, sup_label), v0.clone());
                    }
                }
            }
        }

        struct DomPin {
            ci: usize,
            label: String,
            dir: String,
            explicit_v: Option<VRange>,
            sup_label: String,
            v_dom: VRange,
        }

        for (r, list) in members {
            if skip_roots.contains(r) {
                continue;
            }
            let net = names.get(r).map_or("_", String::as_str);
            let mut dom_pins: Vec<DomPin> = Vec::new();
            for (ci, num) in list {
                let c = &self.comps[*ci];
                let Some((_, sup_label, _)) = c.part.domains.iter().find(|(pnum, _, _)| pnum == num) else { continue };
                let Some(v_dom) = comp_domains.get(&(*ci, sup_label.clone())) else { continue };
                let p = c.part.pins.iter().find(|x| &x.number == num);
                let label = p.and_then(|x| x.name.clone()).filter(|n| !n.is_empty() && n != "~").unwrap_or_else(|| num.clone());
                if dom_pins.iter().any(|dp| dp.ci == *ci && dp.label == label) {
                    continue;
                }
                dom_pins.push(DomPin {
                    ci: *ci,
                    label,
                    dir: p.map_or_else(|| "Unspecified".into(), |x| x.dir.clone()),
                    explicit_v: p.and_then(|x| x.voltage.clone()),
                    sup_label: sup_label.clone(),
                    v_dom: v_dom.clone(),
                });
            }
            if dom_pins.is_empty() {
                continue;
            }

            // 4a. Direct connection of a domain-bound pin to a declared rail.
            if let Some(rv) = rail_map.get(r) {
                for dp in &dom_pins {
                    if dp.explicit_v.is_some() {
                        continue; // Checked by step 3.
                    }
                    let strap =
                        VRange { min: dp.v_dom.min.min(0.0), max: dp.v_dom.max.max(0.0), text: String::new(), loc: dp.v_dom.loc.clone() };
                    if !strap.contains(rv) {
                        push_err(
                            &self.comps[dp.ci].loc,
                            format!(
                                "{}.{} is in `{}` domain (`{}`), cannot connect directly to net {net} (`{}`)",
                                refs[dp.ci], dp.label, dp.sup_label, dp.v_dom.text, rv.text
                            ),
                        );
                    }
                }
            }

            // 4b. Cross-pin voltage domain agreement on signal nets (rails with a
            // declared operating voltage such as `GND @ 0V` are already checked
            // per-pin against each domain's `[0V, V_dom]` strapping window above).
            if !rail_map.contains_key(r) && dom_pins.len() >= 2 {
                let ref_idx = dom_pins
                    .iter()
                    .position(|dp| !matches!(dp.dir.as_str(), "In" | "PowerIn" | "Od" | "Oe"))
                    .or_else(|| dom_pins.iter().position(|dp| !matches!(dp.dir.as_str(), "Od" | "Oe")));
                if let Some(ri) = ref_idx {
                    let ref_dp = &dom_pins[ri];
                    for (i, dp) in dom_pins.iter().enumerate() {
                        if i == ri {
                            continue;
                        }
                        let ok = if matches!(dp.dir.as_str(), "Od" | "Oe") {
                            let ceil = dp.explicit_v.as_ref().map_or(dp.v_dom.max, |a| a.max);
                            ref_dp.v_dom.max <= ceil + V_EPS
                        } else if matches!(dp.dir.as_str(), "In" | "PowerIn")
                            && let Some(allow) = &dp.explicit_v
                        {
                            allow.contains(&ref_dp.v_dom)
                        } else {
                            dp.v_dom.approx_eq(&ref_dp.v_dom)
                        };
                        if !ok {
                            push_err(
                                &self.comps[dp.ci].loc,
                                format!(
                                    "net {net} connects incompatible voltage domains: {}.{} (`{}` = `{}`) and {}.{} (`{}` = `{}`)",
                                    refs[ref_dp.ci],
                                    ref_dp.label,
                                    ref_dp.sup_label,
                                    ref_dp.v_dom.text,
                                    refs[dp.ci],
                                    dp.label,
                                    dp.sup_label,
                                    dp.v_dom.text
                                ),
                            );
                        }
                    }
                }
            }
        }

        // 5. `swappable` pin-group safety: reject power/NC pins and cross-domain swaps.
        type SwapDomInfo = (String, Option<usize>, Option<VRange>);
        let pin_swaps = self.layout.pin_swaps.clone();
        for ps in &pin_swaps {
            let rname = &refs[ps.comp];
            let mut first_dom: Option<(String, Option<SwapDomInfo>)> = None;
            let has_any_domains = !self.comps[ps.comp].part.domains.is_empty();
            for pad in &ps.pads {
                let (label, dir) = {
                    let p = self.comps[ps.comp].part.pins.iter().find(|x| &x.number == pad);
                    let lbl = p.and_then(|x| x.name.clone()).filter(|n| !n.is_empty() && n != "~").unwrap_or_else(|| pad.clone());
                    let d = p.map_or_else(|| "Unspecified".to_string(), |x| x.dir.clone());
                    (lbl, d)
                };
                if matches!(dir.as_str(), "PowerIn" | "PowerOut" | "Nc") {
                    push_err(&ps.loc, format!("`swappable` group `{}`: {rname}.{label} is `{dir}` and cannot be swapped", ps.group));
                    continue;
                }
                let dom_entry = self.comps[ps.comp].part.domains.iter().find(|(pnum, _, _)| pnum == pad).cloned();
                let dom_info = dom_entry.map(|(_, sup_label, sup_nums)| {
                    let sup_root =
                        sup_nums.iter().find_map(|sn| self.comps[ps.comp].pin_net.get(sn).copied()).map(|nid| self.nets.find(nid));
                    let v = comp_domains.get(&(ps.comp, sup_label.clone())).cloned();
                    (sup_label, sup_root, v)
                });
                if !has_any_domains {
                    continue;
                }
                match &first_dom {
                    None => first_dom = Some((label, dom_info)),
                    Some((lbl0, dom0)) => match (dom0, &dom_info) {
                        (None, None) => {}
                        (Some((s0, _, _)), None) => {
                            push_err(
                                &ps.loc,
                                format!(
                                    "`swappable` group `{}` on {rname} mixes domain `{s0}` ({rname}.{lbl0}) with unassigned pin {rname}.{label}",
                                    ps.group
                                ),
                            );
                        }
                        (None, Some((sk, _, _))) => {
                            push_err(
                                &ps.loc,
                                format!(
                                    "`swappable` group `{}` on {rname} mixes unassigned pin {rname}.{lbl0} with domain `{sk}` ({rname}.{label})",
                                    ps.group
                                ),
                            );
                        }
                        (Some((s0, r0, v0)), Some((sk, rk, vk))) => {
                            let same_supply = s0 == sk || (r0.is_some() && r0 == rk);
                            let same_voltage = match (v0, vk) {
                                (Some(a), Some(b)) => a.approx_eq(b),
                                _ => false,
                            };
                            if !same_supply && !same_voltage {
                                let show_v = |v: &Option<VRange>| match v {
                                    Some(vr) => format!(" = `{}`", vr.text),
                                    None => String::new(),
                                };
                                push_err(
                                    &ps.loc,
                                    format!(
                                        "`swappable` group `{}` on {rname} mixes incompatible voltage domains: {rname}.{lbl0} (`{s0}`{}) and {rname}.{label} (`{sk}`{})",
                                        ps.group,
                                        show_v(v0),
                                        show_v(vk)
                                    ),
                                );
                            }
                        }
                    },
                }
            }
        }

        if errs.is_empty() { Ok(rail_map) } else { Err(Error::many(errs)) }
    }
}

fn comp_desc(c: &OutComp) -> String {
    match c.field("value") {
        Some(v) if !v.is_empty() && v != c.part => format!("{}({v})", c.part),
        _ => c.part.clone(),
    }
}

/// Post-BOM passive / two-terminal `voltage` rating and derating check.
pub fn check_component_ratings(d: &mut Design, derating: f64) -> Result<()> {
    let mut errs = Vec::new();
    for c in &d.comps {
        if !c.fitted {
            continue;
        }
        let Some(v_str) = c.field("voltage") else { continue };
        let Some(v_rated) = parse_volts(v_str).filter(|&v| v > 0.0) else {
            errs.push(Error::at(
                &c.loc,
                format!(
                    "`{}` ({}): invalid `voltage` rating `{v_str}` (expected positive voltage with `V` unit, e.g. `16V`)",
                    c.ref_, c.part
                ),
            ));
            continue;
        };
        if c.symbol_pins.len() != 2 || c.pins.len() != 2 {
            continue;
        }
        let (_, net1) = &c.pins[0];
        let (_, net2) = &c.pins[1];
        if net1 == net2 {
            continue;
        }
        let (Some(va), Some(vb)) = (d.net_voltages.get(net1), d.net_voltages.get(net2)) else { continue };
        let v_across = (va.max - vb.min).abs().max((vb.max - va.min).abs());
        if v_across > v_rated + V_EPS {
            errs.push(Error::at(
                &c.loc,
                format!(
                    "`{}` ({}): up to `{}` across pins ({net1} `{}` and {net2} `{}`), exceeds rated `voltage = {v_str}`",
                    c.ref_,
                    comp_desc(c),
                    format_volts(v_across),
                    va.text,
                    vb.text
                ),
            ));
        } else if derating < 1.0 && c.prefix == "C" && v_across > v_rated * derating + V_EPS {
            let limit = v_rated * derating;
            d.warnings.push(Error::at(
                &c.loc,
                format!(
                    "`{}` ({}): up to `{}` across pins ({net1} `{}` and {net2} `{}`), exceeds {:.0}% derating of `voltage = {v_str}` (limit `{}`)",
                    c.ref_,
                    comp_desc(c),
                    format_volts(v_across),
                    va.text,
                    vb.text,
                    derating * 100.0,
                    format_volts(limit)
                ),
            ));
        }
    }
    if errs.is_empty() { Ok(()) } else { Err(Error::many(errs)) }
}

fn format_ref_group(refs: &[String]) -> String {
    match refs {
        [one] => format!("`{one}`"),
        list if list.len() <= 4 => list.iter().map(|r| format!("`{r}`")).collect::<Vec<_>>().join(", "),
        list => format!("`{}`..`{}` ({}×)", list[0], list[list.len() - 1], list.len()),
    }
}

/// Deterministic missing-layout-hint diagnostics (`[erc] layout_hints`):
/// 1. Active `DiffPair` without `diff_impedance` (`@ 90ohm` or `@ <Netclass>`).
/// 2. Fitted bypass capacitor (`C` on `.pins`, or `C <= 1uF` across a non-0V rail and `0V` ground) without `near`.
/// 3. Fitted `Crystal` without `near`.
/// 4. Fitted inline series 2-pin passive on a controlled-impedance XNet without `near`.
pub fn check_layout_hints(d: &mut Design, level: HintLevel) -> Result<()> {
    if level == HintLevel::Off {
        return Ok(());
    }
    let mut diags: Vec<Error> = Vec::new();

    // 1. Differential pairs without target differential impedance.
    for dp in &d.layout.diff_pairs {
        if dp.diff_impedance_ohm.is_none() {
            let loc = if dp.loc.file.is_empty() { None } else { Some(&dp.loc) };
            let msg = format!(
                "differential pair `{}` (`{}` / `{}`) has no target impedance; tag `@ 90ohm` / `@ 100ohm` or `@ <Netclass>`",
                dp.name, dp.p, dp.n
            );
            diags.push(match loc {
                Some(l) => Error::at(l, msg),
                None => Error::bare(msg),
            });
        }
    }

    let prox_refs: BTreeSet<&str> = d.layout.proximity.iter().map(|p| p.ref_.as_str()).collect();
    let is_zero_rail = |net: &str| -> bool {
        if let Some(vr) = d.net_voltages.get(net) {
            vr.min.abs() <= V_EPS && vr.max.abs() <= V_EPS
        } else {
            matches!(net, "GND" | "AGND" | "PGND" | "VSS")
        }
    };
    let is_power_rail = |net: &str| -> bool { d.net_voltages.get(net).is_some_and(|vr| vr.min.abs() > V_EPS || vr.max.abs() > V_EPS) };

    let mut ctrl_nets: BTreeSet<&str> = d.layout.single_ended_ohm.keys().map(String::as_str).collect();
    for dp in &d.layout.diff_pairs {
        if dp.diff_impedance_ohm.is_some() {
            ctrl_nets.insert(dp.p.as_str());
            ctrl_nets.insert(dp.n.as_str());
        }
    }
    let mut ctrl_xnet_refs: BTreeSet<&str> = BTreeSet::new();
    for xn in &d.layout.xnets {
        if xn.nets.iter().any(|n| ctrl_nets.contains(n.as_str())) {
            for r in &xn.components {
                ctrl_xnet_refs.insert(r.as_str());
            }
        }
    }

    // Group component warnings by `(loc, category, desc)` so array/bundle lines stay concise.
    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum MissKind {
        Bypass,
        Crystal,
        SeriesCtrl,
    }
    let mut grouped: Vec<(Loc, MissKind, String, Vec<String>)> = Vec::new();
    let mut push_comp = |loc: &Loc, kind: MissKind, desc: String, r: &str| {
        if let Some(g) =
            grouped.iter_mut().find(|g| g.0.file == loc.file && g.0.line == loc.line && g.0.col == loc.col && g.1 == kind && g.2 == desc)
        {
            g.3.push(r.to_string());
        } else {
            grouped.push((loc.clone(), kind, desc, vec![r.to_string()]));
        }
    };

    for c in &d.comps {
        if !c.fitted || c.near_exempt || prox_refs.contains(c.ref_.as_str()) {
            continue;
        }
        if c.prefix == "C" {
            let across_rail_gnd = c.symbol_pins.len() == 2
                && c.pins.len() == 2
                && c.field("value").and_then(parse_farads).is_some_and(|f| f <= 1.000_001e-6)
                && ((is_power_rail(&c.pins[0].1) && is_zero_rail(&c.pins[1].1))
                    || (is_power_rail(&c.pins[1].1) && is_zero_rail(&c.pins[0].1)));
            if c.from_pins || across_rail_gnd {
                push_comp(&c.loc, MissKind::Bypass, comp_desc(c), &c.ref_);
                continue;
            }
        }
        if c.lib_id.contains("Crystal") {
            push_comp(&c.loc, MissKind::Crystal, comp_desc(c), &c.ref_);
            continue;
        }
        if c.symbol_pins.len() == 2 && ctrl_xnet_refs.contains(c.ref_.as_str()) {
            push_comp(&c.loc, MissKind::SeriesCtrl, comp_desc(c), &c.ref_);
        }
    }

    for (loc, kind, desc, refs) in grouped {
        let who = format_ref_group(&refs);
        let msg = match kind {
            MissKind::Bypass => {
                format!("{who} ({desc}): bypass capacitor has no `near` placement hint (add `near = 2.5mm`, `near = u`, or `near = false`)")
            }
            MissKind::Crystal => {
                format!("{who} ({desc}): crystal has no `near` placement hint (add `near = u` or `near(y, u, 3.0mm);`)")
            }
            MissKind::SeriesCtrl => format!(
                "{who} ({desc}): series passive on controlled-impedance line has no `near` placement hint (add `near = 2.0mm` or `near = u`)"
            ),
        };
        diags.push(Error::at(&loc, msg));
    }

    match level {
        HintLevel::Off => Ok(()),
        HintLevel::Warn => {
            d.warnings.extend(diags);
            Ok(())
        }
        HintLevel::Error => {
            if diags.is_empty() {
                Ok(())
            } else {
                Err(Error::many(diags))
            }
        }
    }
}
