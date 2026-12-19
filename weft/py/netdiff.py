#!/usr/bin/env python3
"""netdiff: compares two KiCad netlists (kicadsexpr) up to naming.

  netdiff.py A.net B.net [--names] [--no-footprint] [--strict-pins]

Two netlists are equal if there is a mapping between components (same part,
value, footprint) that sends every net of A to a net of B with the same pins.
Designators and net names do not matter; with --names the names of declared
nets are compared too (not the automatic ones).

Algorithm: colour refinement (Weisfeiler-Lehman) on the bipartite
component/net graph. Initial component colours = (part, value, footprint);
at each round a net takes its colour from the multiset of (component colour,
pin) it connects, and a component from the multiset of (pin, net colour). If
the final colour multisets match, the netlists are equivalent. The test cannot
tell apart some highly symmetric graphs, which do not occur in circuits.

Symmetric two-terminal parts (R, C, L, ferrite) have interchangeable pins: swapping R.1 and R.2 is not a difference (--strict-pins
disables this).

Exits with 0 when equal, 1 when different.
"""
import argparse
import hashlib
import re
import sys
from collections import Counter, defaultdict

import netlist

# Only parts that are symmetric whatever is fitted. Not D_TVS: the symbol is
# drawn bidirectional, but it is often used for unidirectional parts (SMF5.0A),
# where swapping the pins shorts the rail.
SYMMETRIC = re.compile(r'^Device:(R|R_Small|C|C_Small|L|L_Small|FerriteBead|FerriteBead_Small)$')

# 'm' stays milli ('10m' is 0.01, never 10 meg): reading it loosely could make
# different values compare equal, so the ambiguity is left alone on purpose.
# Both micro signs are accepted: '\u00b5' MICRO SIGN and '\u03bc' GREEK SMALL LETTER MU.
PREFIX = {'p': 1e-12, 'n': 1e-9, 'u': 1e-6, 'µ': 1e-6, 'μ': 1e-6, 'm': 1e-3,
          '': 1.0, 'k': 1e3, 'K': 1e3, 'M': 1e6, 'G': 1e9}


def norm_lib(lib_id, strict_lib=False):
    """Stock KiCad graphical `_Small` variants (`Device:C_Small` == `Device:C`)."""
    if not strict_lib and lib_id.startswith('Device:') and lib_id.endswith('_Small'):
        return lib_id[:-6]
    return lib_id


def norm_value(v):
    """'4.7k' == '4k7' == '4700' == '4.7kΩ'; '4R7' == '4.7'; '100nF' == '100n' == '0.1µF'."""
    t = v.strip()
    m = re.fullmatch(r'(\d+)(?:\.(\d+))?([pnuµμmRrkKMG]?)(\d*)([A-Za-zΩ\u2126]*)', t)
    if m:
        ip, fp, pre, tail, unit = m.groups()
        if fp and tail:
            return t
        if pre in ('R', 'r') and unit == 'R':
            return t
        if unit in ('', 'F', 'H', 'Ω', '\u2126', 'R', 'ohm', 'Ohm', 'OHM', 'V', 'A', 'W', 'Hz'):
            num = float(f'{ip}.{fp or tail or 0}') * PREFIX.get(pre, 1.0)
            return f'{num:.6g}'
    return t


def h(x):
    return hashlib.sha1(repr(x).encode()).hexdigest()[:16]


class Graph:
    def __init__(self, path, use_fp, strict, strict_lib=False):
        self.comps, self.nets = netlist.load(path)
        self.use_fp = use_fp
        self.strict = strict
        self.strict_lib = strict_lib

    def pin_key(self, ref, pin):
        if not self.strict and SYMMETRIC.match(self.comps[ref].lib):
            return '*'
        return pin

    def initial(self, ref):
        c = self.comps[ref]
        return h((norm_lib(c.lib, self.strict_lib), norm_value(c.value), c.footprint if self.use_fp else '', c.dnp))

    def describe(self, ref):
        c = self.comps[ref]
        part = c.lib.split(':')[-1]
        dnp = ' DNP' if c.dnp else ''
        return f'{ref}({part}{dnp})' if c.value in (part, '') else f'{ref}({part} {c.value}{dnp})'


def refine(graphs, rounds=None):
    """Refines all netlists in parallel: same colours = same structure.

    Also returns the net colours of the first round: they depend only on the
    pins a net touches directly, so they point at *where* a difference is (in
    later rounds a local difference spreads to every net).
    """
    if rounds is None:
        rounds = max(12, max((len(g.comps) + len(g.nets) for g in graphs), default=0) + 1)
    ccol = [{r: g.initial(r) for r in g.comps} for g in graphs]
    ncol = [None] * len(graphs)
    first = None
    prev = None
    for _ in range(rounds):
        for i, g in enumerate(graphs):
            ncol[i] = [h(sorted((ccol[i][r], g.pin_key(r, p)) for r, p in n.nodes)) for n in g.nets]
            by_comp = defaultdict(list)
            for ni, n in enumerate(g.nets):
                for r, p in n.nodes:
                    by_comp[r].append((g.pin_key(r, p), ncol[i][ni]))
            ccol[i] = {r: h((ccol[i][r], sorted(by_comp[r]))) for r in g.comps}
        if first is None:
            first = [list(n) for n in ncol]
        sig = tuple(len(set(c.values())) + len(set(n)) for c, n in zip(ccol, ncol))
        if sig == prev:
            break
        prev = sig
    return ccol, ncol, first


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('a')
    ap.add_argument('b')
    ap.add_argument('--names', action='store_true', help='also compare the names of declared nets')
    ap.add_argument('--no-footprint', action='store_true')
    ap.add_argument('--strict-pins', action='store_true')
    ap.add_argument('--strict-lib', action='store_true', help='do not equate Device:*_Small symbols with Device:*')
    args = ap.parse_args()

    def open_graph(path):
        try:
            return Graph(path, not args.no_footprint, args.strict_pins, args.strict_lib)
        except OSError as e:
            sys.exit(f'netdiff: cannot read {path}: {e.strerror or e}')
        except ValueError as e:                       # malformed S-expressions
            sys.exit(f'netdiff: {path}: {e}')

    ga = open_graph(args.a)
    gb = open_graph(args.b)
    ok = True

    # 1. components
    ia = Counter(ga.initial(r) for r in ga.comps)
    ib = Counter(gb.initial(r) for r in gb.comps)
    if ia != ib:
        ok = False
        print('COMPONENTS DIFFER')
        desc = {}
        for g in (ga, gb):
            for r, c in g.comps.items():
                dnp = ' [DNP]' if c.dnp else ''
                lib = norm_lib(c.lib, g.strict_lib)
                desc[g.initial(r)] = f'{lib} {c.value!r} {c.footprint if g.use_fp else ""}{dnp}'.rstrip()
        for k in sorted(set(ia) | set(ib), key=lambda k: desc[k]):
            if ia[k] != ib[k]:
                print(f'  {ia[k]:3d} vs {ib[k]:3d}  {desc[k]}')

    # 2. connections
    ccol, ncol, first = refine([ga, gb])
    if Counter(ncol[0]) != Counter(ncol[1]):
        ok = False
        print('NETS DIFFER')
        ca, cb = Counter(first[0]), Counter(first[1])
        if ca == cb:
            print('  (every net has the same pins, but the overall structure differs:'
                  ' identical components swapped between nets)')
        for label, g, cols, other in (('only in A', ga, first[0], cb), ('only in B', gb, first[1], ca)):
            left = Counter(other)
            for n, col in zip(g.nets, cols):
                if left[col] > 0:
                    left[col] -= 1
                    continue
                nodes = ' '.join(f'{g.describe(r)}.{p}' for r, p in n.nodes)
                print(f'  {label}: {n.name:28s} {nodes}')

    # 3. names (optional)
    if ok and args.names:
        def names(g, cols):
            out = defaultdict(Counter)
            for n, col in zip(g.nets, cols):
                base = n.name.rsplit('/', 1)[-1]
                if not base.startswith(('Net-(', 'unconnected-(')):
                    out[col][n.name.lstrip('/')] += 1
            return out
        na, nb = names(ga, ncol[0]), names(gb, ncol[1])
        for col in set(na) | set(nb):
            if na.get(col, Counter()) != nb.get(col, Counter()):
                ok = False
                print(f'NAME DIFFERS: {sorted(na.get(col, Counter()).elements())} vs {sorted(nb.get(col, Counter()).elements())}')

    if ok:
        print(f'equal: {len(ga.comps)} components, {len(ga.nets)} nets')
    sys.exit(0 if ok else 1)


if __name__ == '__main__':
    main()
