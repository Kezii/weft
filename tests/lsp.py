#!/usr/bin/env python3
"""Drives `weft lsp` like an editor would and checks its diagnostics.

Usage: tests/lsp.py WEFT_BINARY REPO_ROOT. Exits 1 on the first failure.
"""
import json, pathlib, signal, subprocess, sys

weft, root = sys.argv[1], pathlib.Path(sys.argv[2]).resolve()
p = subprocess.Popen([weft, 'lsp'], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
seq = 0
signal.alarm(30)  # never hang the test suite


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

flat = root / 'examples/dcdc_sheet/dcdc/flat.weft'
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
has('hover on a part call shows its bom.csv row', h, ['bom.csv', 'Resistor_SMD:R_0402_1005Metric'])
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

send('shutdown', None, request=True)
recv()
send('exit', None)
p.wait(timeout=5)
