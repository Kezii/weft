//! Stable component identities (for `weft.lock` and KiCad sheet UUIDs)
//! and designator allocation.

use super::{Arg0, Elab, Inst};
use crate::elab::ir::split_ref;
use std::collections::{BTreeSet, HashMap};

impl Elab<'_> {
    /// A stable identity per component, independent of source order:
    /// `<module path>/<name>` for named components, otherwise
    /// `<module path>/<prefix>(<nets it touches>)`, the nets named as the
    /// module sees them (port, then local net, then `u.PIN` of a named
    /// component, else `_`). Twins get `[value]`, then `#n` in source order.
    pub(crate) fn identities(&mut self) -> Vec<String> {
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
        let values: Vec<String> = self.comps.iter().map(|c| c.part.field("value").unwrap_or("").replace(['\r', '\n'], " ")).collect();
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
                        .map(|x| match x {
                            Arg0::Net(net) => {
                                let r = self.nets.find(*net);
                                labels.get(&(parent, r)).cloned().unwrap_or_else(|| "_".into())
                            }
                            Arg0::Comp(ci) => {
                                self.scopes[parent].comps.iter().find(|(_, c)| c == ci).map_or_else(|| "_".into(), |(name, _)| name.clone())
                            }
                            Arg0::Val(v) => v.replace(['\r', '\n', ' '], "_"),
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
    pub(crate) fn designators(&self, keys: &[String]) -> (Vec<String>, Vec<(String, String)>, Vec<String>) {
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
}

/// Makes keys unique: twins get `extra(i)`, then `#n` in order (avoiding
/// collisions with any key that already exists).
pub(crate) fn untwin(keys: &mut [String], extra: impl Fn(usize) -> String) {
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
    let mut used: BTreeSet<String> = keys.iter().filter(|k| c[*k] == 1).cloned().collect();
    let mut seen: HashMap<String, usize> = HashMap::new();
    for k in keys.iter_mut() {
        if c[k] > 1 {
            let base = k.clone();
            let n = seen.entry(base.clone()).or_default();
            loop {
                *n += 1;
                let cand = format!("{base}#{n}");
                if used.insert(cand.clone()) {
                    *k = cand;
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untwin_avoids_existing_hash_suffix_collisions() {
        let mut keys = vec!["R(A,B)".into(), "R(A,B)".into(), "R(A,B)#1".into()];
        untwin(&mut keys, |_| String::new());
        let unique: BTreeSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), 3, "keys must remain unique: {keys:?}");
    }
}
