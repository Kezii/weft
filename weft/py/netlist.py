"""Reads a KiCad netlist (kicadsexpr format) into plain structures."""
from dataclasses import dataclass, field

import sexpr as sx


@dataclass
class Comp:
    ref: str
    value: str
    footprint: str
    lib: str          # "Device:R"
    dnp: bool = False


@dataclass
class Net:
    name: str
    nodes: list = field(default_factory=list)   # [(ref, pin)]


def load(path):
    root = sx.load(path)
    comps = {}
    for c in sx.children(sx.child(root, 'components'), 'comp'):
        ls = sx.child(c, 'libsource')
        lib = f"{sx.value(ls, 'lib', '')}:{sx.value(ls, 'part', '')}" if ls else ''
        ref = sx.value(c, 'ref')
        dnp = any(sx.value(p, 'name') == 'dnp' for p in sx.children(c, 'property'))
        comps[ref] = Comp(ref, sx.value(c, 'value', ''), sx.value(c, 'footprint', ''), lib, dnp)
    nets = []
    for n in sx.children(sx.child(root, 'nets'), 'net'):
        net = Net(sx.value(n, 'name', ''))
        for node in sx.children(n, 'node'):
            net.nodes.append((sx.value(node, 'ref'), sx.value(node, 'pin')))
        nets.append(net)
    return comps, nets
