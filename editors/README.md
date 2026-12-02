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
