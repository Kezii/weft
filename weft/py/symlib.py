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


def _kicad_ver_key(path):
    ver = os.path.basename(os.path.dirname(path))
    return ([int(x) for x in re.findall(r'\d+', ver)], ver)


def _user_table():
    table = {}
    for path in sorted(glob.glob(os.path.expanduser('~/.config/kicad/*/sym-lib-table')), key=_kicad_ver_key):
        try:
            root = sx.load(path)
        except (OSError, ValueError):
            continue
        for lib in sx.children(root, 'lib'):
            if any(isinstance(c, list) and c[0] == 'disabled' for c in lib):
                continue
            name = sx.value(lib, 'name')
            uri = sx.value(lib, 'uri')
            if name and uri:
                table[name] = _expand(uri)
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
        return [n for n in syms if not _is_power(syms, n)]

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


def _is_power(syms, name, seen=None):
    if seen is None:
        seen = set()
    if name in seen or name not in syms:
        return False
    seen.add(name)
    s = syms[name]
    if sx.child(s, 'power') is not None:
        return True
    parent = sx.value(s, 'extends')
    return _is_power(syms, parent, seen) if parent is not None else False


def _flatten(syms, name, lib_id, seen=None):
    if seen is None:
        seen = set()
    if name in seen:
        raise KeyError(f'cyclic extends on symbol "{name}"')
    seen.add(name)
    sym = syms[name]
    parent_name = sx.value(sym, 'extends')
    if parent_name is None:
        out = copy.deepcopy(sym)
    else:
        if parent_name not in syms:
            raise KeyError(f'symbol "{name}" extends missing symbol "{parent_name}"')
        parent = _flatten(syms, parent_name, parent_name, seen)
        out = [sx.Atom('symbol'), name]
        own_props = {p[1]: p for p in sx.children(sym, 'property') if len(p) >= 2}
        own_attrs = {}
        own_subs = {}
        for c in sym[2:]:
            if not isinstance(c, list) or not c or c[0] in ('extends', 'property'):
                continue
            if c[0] == 'symbol' and len(c) >= 2:
                own_subs[c[1]] = c
            else:
                own_attrs[c[0]] = c
        for c in parent[2:]:
            if isinstance(c, list) and len(c) >= 2 and c[0] == 'property' and c[1] in own_props:
                out.append(copy.deepcopy(own_props.pop(c[1])))
            elif isinstance(c, list) and len(c) >= 2 and c[0] == 'symbol':
                sub = copy.deepcopy(c)
                if isinstance(sub[1], str) and sub[1].startswith(parent_name):
                    sub[1] = name + sub[1][len(parent_name):]
                if sub[1] in own_subs:
                    out.append(copy.deepcopy(own_subs.pop(sub[1])))
                else:
                    out.append(sub)
            elif isinstance(c, list) and c and c[0] in own_attrs:
                out.append(copy.deepcopy(own_attrs.pop(c[0])))
            else:
                out.append(copy.deepcopy(c))
        out.extend(copy.deepcopy(p) for p in own_props.values())
        out.extend(copy.deepcopy(a) for a in own_attrs.values())
        out.extend(copy.deepcopy(s) for s in own_subs.values())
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
