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

send('shutdown', None, request=True)
recv()
send('exit', None)
p.wait(timeout=5)
