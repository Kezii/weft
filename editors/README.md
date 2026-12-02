# Editor support

| path | what |
|------|------|
| `tree-sitter-weft/` | tree-sitter grammar and queries (highlights, brackets, indents, outline), for any tree-sitter editor |
| `zed/` | Zed extension: the grammar, the language configuration, and `weft lsp` |

The language server is part of the `weft` binary (`weft lsp`, stdio). Today it
reports errors as you type (unsaved buffers included), with the same checks as
`weft check`. Completion and hover come next.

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

The tree-sitter CLI is a development tool, not a dependency of weft
(`cargo install tree-sitter-cli`):

```sh
cd editors/tree-sitter-weft
tree-sitter generate --abi 14      # regenerates src/ (committed: Zed compiles src/parser.c)
tree-sitter parse ../../examples/usb_c/usb_c.weft
```

Then commit, run `editors/zed/update-grammar.sh` (Zed fetches grammars from
git at a fixed commit), commit `extension.toml`, and reinstall the dev
extension. `tests/run.sh` parses every source with the grammar when the CLI
is installed. The grammar is lenient on purpose: the compiler stays the
reference for what is valid.
