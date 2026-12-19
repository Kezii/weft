#!/usr/bin/env python3
"""kicad2weft: generates weft `part` definitions from KiCad symbols.

  kicad2weft.py [-s SOURCE ...] LIB:SYM [LIB:SYM ...] [-o parts.weft]
  kicad2weft.py -s schematic.kicad_sch --all [-o parts.weft]
  kicad2weft.py --lib Device [-o Device.weft]        (a whole library)

SOURCE: .kicad_sym, NICK=path.kicad_sym, or .kicad_sch (embedded symbols).
Without -s it uses the user's sym-lib-table and the system libraries.
"""
import argparse
import os
import re
import sys
from collections import OrderedDict

import symlib

DIRS = {
    'input': 'In', 'output': 'Out', 'bidirectional': 'Io', 'tri_state': 'Tri',
    'passive': 'Passive', 'free': 'Free', 'unspecified': 'Unspecified',
    'power_in': 'PowerIn', 'power_out': 'PowerOut', 'open_collector': 'Od',
    'open_emitter': 'Oe', 'no_connect': 'Nc',
}

IDENT = re.compile(r'[A-Za-z_][A-Za-z0-9_]*$')
KEYWORDS = {
    'part', 'pin', 'pins', 'alias', 'dir', 'module', 'interface', 'iface',
    'net', 'nc', 'use', 'as', 'bom', 'const', 'ends', 'polarized', 'fitted',
    'true', 'false', 'kicad', 'self', 'super', 'crate', 'Self',
}


def quote(s):
    s = (s.replace('\\', '\\\\').replace('"', '\\"')
          .replace('\n', '\\n').replace('\r', '\\r').replace('\t', '\\t'))
    return '"' + s + '"'


def tok(s):
    """An identifier if possible, an integer if numeric, a string otherwise."""
    if re.fullmatch(r'[1-9][0-9]*', s):
        return s
    if IDENT.match(s) and s not in KEYWORDS:
        return s
    return quote(s)


def _alias_cand(raw, is_full_pin):
    """Identifier alias for a `/` segment or non-identifier pin token:
    `~{CS}` -> `CS_N`, `RAS#` -> `RAS_N`, `IO_{0}` -> `IO0`, `TX1+`/`TX1-` -> `TX1_P`/`TX1_N`.
    """
    if not is_full_pin and IDENT.match(raw) and raw not in KEYWORDS:
        return raw
    norm = re.sub(r'_\{([A-Za-z0-9_]+)\}', r'\1', raw)
    m = re.fullmatch(r'~\{([A-Za-z_][A-Za-z0-9_]*)\}(_[0-9]+_*)?', norm)
    if m:
        cand = f'{m.group(1)}_N{m.group(2) or ""}'
    elif (m := re.fullmatch(r'([A-Za-z_][A-Za-z0-9_]*)#(_[0-9]+_*)?', norm)):
        cand = f'{m.group(1)}_N{m.group(2) or ""}'
    elif (m := re.fullmatch(r'([A-Za-z_][A-Za-z0-9_]*)([+-])(_[0-9]+_*)?', norm)):
        cand = f'{m.group(1)}_{"P" if m.group(2) == "+" else "N"}{m.group(3) or ""}'
    elif norm != raw and IDENT.match(norm):
        cand = norm
    else:
        return None
    return cand if IDENT.match(cand) and cand not in KEYWORDS else None


def part_name(lib_id):
    if ':' not in lib_id:
        raise ValueError(f'invalid symbol id "{lib_id}": expected "Library:Symbol"')
    name = re.sub(r'[^A-Za-z0-9_]', '_', lib_id.split(':', 1)[1])
    if not IDENT.match(name):
        name = '_' + name
    if name in KEYWORDS:
        name = name + '_'
    return name


def emit(lib, lib_id, out, name=None):
    sym = lib.get(lib_id)
    pins = symlib.pins(sym)
    uniq = []
    seen = set()
    for p in pins:
        if p['number'] in seen:
            continue
        seen.add(p['number'])
        uniq.append(p)

    # Group named pins per (name, unit, dir) so pins from distinct units of a
    # multi-unit symbol (e.g. dual flip-flop Q on unit 1 and unit 2) are never
    # collapsed onto one pin name and silently shorted together. Pins sharing a
    # name within the same unit (e.g. KiCad KLC stacked GND: one PowerIn, rest
    # Passive) keep their shared name so `u.GND` connects all of them.
    unnamed = OrderedDict()     # dir -> [numbers]
    grouped = OrderedDict()     # (name, unit, dir) -> [numbers]
    units_by_name = {}
    for p in uniq:
        d = DIRS.get(p['type'], 'Unspecified')
        if p['name'] in ('~', '', None) or p['name'] == p['number']:
            unnamed.setdefault(d, []).append(p['number'])
        else:
            n, u = p['name'], p['unit']
            grouped.setdefault((n, u, d), []).append(p['number'])
            units_by_name.setdefault(n, set()).add(u)

    # Reserve names that do not need disambiguation so suffixed names never
    # collide with an existing pin name on the same symbol.
    used_names = {n for (n, _u, _d) in grouped if len(units_by_name[n]) == 1}
    unit_names = {}             # (name, unit) -> final_name
    named = []                  # [(final_name, dir, [numbers])]
    for (n, u, d), nums in grouped.items():
        if len(units_by_name[n]) == 1:
            final = n
        else:
            final = unit_names.get((n, u))
            if final is None:
                cand = f'{n}_{u}'
                while cand in used_names:
                    cand += '_'
                used_names.add(cand)
                unit_names[(n, u)] = cand
                final = cand
        named.append((final, d, nums))

    out.write(f'part {name or part_name(lib_id)} = kicad "{lib_id}" {{\n')
    out.write(f'  prefix = {quote(symlib.prop(sym, "Reference", "U").rstrip("?"))};\n')
    for field, key in (('value', 'Value'), ('footprint', 'Footprint'), ('datasheet', 'Datasheet')):
        v = symlib.prop(sym, key)
        if v and v != '~':
            out.write(f'  {field} = {quote(v)};\n')
    for d, nums in unnamed.items():
        out.write(f'  pins {", ".join(tok(n) for n in nums)} : {d};\n')
    width = max((len(tok(n)) for (n, _, _) in named), default=0)
    for pin_name, d, nums in named:
        out.write(f'  pin {tok(pin_name):<{width}} = {", ".join(tok(n) for n in nums)} : {d};\n')

    # Unpack unambiguous `/`-separated multifunction pin names, active-low
    # (`~{CS}`, `RAS#` -> `CS_N`, `RAS_N`), subscript (`IO_{0}` -> `IO0`), and
    # differential (`TX1+`/`TX1-` -> `TX1_P`/`TX1_N`) tokens into explicit
    # `alias` declarations; document collisions as comments.
    distinct_pin_names = list(OrderedDict.fromkeys(pn for (pn, _, _) in named))
    exact_names = set(distinct_pin_names) | {str(p['number']) for p in uniq}
    pin_segs = OrderedDict()
    seg_pins = OrderedDict()
    for pn in distinct_pin_names:
        parts = pn.split('/') if '/' in pn else [pn]
        is_full = '/' not in pn
        segs = []
        for raw in parts:
            cand = _alias_cand(raw, is_full)
            if cand and cand not in segs:
                segs.append(cand)
        if segs:
            pin_segs[pn] = segs
            for s in segs:
                seg_pins.setdefault(s, []).append(pn)
    for pn, segs in pin_segs.items():
        unamb = [s for s in segs if s not in exact_names and len(seg_pins[s]) == 1]
        if unamb:
            out.write(f'  alias {", ".join(unamb)} = {tok(pn)};\n')
    for s, pns in seg_pins.items():
        if s in exact_names:
            out.write(f'  // skipped alias {s} on {", ".join(quote(p) for p in pns)}: already a pin name\n')
        elif len(pns) > 1:
            out.write(f'  // ambiguous alias: {s} ({", ".join(quote(p) for p in pns)})\n')
            out.write(f'  //   alias {s} = {quote(pns[0])};\n')

    # A diode: two pins, named A and K. Its forward direction is A -> K, so a
    # chain places it without guessing, and it has to name its ends there.
    if len(uniq) == 2 and {p['name'] for p in uniq} == {'A', 'K'}:
        out.write('  polarized = true;\n')
        out.write('  ends = (A, K);\n')
    out.write('}\n\n')


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('-s', '--source', action='append', default=[])
    ap.add_argument('--all', action='store_true', help='every symbol embedded in the .kicad_sch sources')
    ap.add_argument('--lib', help='every symbol of a library (nickname)')
    ap.add_argument('-o', '--out')
    ap.add_argument('symbols', nargs='*')
    args = ap.parse_args()
    try:
        lib = symlib.SymbolLib(args.source, prog='kicad2weft')
    except KeyError as e:
        sys.exit(f'kicad2weft: {e.args[0]}')
    ids = list(args.symbols)
    if args.all:
        ids += [k for k in lib.embedded if not k.startswith('power:')]
    if args.lib:
        try:
            ids += [f'{args.lib}:{n}' for n in lib.names(args.lib)]
        except KeyError as e:
            sys.exit(f'kicad2weft: {e.args[0]}')
    # write a temporary file, then rename: an interrupted conversion leaves no
    # half file, and two processes converting the same library don't collide
    tmp = f'{args.out}.{os.getpid()}.tmp' if args.out else None
    out = open(tmp, 'w', encoding='utf-8') if tmp else sys.stdout
    out.write('// Generated by kicad2weft. Do not edit: regenerate from the symbol.\n\n')
    used = set()
    skipped = 0
    for lib_id in ids:
        try:
            name = part_name(lib_id)
            while name in used:
                name += '_'
            used.add(name)
            emit(lib, lib_id, out, name)
        except (KeyError, ValueError, IndexError) as e:
            skipped += 1
            out.write(f'// {lib_id}: skipped ({e})\n\n')
    if tmp:
        out.close()
        os.replace(tmp, args.out)
    if skipped:
        print(f'kicad2weft: {skipped} symbols skipped', file=sys.stderr)


if __name__ == '__main__':
    main()
