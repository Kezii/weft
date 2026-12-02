#!/bin/sh
# tools/tree-sitter.sh ARGS...: the tree-sitter CLI at a pinned version,
# installed on first use under $WEFT_HOME/tools (a development tool for
# editors/tree-sitter-weft, not a dependency of weft).
#
#   tools/tree-sitter.sh generate    # in editors/tree-sitter-weft, after editing grammar.js
set -e
version=0.25.10
dir="${WEFT_HOME:-/tmp/weft}/tools/tree-sitter-$version"
if [ ! -x "$dir/bin/tree-sitter" ]; then
  echo "installing tree-sitter-cli $version into $dir (once, ~2 minutes)" >&2
  cargo install tree-sitter-cli --version "$version" --locked --root "$dir" >&2
fi
case "$1" in
  generate) shift; exec "$dir/bin/tree-sitter" generate --abi 14 "$@" ;;
  *) exec "$dir/bin/tree-sitter" "$@" ;;
esac
