#!/bin/sh
# rustlex.sh FILE...  — checks that each .weft file is valid input for a Rust
# macro, using rustc itself. tests/run.sh uses it to keep weft's lexer in
# agreement with rustc.
# It wraps the file in `eat! { ... }` with a macro_rules that accepts any token.
out=${TMPDIR:-/tmp}/weft-rustlex.$$
mkdir -p "$out"
status=0
for f in "$@"; do
  { printf 'macro_rules! eat { ($($t:tt)*) => {} }\neat! {\n'; cat "$f"; printf '\n}\nfn main() {}\n'; } > "$out/check.rs"
  if rustc --edition 2024 --emit=metadata -o "$out/check.rmeta" "$out/check.rs" 2> "$out/err.txt"; then
    echo "ok    $f"
  else
    status=1
    echo "ERROR $f"
    # line numbers are shifted by 2 because of the wrapper header
    grep -A3 '^error' "$out/err.txt" | sed 's/^/      /'
  fi
done
rm -rf "$out"
exit $status
