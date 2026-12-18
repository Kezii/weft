"""Minimal KiCad S-expressions: parse, dump, lookup.

Representation:
  list            -> list
  atom            -> Atom (a str subclass): unquoted symbols and numbers
  quoted string   -> str
so that dumping puts quotes back only where they were.
"""
import re


class Atom(str):
    pass


_TOKEN = re.compile(r'\s*(?:(\()|(\))|"((?:[^"\\]|\\.)*)"|([^\s()"]+))')


def _unescape(s):
    return re.sub(r'\\(.)', lambda m: {'n': '\n', 'r': '\r', 't': '\t'}.get(m.group(1), m.group(1)), s)


def _escape(s):
    return s.replace('\\', '\\\\').replace('"', '\\"').replace('\n', '\\n').replace('\r', '\\r').replace('\t', '\\t')


def loads(text):
    stack, cur = [], []
    pos, n = 0, len(text)
    while pos < n:
        m = _TOKEN.match(text, pos)
        if not m:
            if text[pos:].strip() == '':
                break
            raise ValueError(f'sexpr: invalid token at {pos}: {text[pos:pos+20]!r}')
        pos = m.end()
        if m.group(1):
            stack.append(cur)
            cur = []
        elif m.group(2):
            if not stack:
                raise ValueError('sexpr: unexpected closing parenthesis')
            node, cur = cur, stack.pop()
            cur.append(node)
        elif m.group(3) is not None:
            cur.append(_unescape(m.group(3)))
        elif m.group(4):
            cur.append(Atom(m.group(4)))
    if stack:
        raise ValueError('sexpr: unbalanced parentheses')
    return cur[0] if len(cur) == 1 else cur


def load(path):
    with open(path, encoding='utf-8') as f:
        return loads(f.read())


def _atom(x):
    if isinstance(x, Atom):
        return str(x)
    if isinstance(x, bool):
        return 'yes' if x else 'no'
    if isinstance(x, (int, float)):
        return _num(x)
    return '"' + _escape(str(x)) + '"'


def _num(x):
    if isinstance(x, float):
        s = f'{x:.4f}'.rstrip('0').rstrip('.')
        return '0' if s in ('-0', '') else s
    return str(x)


def dumps(node, indent=0):
    """One list per line when it contains sublists, otherwise a single line."""
    if not isinstance(node, list):
        return _atom(node)
    tab = '\t' * indent
    if not any(isinstance(c, list) for c in node):
        return tab + '(' + ' '.join(_atom(c) for c in node) + ')'
    head = []
    i = 0
    while i < len(node) and not isinstance(node[i], list):
        head.append(_atom(node[i]))
        i += 1
    lines = [tab + '(' + ' '.join(head)]
    for c in node[i:]:
        if isinstance(c, list):
            lines.append(dumps(c, indent + 1))
        else:
            lines.append('\t' * (indent + 1) + _atom(c))
    lines.append(tab + ')')
    return '\n'.join(lines)


def head(node):
    return node[0] if isinstance(node, list) and node else None


def children(node, name):
    if not isinstance(node, list):
        return []
    return [c for c in node if isinstance(c, list) and c and c[0] == name]


def child(node, name):
    if not isinstance(node, list):
        return None
    for c in node:
        if isinstance(c, list) and c and c[0] == name:
            return c
    return None


def value(node, name, default=None):
    c = child(node, name)
    return c[1] if c is not None and len(c) > 1 else default
