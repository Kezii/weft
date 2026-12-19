//! Disjoint-set union-find for electrical nets and deterministic net naming.

use crate::ast::VRange;
use crate::diag::Loc;
use crate::elab::resolve::DefId;

#[derive(Clone)]
/// A candidate name for a net; the smallest `(depth, weak, order)` wins:
/// the outermost scope, then a real name (net, port) over a pin reference
/// (`j.tx1`), then the first one met.
pub(crate) struct NameCand {
    pub(crate) depth: usize,
    pub(crate) weak: bool,
    pub(crate) order: usize,
    pub(crate) name: String,
}

impl NameCand {
    fn key(&self) -> (usize, bool, usize) {
        (self.depth, self.weak, self.order)
    }
}

pub(crate) struct Nets {
    pub(crate) parent: Vec<usize>,
    pub(crate) cand: Vec<Option<NameCand>>,
    pub(crate) explicit: Vec<bool>,
    pub(crate) implicit_loc: Vec<Option<(String, Loc)>>,
    /// Declared rail operating voltages `(vrange, origin_label)` per net root.
    pub(crate) rail_v: Vec<Vec<(VRange, String)>>,
    /// Assigned `netclass` definitions per net root.
    pub(crate) netclass: Vec<Vec<(DefId, Loc)>>,
    /// Single-ended target impedances (Ohms) per net root.
    pub(crate) se_ohm: Vec<Vec<(f64, Loc)>>,
    /// Differential target impedances (Ohms) per net root.
    pub(crate) diff_ohm: Vec<Vec<(f64, Loc)>>,
}

impl Nets {
    pub(crate) fn new() -> Self {
        Nets {
            parent: Vec::new(),
            cand: Vec::new(),
            explicit: Vec::new(),
            implicit_loc: Vec::new(),
            rail_v: Vec::new(),
            netclass: Vec::new(),
            se_ohm: Vec::new(),
            diff_ohm: Vec::new(),
        }
    }

    pub(crate) fn new_net(&mut self) -> usize {
        self.parent.push(self.parent.len());
        self.cand.push(None);
        self.explicit.push(false);
        self.implicit_loc.push(None);
        self.rail_v.push(Vec::new());
        self.netclass.push(Vec::new());
        self.se_ohm.push(Vec::new());
        self.diff_ohm.push(Vec::new());
        self.parent.len() - 1
    }

    pub(crate) fn find(&mut self, mut a: usize) -> usize {
        while self.parent[a] != a {
            self.parent[a] = self.parent[self.parent[a]];
            a = self.parent[a];
        }
        a
    }

    pub(crate) fn union(&mut self, a: usize, b: usize) {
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
        let extra = std::mem::take(&mut self.rail_v[rb]);
        self.rail_v[ra].extend(extra);
        let extra_nc = std::mem::take(&mut self.netclass[rb]);
        for item in extra_nc {
            if !self.netclass[ra].iter().any(|(id, _)| *id == item.0) {
                self.netclass[ra].push(item);
            }
        }
        let extra_se = std::mem::take(&mut self.se_ohm[rb]);
        self.se_ohm[ra].extend(extra_se);
        let extra_df = std::mem::take(&mut self.diff_ohm[rb]);
        self.diff_ohm[ra].extend(extra_df);
    }

    pub(crate) fn set_rail_voltage(&mut self, a: usize, vr: VRange, origin: String) {
        let r = self.find(a);
        self.rail_v[r].push((vr, origin));
    }

    pub(crate) fn set_netclass(&mut self, a: usize, cid: DefId, loc: Loc) {
        let r = self.find(a);
        if !self.netclass[r].iter().any(|(id, _)| *id == cid) {
            self.netclass[r].push((cid, loc));
        }
    }

    pub(crate) fn set_se_impedance(&mut self, a: usize, ohms: f64, loc: Loc) {
        let r = self.find(a);
        self.se_ohm[r].push((ohms, loc));
    }

    pub(crate) fn set_diff_impedance(&mut self, a: usize, ohms: f64, loc: Loc) {
        let r = self.find(a);
        self.diff_ohm[r].push((ohms, loc));
    }

    pub(crate) fn name(&mut self, a: usize, depth: usize, order: usize, name: String) {
        self.cand(a, NameCand { depth, weak: false, order, name });
    }

    /// A name taken from a pin reference: used when nothing better names the net.
    pub(crate) fn name_weak(&mut self, a: usize, depth: usize, order: usize, name: String) {
        self.cand(a, NameCand { depth, weak: true, order, name });
    }

    fn cand(&mut self, a: usize, c: NameCand) {
        let r = self.find(a);
        match &self.cand[r] {
            Some(old) if old.key() <= c.key() => {}
            _ => self.cand[r] = Some(c),
        }
    }

    pub(crate) fn mark_explicit(&mut self, a: usize) {
        let r = self.find(a);
        self.explicit[r] = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn union_prefers_outermost_and_strong_names() {
        let mut nets = Nets::new();
        let a = nets.new_net();
        let b = nets.new_net();
        nets.name_weak(a, 0, 1, "j.CC1".into());
        nets.name(b, 0, 2, "CC1".into());
        nets.union(a, b);
        let r = nets.find(a);
        assert_eq!(nets.cand[r].as_ref().unwrap().name, "CC1");

        let c = nets.new_net();
        nets.name(c, 1, 0, "sub.SIG".into());
        nets.union(a, c);
        let r = nets.find(c);
        assert_eq!(nets.cand[r].as_ref().unwrap().name, "CC1");
    }
}
