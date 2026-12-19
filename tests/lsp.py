#!/usr/bin/env python3
"""Drives `weft lsp` like an editor would and checks its diagnostics.

Usage: tests/lsp.py WEFT_BINARY REPO_ROOT. Exits 1 on the first failure.
"""
import json, pathlib, signal, subprocess, sys

weft, root = sys.argv[1], pathlib.Path(sys.argv[2]).resolve()
p = subprocess.Popen([weft, 'lsp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
seq = 0
# never hang the test suite (generous: the first use of a KiCad library
# converts it, a few seconds each)
signal.signal(signal.SIGALRM, lambda *_: sys.exit('FAIL  lsp: timed out after 180 s'))
signal.alarm(180)


def send(method, params, request=False):
    global seq
    msg = {'jsonrpc': '2.0', 'method': method, 'params': params}
    if request:
        seq += 1
        msg['id'] = seq
    body = json.dumps(msg).encode()
    p.stdin.write(b'Content-Length: %d\r\n\r\n' % len(body) + body)
    p.stdin.flush()


def recv():
    n = 0
    while True:
        line = p.stdout.readline()
        if not line:
            sys.exit('lsp: server closed the connection')
        line = line.strip()
        if not line:
            break
        k, v = line.split(b':', 1)
        if k.lower() == b'content-length':
            n = int(v)
    return json.loads(p.stdout.read(n))


def diagnostics(path):
    """The next diagnostics published for `path`."""
    uri = path.as_uri()
    while True:
        m = recv()
        if m.get('method') == 'textDocument/publishDiagnostics' and m['params']['uri'] == uri:
            return [(d['range']['start']['line'] + 1, d['message']) for d in m['params']['diagnostics']]


def expect(name, got, lines):
    """`got`: (line, message) pairs; `lines`: the expected lines, in order."""
    if sorted({l for l, _ in got}) != lines:
        print(f'FAIL  lsp: {name}: expected errors on lines {lines}, got {got}')
        sys.exit(1)
    print(f'ok    lsp: {name}')


send('initialize', {'processId': None, 'rootUri': root.as_uri(), 'capabilities': {}}, request=True)
assert 'capabilities' in recv()['result']
send('initialized', {})

usb = root / 'examples/usb_c/usb_c.weft'
text = usb.read_text()
doc = {'uri': usb.as_uri(), 'languageId': 'weft', 'version': 1, 'text': text}
send('textDocument/didOpen', {'textDocument': doc})
expect('a valid file has no errors', diagnostics(usb), [])

typo = text.replace('u.VDD5 ~ vbus;', 'u.VDD5 ~ vbuss;')
line = typo[: typo.index('vbuss')].count('\n') + 1
send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 2}, 'contentChanges': [{'text': typo}]})
expect('an unsaved typo is reported on its line', diagnostics(usb), [line])

send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 3}, 'contentChanges': [{'text': text}]})
expect('fixing it clears the error', diagnostics(usb), [])

flat = root / 'examples/kicad_project_integration/dcdc/flat.weft'
ftext = flat.read_text()
send('textDocument/didOpen', {'textDocument': {'uri': flat.as_uri(), 'languageId': 'weft', 'version': 1, 'text': ftext}})
expect('a file outside the main source is checked on its own', diagnostics(flat), [])
broken = ftext.replace('Header2("VIN 12V");', 'Header2("VIN 12V);\n  j9 = Header2(;')
lines = [broken[: broken.index(s)].count('\n') + 1 for s in ('("VIN 12V)', '(;')]
send('textDocument/didChange', {'textDocument': {'uri': flat.as_uri(), 'version': 2}, 'contentChanges': [{'text': broken}]})
expect('several syntax errors at once', diagnostics(flat), sorted(set(lines)))

# ---- completion and hover


def response():
    while True:
        m = recv()
        if 'id' in m and m.get('id') == seq:
            return m.get('result')


def edit_at(anchor, typed):
    """usb_c.weft with a new line `typed` after the line containing `anchor`;
    returns the position at the end of the typed text."""
    lines = text.split('\n')
    i = next(k for k, l in enumerate(lines) if anchor in l) + 1
    lines.insert(i, typed)
    new = '\n'.join(lines)
    send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 10}, 'contentChanges': [{'text': new}]})
    return new, {'line': i, 'character': len(typed)}


def complete(anchor, typed):
    _, pos = edit_at(anchor, typed)
    send('textDocument/completion', {'textDocument': {'uri': usb.as_uri()}, 'position': pos}, request=True)
    r = response()
    items = r['items'] if isinstance(r, dict) else (r or [])
    return {i['label'] for i in items}


def hover(anchor, needle, offset=0):
    lines = text.split('\n')
    i = next(k for k, l in enumerate(lines) if anchor in l)
    col = lines[i].index(needle) + offset
    send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 11}, 'contentChanges': [{'text': text}]})
    send('textDocument/hover', {'textDocument': {'uri': usb.as_uri()}, 'position': {'line': i, 'character': col}}, request=True)
    r = response()
    return r['contents']['value'] if r else ''


def has(name, got, want):
    missing = [w for w in want if w not in got]
    if missing:
        print(f'FAIL  lsp: {name}: missing {missing}; got {sorted(got)[:40]}')
        sys.exit(1)
    print(f'ok    lsp: {name}')


has('pins and interfaces after `u.`', complete('u.VDD5 ~ vbus;', '  u.'), ['VDD5', 'DIR', 'i2c', 'host_tx', '["INT_N/OUT3"]'])
has('signals after `mux.i2c.`', complete('j = UsbC();', '  mux.i2c.'), ['scl', 'sda'])
has('signals of a bundle port', complete('a -- C(100nF) -- b;', '  a.'), ['p', 'n'])
has('names in a module body', complete('u.VDD5 ~ vbus;', '  v'), ['vbus', 'v3v3', 'u', 'R', 'C', 'Smf5v0a', 'net'])
has('fields in a part call', complete('u.VDD5 ~ vbus;', '  v3v3 -- R(10k, '), ['footprint', 'value'])
has('libraries after `use kicad::`', complete('use std::iface', 'use kicad::Dev'), ['Device', 'Connector', 'easyeda2kicad'])
has('symbols after `use kicad::Device::`', complete('use std::iface', 'use kicad::Device::'), ['R', 'C', 'D_TVS'])
has('fields and keywords in a part body', complete('part UsbC = USB_C_Receptacle {', '  '), ['footprint', 'pin', 'iface'])
has('directions in a pin declaration', complete('part UsbC = USB_C_Receptacle {', '  pin X = 1 : '), ['Passive', 'In'])
has('footprints in a string', complete('part UsbC = USB_C_Receptacle {', '  footprint = "Connector_USB:USB_C_Receptacle_Molex'),
    ['Connector_USB:USB_C_Receptacle_Molex_105450-0101'])
has('KiCad symbols in `kicad "`', complete('use std::iface', 'part X = kicad "Device:'), ['Device:R', 'Device:C'])

# another line is broken too: completion falls back on the last text that loaded
broken_text = text.replace('  j.VBUS ~ VBUS;', '  j.VBUS ~ VBUS ~ ;')
lines = broken_text.split('\n')
i = next(k for k, l in enumerate(lines) if 'u.VDD5 ~ vbus;' in l) + 1
lines.insert(i, '  u.')
send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 12}, 'contentChanges': [{'text': '\n'.join(lines)}]})
send('textDocument/completion', {'textDocument': {'uri': usb.as_uri()}, 'position': {'line': i, 'character': 4}}, request=True)
has('completion with another broken line', {x['label'] for x in response()['items']}, ['VDD5', 'i2c'])

h = hover('u = Tpd4e05();', 'Tpd4e05')
has('hover on a part', h, ['TPD4E05U06DQA', 'ch1', 'DiffPair'])
h = hover('u.VDD5 ~ vbus;', 'VDD5')
has('hover on a pin', h, ['pin', 'Hd3ss3220'])
h = hover('-- R(910k) --', 'R(910k)')
has('hover on a part call shows what bom.weft gives it', h, ['bom.weft', 'Resistor_SMD:R_0402_1005Metric'])
h = hover('mux.host_tx ~ host_tx;', 'host_tx', 4)
has('hover on a part interface', h, ['TXp', 'TXn'])

# ---- go to definition: (anchor line, word on it, offset in the word) -> where
# it lands: file name and the text at the target position


def goto(anchor, needle, offset=0, source=None):
    src = source or text
    lines = src.split('\n')
    i = next(k for k, l in enumerate(lines) if anchor in l)
    col = lines[i].index(needle) + offset
    send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 20}, 'contentChanges': [{'text': src}]})
    send('textDocument/definition', {'textDocument': {'uri': usb.as_uri()}, 'position': {'line': i, 'character': col}}, request=True)
    r = response()
    if not r:
        return None, ''
    path = pathlib.Path(r['uri'][len('file://'):])
    line = path.read_text().split('\n')[r['range']['start']['line']]
    return path.name, line[r['range']['start']['character']:]


def lands(name, got, file, starts):
    f, at = got
    if f != file or not at.startswith(starts):
        print(f'FAIL  lsp: {name}: expected {file} at `{starts}`, got {f} at `{at[:50]}`')
        sys.exit(1)
    print(f'ok    lsp: {name}')


lands('definition of a project part', goto('u = Tpd4e05();', 'Tpd4e05'), 'usb_c.weft', 'Tpd4e05 = TPD4E05U06DQA')
lands('into a converted KiCad library', goto('part Tpd4e05 = TPD4E05U06DQA', 'TPD4E05U06DQA'), 'Power_Protection.weft', 'TPD4E05U06DQA = kicad')
lands('into the standard library', goto('module AcCouple(a: DiffPair', 'DiffPair'), 'iface.weft', 'DiffPair {')
lands('a pin, in the KiCad part', goto('u.VDD5 ~ vbus;', 'VDD5'), 'easyeda2kicad.weft', 'VDD5 ')
lands('a pin written as a string', goto('INT_N/OUT3"]', 'INT_N', 2), 'easyeda2kicad.weft', 'INT_N/OUT3')
lands('a part interface, where it is declared', goto('v1v8 -- R(4.7k) -- u.i2c;', 'i2c'), 'usb_c.weft', 'i2c     : I2c')
lands('a signal, in the std interface', goto('a.p ~ b.p;', 'a.p', 2, text.replace('  a -- C(100nF) -- b;', '  a.p ~ b.p;')),
      'iface.weft', 'p;')
lands('a port', goto('u.VDD5 ~ vbus;', 'vbus'), 'usb_c.weft', 'vbus, v3v3')
lands('a declared net', goto('j.VBUS ~ VBUS;', 'VBUS;'), 'usb_c.weft', 'VBUS;')
lands('a component', goto('Hd3ss3220Config(mux,', 'mux'), 'usb_c.weft', 'mux = Hd3ss3220')
lands('a library in `use`', goto('use kicad::Device::{', 'Device'), 'Device.weft', '')
lands('an item in `use`', goto('use kicad::Device::{', 'D_TVS'), 'Device.weft', 'D_TVS = kicad')
lands('a module', goto('Esd2Pairs(j.tx1, j.rx1, GND);', 'Esd2Pairs'), 'usb_c.weft', 'Esd2Pairs(x')

# ---- references, highlights, rename, signature help, symbols, designators


def at(anchor, needle, offset=0, src=None):
    """Opens `src` (default: usb_c.weft as on disk) and returns the position
    of `needle` on the line containing `anchor`."""
    src = src or text
    lines = src.split('\n')
    i = next(k for k, l in enumerate(lines) if anchor in l)
    send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 30}, 'contentChanges': [{'text': src}]})
    return {'line': i, 'character': lines[i].index(needle) + offset}


def ask(method, pos, **extra):
    send(method, {'textDocument': {'uri': usb.as_uri()}, 'position': pos, **extra}, request=True)
    m = None
    while True:
        m = recv()
        if 'id' in m and m.get('id') == seq:
            return m


def check(name, ok, got):
    if not ok:
        print(f'FAIL  lsp: {name}: got {got}')
        sys.exit(1)
    print(f'ok    lsp: {name}')


def refs(anchor, needle, offset=0, src=None, decl=True):
    src = src or text
    r = ask('textDocument/references', at(anchor, needle, offset, src), context={'includeDeclaration': decl})['result'] or []
    lines = src.split('\n')
    out = []
    for x in r:
        path = pathlib.Path(x['uri'][len('file://'):])
        if path == usb:
            out.append(lines[x['range']['start']['line']].strip())
        else:
            out.append(path.name)
    return out


r = refs('u.VCC33 ~ v3v3;', 'v3v3')
check('references of a port: header and body', len(r) == 5 and r[0].startswith('module Hd3ss3220Config'), r)
r = refs('u.VCC33 ~ v3v3;', 'v3v3', decl=False)
check('references without the declaration', len(r) == 4 and not any(x.startswith('module') for x in r), r)
r = refs('u.GND ~ gnd;', 'gnd')
check('references of a port: not the same name in another module', sorted(r) == ['module Esd2Pairs(x: DiffPair, y: DiffPair, gnd) {', 'u.GND ~ gnd;'], r)
r = refs('u = Tpd4e05();', 'Tpd4e05')
check('references of a part', sorted(r) == ['part Tpd4e05 = TPD4E05U06DQA {', 'u = Tpd4e05();'], r)
r = refs('u.ch1 ~ x;', 'ch1')
check('references of a part interface', sorted(r) == ['iface ch1 : DiffPair = ("D1+", "D1-");', 'u.ch1 ~ x;'], r)
named = text.replace('Esd2Pairs(j.tx1, j.rx1, GND);', 'Esd2Pairs(x = j.tx1, y = j.rx1, gnd = GND);')
r = refs('Esd2Pairs(x = j.tx1', 'x =', 0, named)
check('references of a port include named arguments', len(r) == 3, r)
r = refs('v3v3 -- R(200k) -- u.DIR;', 'DIR')
check('references of a pin: uses and the library declaration', sorted(r) == ['easyeda2kicad.weft', 'v3v3 -- R(200k) -- u.DIR;'], r)
r = refs('mux = Hd3ss3220();', 'mux')
check('references of a component', len(r) == 11, r)

hl = ask('textDocument/documentHighlight', at('u.VCC33 ~ v3v3;', 'v3v3'))['result']
check('document highlight', len(hl) == 5, hl)

m = ask('textDocument/prepareRename', at('use kicad::Device::{', 'D_TVS'))
check('a library symbol cannot be renamed', 'error' in m and 'generated' in m['error']['message'], m)
m = ask('textDocument/prepareRename', at('u = Tpd4e05();', 'Tpd4e05', 2))
check('prepare rename gives the word', m['result']['start']['character'] == text.split('\n')[at('u = Tpd4e05();', 'T')['line']].index('Tpd4e05'), m)


def rename(anchor, needle, new, src=None):
    return ask('textDocument/rename', at(anchor, needle, 0, src), newName=new)


def edits(m, name):
    for uri, es in (m['result'] or {}).get('changes', {}).items():
        if uri.endswith('/' + name):
            return es
    return []


m = rename('u.VCC33 ~ v3v3;', 'v3v3', 'v33')
lock = edits(m, 'weft.lock')
check('rename a port: every use', len(edits(m, 'usb_c.weft')) == 5, m)
check('rename a port: weft.lock follows', len(lock) == 1 and 'C1 Hd3ss3220Config/C(gnd,v33)' in lock[0]['newText']
      and 'R2 Hd3ss3220Config/R(u.DIR,v33)' in lock[0]['newText'], lock)
m = rename('mux = Hd3ss3220();', 'mux', 'hub')
lock = edits(m, 'weft.lock')
check('rename a component: designators kept', lock and 'U1 hub\n' in lock[0]['newText'] and 'R6 R(VBUS,hub.VBUS_DET)' in lock[0]['newText'], m)
m = rename('u.VCC33 ~ v3v3;', 'v3v3', 'v1v8')
check('a rename onto an existing name is refused', 'error' in m, m)
m = rename('u.VCC33 ~ v3v3;', 'v3v3', 'a b')
check('a rename to an invalid name is refused', 'error' in m, m)


def sig(anchor, typed):
    _, pos = edit_at(anchor, typed)
    send('textDocument/signatureHelp', {'textDocument': {'uri': usb.as_uri()}, 'position': pos}, request=True)
    return response()


s = sig('Esd2Pairs(j.tx1, j.rx1, GND);', '  Esd2Pairs(j.tx2, ')
check('signature of a module call, second port', s and s['signatures'][0]['label'] == 'Esd2Pairs(x: DiffPair, y: DiffPair, gnd)'
      and s['activeParameter'] == 1, s)
s = sig('Esd2Pairs(j.tx1, j.rx1, GND);', '  Esd2Pairs(gnd = ')
check('signature: a named argument selects its port', s and s['activeParameter'] == 2, s)
s = sig('u.VDD5 ~ vbus;', '  v3v3 -- R(')
check('signature of a part call', s and s['signatures'][0]['label'].startswith('R(value, footprint') and s['activeParameter'] == 0, s)

send('textDocument/didChange', {'textDocument': {'uri': usb.as_uri(), 'version': 40}, 'contentChanges': [{'text': text}]})
send('textDocument/documentSymbol', {'textDocument': {'uri': usb.as_uri()}}, request=True)
syms = response()
names = [x['name'] for x in syms]
port = next(x for x in syms if x['name'] == 'Root')
check('document symbols', names[:3] == ['Smf5v0a', 'UsbC', 'Tpd4e05'] and 'Esd2Pairs' in names
      and {'VBUS', 'j', 'mux', 'host_tx'} <= {c['name'] for c in port['children']}, names)

send('workspace/symbol', {'query': 'tpd4'}, request=True)
ws = [x['name'] for x in response()]
check('workspace symbols: project and libraries', ws[:1] == ['Tpd4e05'] and 'TPD4E05U06DQA' in ws, ws)

send('textDocument/inlayHint', {'textDocument': {'uri': usb.as_uri()},
                                'range': {'start': {'line': 0, 'character': 0}, 'end': {'line': 999, 'character': 0}}}, request=True)
hints = response()
lines = text.split('\n')
shown = {lines[h['position']['line']][:h['position']['character']].strip(): h['label'] for h in hints}
check('designators as inlay hints', shown.get('u = Tpd4e05()') == 'U2 U3 U4' and shown.get('a -- C(100nF)') == 'C3 C4 C5 C6'
      and shown.get('j = UsbC()') == 'J1', shown)
types = {lines[h['position']['line']][:h['position']['character']].strip(): h['label'] for h in hints if h.get('kind') == 1}
check('pin directions and interface types as type hints', types.get('u.GND') == ': PowerIn'
      and types.get('v1v8 -- R(4.7k) -- u.i2c') == ': I2c' and types.get('v3v3 -- R(200k) -- u["INT_N/OUT3"]', '').startswith(': '), types)

# ---- the BOM file: an unsaved bom.weft that names a project part
bomf = root / 'examples/usb_c/bom.weft'
btext = bomf.read_text().replace('use kicad::Device::{R, C};', 'use kicad::Device::{R, C};\nuse usb_c::Tpd4e05;').replace(
    '\n}\n', '\n  Tpd4e05 { MPN = "TPD4E05U06DQAR"; }\n  R(1M) { MPN = "x"; }\n}\n')
blines = btext.split('\n')
send('textDocument/didOpen', {'textDocument': {'uri': bomf.as_uri(), 'languageId': 'weft', 'version': 1, 'text': btext}})
unused = next(k for k, l in enumerate(blines) if 'R(1M)' in l) + 1
expect('bom.weft: an entry no component matches is a warning', diagnostics(bomf), [unused])
tl = next(k for k, l in enumerate(blines) if 'Tpd4e05 {' in l)
send('textDocument/definition', {'textDocument': {'uri': bomf.as_uri()}, 'position': {'line': tl, 'character': 4}}, request=True)
d = response()
check('bom.weft: go to definition of a part', d and d['uri'].endswith('/usb_c.weft')
      and text.split('\n')[d['range']['start']['line']].startswith('part Tpd4e05'), d)
send('textDocument/inlayHint', {'textDocument': {'uri': bomf.as_uri()},
                                'range': {'start': {'line': 0, 'character': 0}, 'end': {'line': 999, 'character': 0}}}, request=True)
bh = {blines[h['position']['line']][:h['position']['character']].strip(): h['label'] for h in response()}
check('bom.weft: what each entry matches, as inlay hints', bh.get('Tpd4e05') == '3× U2 U3 U4' and bh.get('C') == '6× C1 C2 C3 +3', bh)


def bom_complete(typed):
    ls = list(blines)
    i = next(k for k, l in enumerate(ls) if l.startswith('bom {')) + 1
    ls.insert(i, typed)
    send('textDocument/didChange', {'textDocument': {'uri': bomf.as_uri(), 'version': 2}, 'contentChanges': [{'text': '\n'.join(ls)}]})
    send('textDocument/completion', {'textDocument': {'uri': bomf.as_uri()}, 'position': {'line': i, 'character': len(typed)}}, request=True)
    r = response()
    return {x['label'] for x in (r['items'] if isinstance(r, dict) else (r or []))}


has('bom.weft: parts in a bom block', bom_complete('  T'), ['Tpd4e05', 'R', 'C'])
has('bom.weft: fields in an entry', bom_complete('  R(10k) { '), ['footprint'])
send('textDocument/didChange', {'textDocument': {'uri': bomf.as_uri(), 'version': 3}, 'contentChanges': [{'text': btext}]})
m = rename('u = Tpd4e05();', 'Tpd4e05', 'Tvs4')
check('rename a part: bom.weft follows', len(edits(m, 'bom.weft')) == 2 and len(edits(m, 'usb_c.weft')) == 2, m)
send('textDocument/didClose', {'textDocument': {'uri': bomf.as_uri()}})


# ---- code actions: quick fixes computed from data the diagnostics carry
import shutil, tempfile

proj = pathlib.Path(tempfile.mkdtemp(prefix='weft-lsp-')).resolve()
(proj / 'Weft.toml').write_text('[package]\nname = "t"\nsource = "t.weft"\n')
main = proj / 't.weft'
bomp = proj / 'bom.weft'
version = 100


def apply_edit(edit, files):
    """Applies a WorkspaceEdit to `files` (path -> text); a created file starts empty."""
    ops = [(u, es) for u, es in (edit.get('changes') or {}).items()]
    for c in edit.get('documentChanges') or []:
        if c.get('kind') == 'create':
            files.setdefault(pathlib.Path(c['uri'][len('file://'):]), '')
        else:
            ops.append((c['textDocument']['uri'], c['edits']))
    for uri, es in ops:
        path = pathlib.Path(uri[len('file://'):])
        t = files[path]
        starts = [0]
        for l in t.split('\n'):
            starts.append(starts[-1] + len(l) + 1)
        off = lambda p: min(starts[p['line']] + p['character'], len(t))
        # later edits first; at one position, the one listed first ends up first
        for e in sorted(reversed(es), key=lambda e: off(e['range']['start']), reverse=True):
            a, b = off(e['range']['start']), off(e['range']['end'])
            t = t[:a] + e['newText'] + t[b:]
        files[path] = t
    return files


def recheck(path, content, at=None):
    """Writes `path` and has the server re-read it: its diagnostics (or those
    of `at`, another file it reports in), and the code actions at them."""
    global version
    version += 1
    path.write_text(content)
    send('textDocument/didChange', {'textDocument': {'uri': path.as_uri(), 'version': version}, 'contentChanges': [{'text': content}]})
    want = {path.as_uri(), (at or path).as_uri()}
    got = {}
    while want - set(got):
        m = recv()
        if m.get('method') == 'textDocument/publishDiagnostics':
            got[m['params']['uri']] = m['params']['diagnostics']
    uri = (at or path).as_uri()
    ds = got[uri]
    rng = ds[0]['range'] if ds else {'start': {'line': 0, 'character': 0}, 'end': {'line': 0, 'character': 0}}
    send('textDocument/codeAction', {'textDocument': {'uri': uri}, 'range': rng, 'context': {'diagnostics': ds}}, request=True)
    return ds, response() or []


main.write_text('')
send('textDocument/didOpen', {'textDocument': {'uri': main.as_uri(), 'languageId': 'weft', 'version': 1, 'text': ''}})
diagnostics(main)

# A: a project without a BOM file: the fix creates bom.weft
src = 'use kicad::Device::{R, C};\n\nmodule Root() {\n  a -- R(10k) -- b;\n  b -- C(100nF) -- c;\n  c -- R(10k) -- a;\n}\n'
ds, acts = recheck(main, src)
miss = [d for d in ds if 'required' in d['message']]
check('code action: groups without a required field are reported with data', len(miss) == 2 and all('data' in d for d in miss), ds)
titles = [a['title'] for a in acts]
check('code action: one fix per group and one for all of them', 'Add `R(10k)` to bom.weft' in titles and 'Add `C(100nF)` to bom.weft' in titles
      and any(t.startswith('Add the 2 entries') for t in titles), titles)
every = next(a for a in acts if a['title'].startswith('Add the 2 entries'))
files = apply_edit(every['edit'], {})
check('code action: bom.weft is created', set(files) == {bomp} and 'use kicad::Device::R;' in files[bomp]
      and 'R(10k) { footprint = ""; }' in files[bomp] and 'C(100nF) { footprint = ""; }' in files[bomp], files)
bomp.write_text(files[bomp])
ds, _ = recheck(main, src, bomp)
check('code action: the added entries are flagged until their fields are filled',
      len([d for d in ds if 'no `footprint`' in d['message']]) == 2, ds)
filled = files[bomp].replace('footprint = ""', 'footprint = "x:y"')
bomp.write_text(filled)
ds, _ = recheck(main, src, bomp)
check('code action: once filled, no group lacks a field', not [d for d in ds if 'required' in d['message']], ds)
bomp.unlink()

# A: a BOM file with a block and a use that takes more names: merge into both
bomp.write_text('// manufacturing data\nuse kicad::Device::{C};\n\nbom {\n  C { footprint = "Capacitor_SMD:C_0402_1005Metric"; }\n}\n')
ds, acts = recheck(main, src, bomp)
miss = [d for d in ds if 'required' in d['message']]
check('code action: with a C entry only R(10k) lacks a footprint', len(miss) == 1 and 'R(10k)' in miss[0]['message'], ds)
files = apply_edit(acts[0]['edit'], {bomp: bomp.read_text()})
want = '// manufacturing data\nuse kicad::Device::{C, R};\n\nbom {\n  C { footprint = "Capacitor_SMD:C_0402_1005Metric"; }\n  R(10k) { footprint = ""; }\n}\n'
check('code action: the entry goes into the bom block and the part into the use', files[bomp] == want, files[bomp])
bomp.write_text(files[bomp])
ds, _ = recheck(main, src, bomp)
check('code action: the new entry is flagged until filled, the C entry is not',
      [d['message'].split(':')[0] for d in ds if 'required' in d['message']] == ['`R(10k)` (R1 R2)'], ds)
bomp.unlink()

# B: a name that is not defined: one action per file that defines it
src = '// a design\n\nmodule Root() {\n  a -- R(10k) -- b;\n}\n'
ds, acts = recheck(main, src)
check('code action: an undefined name carries data', len(ds) == 1 and 'is not defined' in ds[0]['message'] and 'data' in ds[0], ds)
fix = next((a for a in acts if a['title'] == 'Import `R` from `kicad::Device`'), None)
check('code action: import from a converted library', fix is not None, [a['title'] for a in acts])
files = apply_edit(fix['edit'], {main: src})
check('code action: the use goes after the leading comment', files[main].startswith('// a design\n\nuse kicad::Device::R;\n\nmodule Root()'), files[main])
ds, _ = recheck(main, files[main])
check('code action: the name is defined after the fix', not any('is not defined' in d['message'] for d in ds), ds)

# B: after existing uses; a project file, the standard library, a namespace
(proj / 'lib.weft').write_text('part Cap = kicad "Device:C";\n')
src = 'use kicad::Device::R;\nuse std::iface;\n\nmodule Root() {\n  a -- R(10k) -- b;\n  b -- Cap(100nF) -- c;\n}\n'
ds, acts = recheck(main, src)
titles = {a['title']: a for a in acts}
check('code action: a part of another project file', 'Import `Cap` from `lib`' in titles, list(titles))
files = apply_edit(titles['Import `Cap` from `lib`']['edit'], {main: src})
check('code action: a new use follows the last one', files[main].startswith('use kicad::Device::R;\nuse std::iface;\nuse lib::Cap;\n\nmodule'), files[main])
src = 'use kicad::Device::R;\n\nmodule Root(x: DiffPair) {\n  a -- R(10k) -- b;\n}\n'
ds, acts = recheck(main, src)
fix = next((a for a in acts if a['title'] == 'Import `DiffPair` from `std::iface`'), None)
check('code action: an item of the standard library', fix is not None, [a['title'] for a in acts])
files = apply_edit(fix['edit'], {main: src})
check('code action: a new use after the last one', files[main].startswith('use kicad::Device::R;\nuse std::iface::DiffPair;\n\nmodule'), files[main])
src = 'use kicad::Device::{R};\n\nmodule Root() {\n  a -- R(10k) -- b;\n  c = Device::C(1u);\n}\n'
ds, acts = recheck(main, src)
fix = next((a for a in acts if a['title'] == 'Add `use kicad::Device;`'), None)
check('code action: an unknown namespace', fix is not None, [(d['message'], [a['title'] for a in acts]) for d in ds])
files = apply_edit(fix['edit'], {main: src})
ds, _ = recheck(main, files[main])
check('code action: the namespace is known after the fix', not any('namespace' in d['message'] for d in ds), ds)
# C: a module nothing calls is dead code: a warning, not an error
dead = 'use kicad::Device::R;\n\nmodule Root() {\n  net A, B;\n  A -- R(10k) -- B;\n}\n\nmodule Spare() {\n  net C, D;\n  C -- R(10k) -- D;\n}\n'
ds, _ = recheck(main, dead)
check('dead code: a module no entry point reaches is a warning',
      any(d.get('severity') == 2 and 'module `Spare` is dead code' in d['message'] and d['range']['start']['line'] == 7 for d in ds), ds)
send('textDocument/didClose', {'textDocument': {'uri': main.as_uri()}})

# ---- [sheets]-only project (no `Root` module) ----
dcdc = (root / 'examples' / 'kicad_project_integration' / 'dcdc' / 'dcdc.weft').resolve()
dcdc_src = dcdc.read_text()
send('textDocument/didOpen', {'textDocument': {
    'uri': dcdc.as_uri(), 'languageId': 'weft', 'version': 1, 'text': dcdc_src,
}})
ds = diagnostics(dcdc)
check('sheets project: compiles without a Root module', not any('Root' in m for _, m in ds), ds)
send('textDocument/inlayHint', {
    'textDocument': {'uri': dcdc.as_uri()},
    'range': {'start': {'line': 0, 'character': 0}, 'end': {'line': len(dcdc_src.splitlines()), 'character': 0}},
}, request=True)
hints = recv()['result']
hint_labels = [h['label'] for h in (hints or [])]
check('sheets project: inlay hints show sheet designators', any(l.startswith('R') or l.startswith('C') for l in hint_labels), hint_labels)
send('textDocument/didClose', {'textDocument': {'uri': dcdc.as_uri()}})

# ---- unnamed pin number cannot be renamed (must not rename the part itself) ----
upin = proj / 'unnamed_pin.weft'
upin_src = 'part MyR = kicad "Device:R" { pins 1, 2 : Passive; }\nmodule Root() { net A, B; r = MyR(); r.1 ~ A; r.2 ~ B; }\n'
upin.write_text(upin_src)
send('textDocument/didOpen', {'textDocument': {
    'uri': upin.as_uri(), 'languageId': 'weft', 'version': 1, 'text': upin_src,
}})
_ = diagnostics(upin)
col = upin_src.splitlines()[1].index('r.1') + 2
send('textDocument/rename', {
    'textDocument': {'uri': upin.as_uri()},
    'position': {'line': 1, 'character': col},
    'newName': 'X',
}, request=True)
m = recv()
check('unnamed pin number cannot be renamed', 'error' in m, m)
send('textDocument/didClose', {'textDocument': {'uri': upin.as_uri()}})

# ---- arrays, nested interfaces, .pins, .join, component arrays, and const params ----
alc = (root / 'tests' / 'arrays_vectorial.weft').resolve()
alc_src = alc.read_text()
send('textDocument/didOpen', {'textDocument': {
    'uri': alc.as_uri(), 'languageId': 'weft', 'version': 1, 'text': alc_src,
}})
ds = diagnostics(alc)
check('vectorial/arrays/const file: zero compile errors', not [d for d in ds if 'required' not in d[1]], ds)
alc_lines = alc_src.splitlines()
h_line = next(idx for idx, l in enumerate(alc_lines) if 'holes[4] = MountingHole_Pad();' in l)
h_col = alc_lines[h_line].index('holes')
send('textDocument/hover', {
    'textDocument': {'uri': alc.as_uri()},
    'position': {'line': h_line, 'character': h_col},
}, request=True)
hh = response()
check('hover on component array', hh and 'array of 4×' in hh['contents']['value'], hh)
send('textDocument/rename', {
    'textDocument': {'uri': alc.as_uri()},
    'position': {'line': h_line, 'character': h_col},
    'newName': 'mh',
}, request=True)
rh = recv()
check('rename component array updates declaration and projected uses',
      'result' in rh and len(next(iter(rh['result']['changes'].values()))) == 2, rh)
send('textDocument/didClose', {'textDocument': {'uri': alc.as_uri()}})

# ---- layout hints: missing-impedance warning, live clear, netclass hover/completion/rename ----
lay_dir = proj / 'lay_sub'
lay_dir.mkdir(exist_ok=True)
(lay_dir / 'Weft.toml').write_text('[package]\nname = "lay"\nsource = "layout_lsp.weft"\n[bom]\nrequired = []\n')
lay = lay_dir / 'layout_lsp.weft'
lay_warn = (
    'use std::iface::DiffPair;\n'
    'part R = kicad "Device:R" { pins 1, 2 : Passive; }\n'
    'netclass UsbSs { diff_impedance = 90ohm; skew = 0.15mm; }\n'
    'module Root(dp: DiffPair, bus[4]) {\n'
    '  dp.p -- R(100R) -- dp.n;\n'
    '  bus -- R(1k) -- dp.p;\n'
    '  match(bus, tol = 1.5mm);\n'
    '}\n'
)
lay.write_text(lay_warn)
send('textDocument/didOpen', {'textDocument': {
    'uri': lay.as_uri(), 'languageId': 'weft', 'version': 1, 'text': lay_warn,
}})
ds_lay = diagnostics(lay)
check('layout warning: DiffPair without target impedance flagged in LSP',
      any('no target impedance' in m for _, m in ds_lay), ds_lay)

lay_fixed = lay_warn.replace('dp: DiffPair', 'dp @ UsbSs: DiffPair')
send('textDocument/didChange', {
    'textDocument': {'uri': lay.as_uri(), 'version': 2},
    'contentChanges': [{'text': lay_fixed}],
})
ds_lay2 = diagnostics(lay)
check('layout warning clears once `@ UsbSs` is attached',
      not any('no target impedance' in m for _, m in ds_lay2), ds_lay2)

# Hover on `@ UsbSs` and on `match(...)`
send('textDocument/hover', {
    'textDocument': {'uri': lay.as_uri()},
    'position': {'line': 3, 'character': lay_fixed.splitlines()[3].index('UsbSs') + 1},
}, request=True)
h_nc = response()
check('hover on `@ UsbSs` shows netclass properties',
      h_nc and 'diff_impedance = 90ohm;' in h_nc['contents']['value'], h_nc)

send('textDocument/hover', {
    'textDocument': {'uri': lay.as_uri()},
    'position': {'line': 6, 'character': 3},
}, request=True)
h_mt = response()
check('hover on `match` layout directive shows documentation',
      h_mt and 'Length/delay matching' in h_mt['contents']['value'], h_mt)

# Rename `UsbSs` updates both `netclass UsbSs` and `dp @ UsbSs`
send('textDocument/rename', {
    'textDocument': {'uri': lay.as_uri()},
    'position': {'line': 2, 'character': lay_fixed.splitlines()[2].index('UsbSs') + 1},
    'newName': 'UsbSuperSpeed',
}, request=True)
r_nc = recv()
check('rename netclass updates definition and `@` reference',
      'result' in r_nc and len(next(iter(r_nc['result']['changes'].values()))) == 2, r_nc)
send('textDocument/didClose', {'textDocument': {'uri': lay.as_uri()}})

send('shutdown', None, request=True)
recv()
send('exit', None)
p.wait(timeout=5)
shutil.rmtree(proj, ignore_errors=True)
