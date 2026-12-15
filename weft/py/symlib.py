"""KiCad symbol resolution: "Lib:Sym" -> flattened (symbol ...) node.

Sources, in order:
  1. files given explicitly: .kicad_sym (nickname = file name, or NICK=path)
     or .kicad_sch (its embedded lib_symbols, already flattened);
  2. the user's global sym-lib-table;
  3. the system library (/usr/share/kicad/symbols).
"""
import copy
import glob
import os
import re
import sys

import sexpr as sx

SYSTEM_DIRS = ['/usr/share/kicad/symbols', '/usr/local/share/kicad/symbols']


def _expand(uri):
    def env(m):
        name = m.group(1)
        if name in os.environ:
            return os.environ[name]
        if re.fullmatch(r'KICAD\d*_SYMBOL_DIR', name):
            for d in SYSTEM_DIRS:
                if os.path.isdir(d):
                    return d
        return m.group(0)
    return re.sub(r'\$\{([^}]+)\}', env, uri)


def _user_table():
    table = {}
    for path in sorted(glob.glob(os.path.expanduser('~/.config/kicad/*/sym-lib-table'))):
        try:
            root = sx.load(path)
        except (OSError, ValueError):
            continue
        for lib in sx.children(root, 'lib'):
            if any(isinstance(c, list) and c[0] == 'disabled' for c in lib):
                continue
            table[sx.value(lib, 'name')] = _expand(sx.value(lib, 'uri'))
    return table


def _warn_missing(prog, src, path):
    """A source that does not exist would silently resolve to another library
    (or to nothing): say so now, where the user gave the path."""
    if not os.path.exists(path):
        what = f'"{path}"' if path == src else f'"{path}" (source "{src}")'
        print(f'{prog}: warning: symbol file {what} does not exist', file=sys.stderr)


class SymbolLib:
    def __init__(self, sources=(), prog='weft'):
        self.embedded = {}      # "Lib:Sym" -> node, already flattened (from a .kicad_sch)
        self.files = {}         # nickname -> path .kicad_sym
        for src in sources:
            if src.endswith('.kicad_sch'):
                try:
                    root = sx.load(src)
                except (OSError, ValueError) as e:
                    raise KeyError(f'cannot read symbol source "{src}": {e}')
                for s in sx.children(sx.child(root, 'lib_symbols') or [], 'symbol'):
                    if len(s) < 2:
                        raise KeyError(f'malformed symbol in "{src}": expected (symbol "Lib:Sym" ...)')
                    self.embedded[s[1]] = s
            elif '=' in src and not os.path.exists(src):
                nick, path = src.split('=', 1)          # NICK=path.kicad_sym
                _warn_missing(prog, src, path)
                self.files[nick] = path
            else:
                _warn_missing(prog, src, src)
                self.files[os.path.splitext(os.path.basename(src))[0]] = src
        self.table = _user_table()
        self._cache = {}

    def _lib_path(self, nick):
        if nick in self.files:
            return self.files[nick]
        if nick in self.table:
            return self.table[nick]
        for d in SYSTEM_DIRS:
            p = os.path.join(d, nick + '.kicad_sym')
            if os.path.exists(p):
                return p
        return None

    def _lib(self, nick):
        if nick not in self._cache:
            path = self._lib_path(nick)
            if path is None:
                raise KeyError(f'symbol library "{nick}" not found')
            try:
                root = sx.load(path)
            except (OSError, ValueError) as e:
                raise KeyError(f'cannot read symbol library "{nick}" ({path}): {e}')
            syms = {}
            for s in sx.children(root, 'symbol'):
                if len(s) < 2:
                    raise KeyError(f'malformed symbol in "{path}": expected (symbol "Name" ...)')
                syms[s[1]] = s
            self._cache[nick] = syms
        return self._cache[nick]

    def names(self, nick):
        """Symbol names in a library, excluding `power` symbols."""
        syms = self._lib(nick)
        return [n for n, s in syms.items() if sx.child(s, 'power') is None]

    def get(self, lib_id):
        """A copy of the symbol, flattened and renamed "Lib:Sym"."""
        if lib_id in self.embedded:
            return copy.deepcopy(self.embedded[lib_id])
        if ':' not in lib_id:
            raise KeyError(f'invalid lib_id "{lib_id}": expected "Library:Symbol"')
        nick, name = lib_id.split(':', 1)
        syms = self._lib(nick)
        if name not in syms:
            raise KeyError(f'symbol "{lib_id}" not found')
        return _flatten(syms, name, lib_id)


def _flatten(syms, name, lib_id):
    sym = syms[name]
    parent_name = sx.value(sym, 'extends')
    if parent_name is None:
        out = copy.deepcopy(sym)
    else:
        parent = _flatten(syms, parent_name, parent_name)
        out = [sx.Atom('symbol'), name]
        own_props = {p[1]: p for p in sx.children(sym, 'property')}
        for c in parent[2:]:
            if isinstance(c, list) and c[0] == 'property' and c[1] in own_props:
                out.append(copy.deepcopy(own_props.pop(c[1])))
            elif isinstance(c, list) and c[0] == 'symbol':
                sub = copy.deepcopy(c)
                sub[1] = name + sub[1][len(parent_name):]
                out.append(sub)
            else:
                out.append(copy.deepcopy(c))
        out.extend(copy.deepcopy(p) for p in own_props.values())
    out[1] = lib_id
    return out


def pins(sym):
    """Symbol pins: list of dicts {number, name, type, x, y, angle, unit}."""
    result = []
    base = sym[1].split(':', 1)[-1]
    for sub in sx.children(sym, 'symbol'):
        m = re.fullmatch(re.escape(base) + r'_(\d+)_(\d+)', sub[1]) or re.search(r'_(\d+)_(\d+)$', sub[1])
        unit, style = (int(m.group(1)), int(m.group(2))) if m else (0, 0)
        if style > 1:
            continue                       # De Morgan: base style only
        for p in sx.children(sub, 'pin'):
            at = sx.child(p, 'at')
            if at is None or len(at) < 3:
                raise ValueError(f'symbol "{sym[1]}": pin {sx.value(p, "number")}: no (at x y) position')
            result.append({
                'number': sx.value(p, 'number'),
                'name': sx.value(p, 'name'),
                'type': str(p[1]),
                'x': float(at[1]), 'y': float(at[2]),
                'angle': float(at[3]) if len(at) > 3 else 0.0,
                'unit': unit,
            })
    return result


def prop(sym, name, default=''):
    for p in sx.children(sym, 'property'):
        if p[1] == name:
            return p[2]
    return default
