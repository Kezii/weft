//! Electrical & connectivity checks: unconnected pins, `nc` conflicts, and
//! per-net pin direction rules.

use super::Elab;
use crate::diag::{Error, Result};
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
}
