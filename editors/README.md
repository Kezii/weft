# Editor support

| path | what |
|------|------|
| `tree-sitter-weft/` | tree-sitter grammar and queries (highlights, brackets, indents, outline), for any tree-sitter editor |
| `zed/` | Zed extension: the grammar, the language configuration, and `weft lsp` |

The language server is part of the `weft` binary (`weft lsp`, stdio):

- **errors** and **warnings** as you type (unsaved buffers included), with the
  same checks as `weft check`, through the whole project (`bom.weft`
  included: required fields, entries that match nothing);
- **completion**: `use kicad::` libraries and their symbols, `std::`; after
  `u.` the pins and interfaces of the part (`["D+"]` for names that are not
  identifiers), after `u.i2c.` or a bundle port its signals; nets, parts and
  modules in a module body; fields in `R(10k, ...)` and in part bodies; pin
  directions; footprints in `footprint = "..."` (stock libraries and the
  project's fp-lib-table); `kicad "Lib:Symbol"`;
- **hover**: a part with its symbol, composition, fields, pins, interfaces
  and datasheet; a part call with what it gets from `bom.weft`; a pin, interface or
  signal; a module's signature.
- **go to definition**, into the sources like in Rust: a part, module or
  interface in the project, in the standard library (`std::iface`) or in a
  converted KiCad library; `u.VDD5` to the pin in the KiCad part, `u.i2c` to
  the `iface` that declares it, `u.i2c.scl` or `a.p` to the signal in the
  interface; ports, nets and components to their declaration; `use` paths to
  the file or item. Library and std files are read-only: they are generated.
- **find references** and **highlight**: every use of a part, module,
  interface, port, net, component, pin, part interface or signal, in the
  project's files (named arguments `Module(port = x)` included). Two names
  are the same symbol when go-to-definition takes them to the same place.
- **rename**, checked: the server elaborates the renamed project and refuses
  the rename if it no longer compiles or if the circuit changes (a net renamed
  onto an existing one would merge them). `weft.lock` is updated in the same
  edit, so designators stay; `bom.weft` names parts like any source file and
  is renamed with them. Names defined in the standard library or in a
  converted KiCad library cannot be renamed. Save the edited `weft.lock`
  buffer too.
- **signature help** in `Module(...)` (ports) and `Part(...)` (value, fields).
- **document symbols** (outline: items, ports, nets, components) and
  **workspace symbols** (parts, modules and interfaces of the project and of
  the libraries it uses).
- **inlay hints**: the designators the next build assigns, after each part
  call (`R(10k) R3`; a call in a module used three times shows three), what
  each `bom.weft` entry matches (`C(100nF) 6× C1 C2 C3 +3`), and,
  as type hints, the direction of a pin and the type of a part interface
  (`u.VIN: PowerIn`, `u.i2c: I2c`). Zed shows inlay hints only when enabled.
  Enable them globally, `"inlay_hints": { "enabled": true }` at the top level
  of the settings (turn them off for other languages with
  `"languages": { "<Language>": { "inlay_hints": { "enabled": false } } }`):
  a `"languages": { "Weft": ... }` entry is rejected by Zed's settings schema
  for a dev extension and does not take effect. `show_type_hints` and
  `show_other_hints` turn the two kinds on and off separately.
- **code actions** (quick fixes on a diagnostic): a name that is not defined
  gets `Import X from kicad::Lib` (one action per project file, standard
  library file, project library or already converted KiCad library that
  defines it; the `use` goes into the braces of a `use` of the same file, else
  after the last `use`), an unknown namespace `Add use kicad::Lib;`, and parts
  that lack a field `[bom] required` asks for get `Add R(10k) to bom.weft`
  (and one action for all of them): an entry with the missing fields empty
  for you to fill in, before the closing `}` of the `bom` block, plus the
  `use` of the part; `bom.weft` is created when it does not exist. The
  actions work from data attached to the diagnostics, not from the messages.

While the line being typed does not parse, the server resolves names on the
buffer without that line, or on the last version of the file that loaded.

## Zed

1. Build weft and put it on the PATH (or set `lsp.weft.binary.path` in Zed's
   settings, see below):

   ```sh
   cd weft && cargo build --release
   ln -s "$(cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')/release/weft" ~/.local/bin/weft
   ```

2. In Zed: command palette, `zed: install dev extension`, choose `editors/zed`.
   Zed builds the extension with rustup (it installs the wasm target itself)
   and the grammar from the commit named in `extension.toml`.

Without weft on the PATH:

```json
{ "lsp": { "weft": { "binary": { "path": "/path/to/weft" } } } }
```

The files under `zed/languages/weft/*.scm` are links to
`tree-sitter-weft/queries/`, so there is one copy of the queries.

## Changing the grammar

The syntax is described twice: by the compiler (`weft/src/parse.rs`, the
reference) and by this grammar (for editors). A syntax change goes in both:

```sh
cd editors/tree-sitter-weft
$EDITOR grammar.js
../../tools/tree-sitter.sh generate     # regenerates src/ (committed: Zed compiles src/parser.c)
git commit ...                          # grammar.js and src/
../zed/update-grammar.sh                # Zed fetches the grammar from git, at a commit
git commit editors/zed/extension.toml
```

`tools/tree-sitter.sh` is the tree-sitter CLI at a pinned version, installed
under `$WEFT_HOME/tools` on first use. `tests/run.sh` fails when `src/` is
stale, when the grammar cannot parse a source the compiler accepts, or when
`extension.toml` names an older grammar commit. The grammar is lenient on
purpose: the compiler stays the reference for what is valid.
