#!/usr/bin/env python3
"""ir2sch: weft IR JSON -> .kicad_sch

  ir2sch.py IR.json -o OUT.kicad_sch [-s SOURCE ...] [--root ROOT.kicad_sch]

The schematic is not meant to be read: it exists to talk to KiCad. Symbols on a
grid, no wires, one label on every connected pin, a no-connect flag on `nc`
pins. Nets that are ports of the top module get hierarchical labels, so the
file can be used as a sheet of a hand-drawn KiCad schematic.

--root: the KiCad root schematic that uses OUT as a sheet. Symbol instances are
then written for the sheet path(s) found in the root, so references survive
when KiCad opens the hierarchy.

SOURCE as in kicad2weft (.kicad_sym, .kicad_sch, or NICK=path.kicad_sym).
"""
import argparse
import hashlib
import json
import os
import sys
import uuid as uuidlib

import sexpr as sx
import symlib

A = sx.Atom
GRID = 2.54
MARGIN = 12.7          # room around each symbol for labels
ROW_WIDTH = 400.0


def uid(*parts):
    """Deterministic UUID: same source, same schematic."""
    h = hashlib.sha1('/'.join(parts).encode()).digest()
    return str(uuidlib.UUID(bytes=h[:16], version=5))


def snap(v):
    return round(round(v / GRID) * GRID, 4)


def font():
    return [A('effects'), [A('font'), [A('size'), 1.27, 1.27]]]


def hidden():
    return [A('effects'), [A('font'), [A('size'), 1.27, 1.27]], [A('hide'), A('yes')]]


def bbox(pins):
    xs = [p['x'] for p in pins] or [0.0]
    ys = [-p['y'] for p in pins] or [0.0]      # symbol y points up, sheet y points down
    return min(xs), min(ys), max(xs), max(ys)


def label(kind, name, x, y, pin_angle, key):
    # the label points away from the body: opposite to the pin direction
    a = (pin_angle + 180) % 360
    justify = [A('justify'), A('left'), A('bottom')] if a in (0, 90) else [A('justify'), A('right'), A('bottom')]
    eff = font()
    eff.append(justify)
    node = [A(kind), name]
    if kind == 'hierarchical_label':
        node.append([A('shape'), A('passive')])
    node += [[A('at'), x, y, a], [A('fields_autoplaced'), A('yes')], eff, [A('uuid'), uid(key, kind)]]
    return node


def sheet_paths(root_path, out_path):
    """Instance paths ("/root-uuid/sheet-uuid/...") under which `out_path` is
    used in the hierarchy that starts at `root_path`."""
    target = os.path.realpath(out_path)
    found = []

    def walk(sch_path, prefix, depth):
        if depth > 16:
            return
        root = sx.load(sch_path)
        if depth == 0:
            prefix = '/' + sx.value(root, 'uuid')
        base = os.path.dirname(sch_path)
        for sheet in sx.children(root, 'sheet'):
            props = {p[1]: p[2] for p in sx.children(sheet, 'property')}
            f = props.get('Sheetfile') or props.get('Sheet file')
            if not f:
                continue
            path = f'{prefix}/{sx.value(sheet, "uuid")}'
            full = os.path.realpath(os.path.join(base, f))
            if full == target:
                found.append(path)
            elif os.path.exists(full):
                walk(full, path, depth + 1)

    walk(root_path, '', 0)
    return found


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('ir')
    ap.add_argument('-o', '--out', required=True)
    ap.add_argument('-s', '--source', action='append', default=[])
    ap.add_argument('--root')
    args = ap.parse_args()

    ir = json.load(open(args.ir))
    lib = symlib.SymbolLib(args.source)
    stem = os.path.splitext(os.path.basename(args.out))[0]
    sheet_uuid = uid(stem, 'root')

    if args.root:
        project = os.path.splitext(os.path.basename(args.root))[0]
        paths = sheet_paths(args.root, args.out)
        if not paths:
            sys.exit(f'ir2sch: {args.root} has no sheet that uses {args.out}\n'
                     f'  add a hierarchical sheet with file "{os.path.relpath(args.out, os.path.dirname(args.root))}"'
                     f' in KiCad, then build again')
        if len(paths) > 1:
            print(f'ir2sch: {args.out} is used {len(paths)} times; designators will repeat across copies',
                  file=sys.stderr)
    else:
        project = stem
        paths = ['/' + sheet_uuid]

    symbols = {}
    for c in ir['components']:
        if c['lib_id'] not in symbols:
            try:
                symbols[c['lib_id']] = lib.get(c['lib_id'])
            except KeyError as e:
                sys.exit(f"ir2sch: {c['ref']}: {e.args[0]}")

    # the pins of the weft part must be those of the KiCad symbol
    for c in ir['components']:
        sym_nums = {p['number'] for p in symlib.pins(symbols[c['lib_id']])}
        ir_nums = {p[0] for p in c['symbol_pins']}
        if sym_nums != ir_nums:
            sys.exit(f"ir2sch: {c['ref']} ({c['lib_id']}): the weft part's pins do not match the KiCad symbol\n"
                     f"  only in weft: {sorted(ir_nums - sym_nums)}\n"
                     f"  only in the symbol: {sorted(sym_nums - ir_nums)}\n"
                     f"  regenerate the part with `weft import` or `weft lib sync`")

    ports = set(ir.get('ports', []))
    items = []
    x0, y0, row_h = 25.4, 25.4, 0.0
    for c in ir['components']:
        sym = symbols[c['lib_id']]
        pins = symlib.pins(sym)
        units = sorted({p['unit'] for p in pins if p['unit'] > 0}) or [1]
        for unit in units:
            upins = [p for p in pins if p['unit'] in (0, unit)]
            bx0, by0, bx1, by1 = bbox(upins)
            w, h = bx1 - bx0 + 2 * MARGIN, by1 - by0 + 2 * MARGIN
            if x0 + w > ROW_WIDTH and x0 > 25.4:
                x0, y0, row_h = 25.4, y0 + row_h, 0.0
            ox, oy = snap(x0 + MARGIN - bx0), snap(y0 + MARGIN - by0)
            x0 += w
            row_h = max(row_h, h)

            # UUIDs follow the designator: weft.lock keeps it stable, so the
            # PCB stays linked when the source is reordered.
            key = f"{c['ref']}#{unit}"
            props = [
                ('Reference', c['ref'], False),
                ('Value', c['value'] or symlib.prop(sym, 'Value'), False),
                ('Footprint', c['footprint'], True),
                ('Datasheet', c['fields'].get('datasheet', ''), True),
            ]
            props += [(k, v, True) for k, v in c['fields'].items() if k != 'datasheet']
            node = [A('symbol'), [A('lib_id'), c['lib_id']], [A('at'), ox, oy, 0], [A('unit'), unit],
                    [A('exclude_from_sim'), A('no')], [A('in_bom'), A('yes')], [A('on_board'), A('yes')],
                    [A('dnp'), A('no')], [A('uuid'), uid(key)]]
            for i, (k, v, hide) in enumerate(props):
                node.append([A('property'), k, v, [A('at'), ox, oy + 2.54 * (i - 2), 0], hidden() if hide else font()])
            for p in upins:
                node.append([A('pin'), p['number'], [A('uuid'), uid(key, 'pin', p['number'])]])
            inst = [A('project'), project]
            for path in paths:
                inst.append([A('path'), path, [A('reference'), c['ref']], [A('unit'), unit]])
            node.append([A('instances'), inst])
            items.append(node)

            for p in upins:
                px, py = round(ox + p['x'], 4), round(oy - p['y'], 4)
                net = c['pins'].get(p['number'])
                if net is not None:
                    kind = 'hierarchical_label' if net in ports else 'label'
                    items.append(label(kind, net, px, py, p['angle'], f"{key}/{p['number']}"))
                elif p['number'] in c['nc']:
                    items.append([A('no_connect'), [A('at'), px, py], [A('uuid'), uid(key, 'nc', p['number'])]])

    width = max(ROW_WIDTH + 50, 297)
    height = max(y0 + row_h + 50, 210)
    sch = [A('kicad_sch'), [A('version'), A('20250114')], [A('generator'), 'weft'],
           [A('generator_version'), '0'], [A('uuid'), sheet_uuid],
           [A('paper'), 'User', round(width, 1), round(height, 1)],
           [A('title_block'), [A('title'), f"{stem} (generated by weft: do not edit)"]],
           [A('lib_symbols')] + list(symbols.values())]
    sch += items
    if not args.root:
        sch.append([A('sheet_instances'), [A('path'), '/', [A('page'), '1']]])
    sch.append([A('embedded_fonts'), A('no')])
    with open(args.out, 'w', encoding='utf-8') as f:
        f.write(sx.dumps(sch) + '\n')


if __name__ == '__main__':
    main()
