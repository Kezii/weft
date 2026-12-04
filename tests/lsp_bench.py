#!/usr/bin/env python3
"""Benchmarks `weft lsp` the way an editor experiences it.

Opens a project file, sends a burst of DidChange notifications (one per
keystroke) and times each until its diagnostics arrive; then a hover and a
completion request. Prints the median and p95 of the keystroke latency.

Usage: tests/lsp_bench.py WEFT_BINARY REPO_ROOT [PROJECT_DIR [KEYSTROKES]]
The project defaults to examples/stm32sdr (the largest example); the file is
<project>/<project name>.weft. WEFT_LSP_CMD overrides the whole server
command line, to profile it: WEFT_LSP_CMD='valgrind --tool=callgrind ...'.
"""
import json, os, pathlib, shlex, signal, subprocess, sys, time

weft, root = sys.argv[1], sys.argv[2]
project = sys.argv[3] if len(sys.argv) > 3 else f'{root}/examples/stm32sdr'
keystrokes = int(sys.argv[4]) if len(sys.argv) > 4 else 30
name = os.path.basename(project.rstrip('/'))
file = f'{project}/{name}.weft'
text = open(file).read()

p = subprocess.Popen(shlex.split(os.environ.get('WEFT_LSP_CMD', f'{weft} lsp')), stdin=subprocess.PIPE, stdout=subprocess.PIPE)
# the first use of a KiCad library converts it, a few seconds each
signal.signal(signal.SIGALRM, lambda *_: sys.exit('lsp_bench: timed out after 120 s'))
signal.alarm(120)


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
            sys.exit('lsp_bench: server closed the connection')
        line = line.strip()
        if not line:
            break
        k, v = line.split(b':', 1)
        if k.lower() == b'content-length':
            n = int(v)
    return json.loads(p.stdout.read(n))


def roundtrip(method, params):
    """A request and the time its response took, in ms."""
    t = time.perf_counter()
    send(method, params, request=True)
    while recv().get('id') != seq:
        pass
    return (time.perf_counter() - t) * 1000


def diagnostics():
    """The time from a change to the diagnostics it triggers, in ms."""
    t = time.perf_counter()
    while True:
        if recv().get('method') == 'textDocument/publishDiagnostics':
            return (time.perf_counter() - t) * 1000


seq = 0
uri = pathlib.Path(file).resolve().as_uri()
t0 = time.perf_counter()
send('initialize', {'processId': None, 'rootUri': pathlib.Path(project).resolve().as_uri(), 'capabilities': {}}, request=True)
while recv().get('id') != seq:
    pass
init_ms = (time.perf_counter() - t0) * 1000
send('initialized', {})

# cold open: the first check, before anything is cached
send('textDocument/didOpen', {'textDocument': {'uri': uri, 'languageId': 'weft', 'version': 1, 'text': text}})
open_ms = diagnostics()

# a burst of keystrokes: each one toggles a trailing space
latencies = []
for i in range(keystrokes):
    changed = text if i % 2 == 0 else text + ' '
    send('textDocument/didChange', {'textDocument': {'uri': uri, 'version': i + 2}, 'contentChanges': [{'text': changed}]})
    latencies.append(diagnostics())

# one request of each kind, on the first word of the file
line, col = next((i, len(l) - len(l.lstrip())) for i, l in enumerate(text.splitlines()) if l.strip())
hover_ms = roundtrip('textDocument/hover', {'textDocument': {'uri': uri}, 'position': {'line': line, 'character': col}})
completion_ms = roundtrip('textDocument/completion', {'textDocument': {'uri': uri}, 'position': {'line': line, 'character': col + 1}})

send('shutdown', None, request=True)
send('exit', None)
p.wait(timeout=30)

latencies.sort()
n = len(latencies)
print(f'file           {file} ({len(text.splitlines())} lines)')
print(f'initialize     {init_ms:8.1f} ms')
print(f'cold didOpen   {open_ms:8.1f} ms  (first diagnostics, nothing cached yet)')
print(f'keystroke      {latencies[n // 2]:8.1f} ms median, {latencies[min(n - 1, int(n * 0.95))]:.1f} ms p95 (n={n})')
print(f'hover          {hover_ms:8.1f} ms')
print(f'completion     {completion_ms:8.1f} ms')
