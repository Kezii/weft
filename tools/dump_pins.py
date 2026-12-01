"""Dump the pins (number, name, electrical type, alternate functions) of a KiCad symbol.

  dump_pins.py LIB.kicad_sym SYMBOL
"""
import re, sys

def tokenize(s):
    return re.findall(r'\(|\)|"(?:[^"\\]|\\.)*"|[^\s()]+', s)

def parse(tokens):
    stack, cur = [], []
    for t in tokens:
        if t == '(':
            stack.append(cur); cur = []
        elif t == ')':
            node = cur; cur = stack.pop(); cur.append(node)
        else:
            cur.append(t.strip('"'))
    return cur

def find_symbol(lib, name):
    for n in lib:
        if isinstance(n, list) and n[:2] == ['symbol', name]:
            return n

def pins(sym):
    out = []
    def walk(n):
        if isinstance(n, list):
            if n and n[0] == 'pin':
                d = {'type': n[1], 'alt': []}
                for c in n[2:]:
                    if isinstance(c, list):
                        if c[0] == 'name': d['name'] = c[1]
                        if c[0] == 'number': d['number'] = c[1]
                        if c[0] == 'alternate': d['alt'].append((c[1], c[2]))
                out.append(d)
            else:
                for c in n: walk(c)
    walk(sym)
    return out

lib = parse(tokenize(open(sys.argv[1]).read()))[0]
sym = find_symbol(lib, sys.argv[2])
for p in sorted(pins(sym), key=lambda p: int(p['number']) if p['number'].isdigit() else 0):
    alts = ' '.join(a for a, _ in p['alt'])
    print(f"{p['number']:>3} {p['name']:<14} {p['type']:<13} {alts}")
