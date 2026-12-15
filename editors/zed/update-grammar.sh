#!/bin/sh
# Points extension.toml at the grammar in this repository (on GitHub): Zed
# fetches grammars from git, at a commit, so run this after committing a
# change to editors/tree-sitter-weft (then commit extension.toml too).
set -e
here=$(cd "$(dirname "$0")" && pwd)
repo_url="https://github.com/Kezii/weft"
repo=$(git -C "$here" rev-parse --show-toplevel)
rev=$(git -C "$repo" log -1 --format=%H -- editors/tree-sitter-weft)
[ -n "$rev" ] || { echo "commit editors/tree-sitter-weft first" >&2; exit 1; }
sed -i "s|^repository = .*|repository = \"$repo_url\"|; s|^rev = .*|rev = \"$rev\"|" "$here/extension.toml"
echo "extension.toml: grammar at $rev"
