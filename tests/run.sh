#!/bin/sh
# Integration tests for weft.
#
# 1. Every project with a Weft.toml under examples/ runs `weft test`
#    (its netlist must equal a real KiCad schematic).
# 2. Mutations: a copy of a project gets one source change that must be noticed,
#    either as a netlist difference or as a compile error. Without these, a test
#    that passes proves nothing.
# 3. bom.csv: the committed files are up to date and merging keeps hand-written data.
# 4. With --libs: every converted stock KiCad library must load (weft lib sync first).
#
# Usage: tests/run.sh [--libs]
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/weft-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
pass=0
fail=0

ok()   { pass=$((pass + 1)); echo "ok    $1"; }
bad()  { fail=$((fail + 1)); echo "FAIL  $1"; [ -f "$2" ] && sed 's/^/      /' "$2" | head -25; }

(cd "$root/weft" && cargo build --release -q) || exit 1
target=$(cd "$root/weft" && cargo metadata --format-version 1 --no-deps | python3 -c 'import json,sys;print(json.load(sys.stdin)["target_directory"])')
weft="$target/release/weft"

# ---- 1. project tests ----
for manifest in $(find "$root/examples" -name Weft.toml | sort); do
  dir=$(dirname "$manifest")
  name=${dir#"$root"/}
  if (cd "$dir" && "$weft" test) > "$tmp/log" 2>&1; then ok "$name"; else bad "$name" "$tmp/log"; fi
done

# ---- 2. mutations ----
# mutate PROJECT_DIR FILE NAME EXPECT(differ|equal|compile_error) SED_EXPR [FILE2 SED_EXPR2]
# The project directory is copied together with its parent's files, so that
# relative references such as ../usb_c.kicad_sch keep working.
mutate() {
  local proj=$1 file=$2 name=$3 expect=$4 expr=$5 file2=$6 expr2=$7
  local work="$tmp/mut/$name"
  mkdir -p "$work"
  cp -r "$(dirname "$proj")"/. "$work/"
  local copy="$work/$(basename "$proj")"
  sed "$expr" "$proj/$file" > "$copy/$file"
  if cmp -s "$proj/$file" "$copy/$file"; then
    bad "$name: the mutation did not change the source"; return
  fi
  if [ -n "$file2" ]; then
    sed "$expr2" "$proj/$file2" > "$copy/$file2"
    if cmp -s "$proj/$file2" "$copy/$file2"; then
      bad "$name: the second mutation did not change $file2"; return
    fi
  fi
  local got
  if (cd "$copy" && "$weft" check) > "$tmp/log" 2>&1; then
    if (cd "$copy" && "$weft" test) >> "$tmp/log" 2>&1; then got=equal; else got=differ; fi
  else
    got=compile_error
  fi
  if [ "$got" = "$expect" ]; then ok "$name ($got)"; else bad "$name: expected $expect, got $got" "$tmp/log"; fi
  rm -rf "$work"
}

usb="$root/examples/usb_c"
mutate "$usb" usb_c.weft usb_c.swap_rx_pairs  differ        's/j.rx1 ~ mux.rx1;/j.rx1 ~ mux.rx2;/; s/j.rx2 ~ mux.rx2;/j.rx2 ~ mux.rx1;/'
mutate "$usb" usb_c.weft usb_c.wrong_value    differ        's/R(910k)/R(1M)/'
mutate "$usb" bom.csv    usb_c.wrong_fp       differ        '/^R,910k/s/R_0402_1005Metric/R_0603_1608Metric/'
mutate "$usb" usb_c.weft usb_c.extra_part     differ        's/^  nc j.SBU1, j.SBU2;/  j.SBU1 -- R(0R) -- j.SBU2;/'
mutate "$usb" usb_c.weft usb_c.extra_pullup   differ        's/v1v8 -- R(4.7k) -- u.i2c;/v1v8 -- R(4.7k) -- u.i2c;\n  v1v8 -- R(4.7k) -- u.i2c.sda;/'
mutate "$usb" usb_c.weft usb_c.gnd_strap      differ        's/ ~ u.PORT;/;/'
mutate "$usb" usb_c.weft usb_c.cap_flipped    equal         's/a -- C(100nF) -- b;/b -- C(100nF) -- a;/'
mutate "$usb" usb_c.weft usb_c.no_nc          equal         's/^  nc j.SBU1, j.SBU2;//'
mutate "$usb" usb_c.weft usb_c.typo           compile_error 's/u.VDD5 ~ vbus;/u.VDD5 ~ vbuss;/'
mutate "$usb" usb_c.weft usb_c.bad_pin        compile_error 's/u.DIR;/u.DIRR;/'
mutate "$usb" usb_c.weft usb_c.dangling       compile_error 's/v3v3 -- C(100nF) -- gnd;/v3v3 -- C(100nF);/'
mutate "$usb" usb_c.weft usb_c.wrong_type     compile_error 's/Hd3ss3220Config(mux,/Hd3ss3220Config(j,/'
mutate "$usb" usb_c.weft usb_c.swap_pair_order  differ        's/AcCouple(mux.tx1, j.tx1);/AcCouple(mux.tx1, (j["TX1-"], j["TX1+"]));/'
mutate "$usb" usb_c.weft usb_c.swap_tuple       differ        's/(j.CC1, j.CC2) ~ (mux.CC1, mux.CC2);/(j.CC1, j.CC2) ~ (mux.CC2, mux.CC1);/'
mutate "$usb" usb_c.weft usb_c.wrong_iface      compile_error 's/AcCouple(mux.tx1, j.tx1);/AcCouple(mux.i2c, j.tx1);/'
mutate "$usb" usb_c.weft usb_c.tuple_width      compile_error 's/Esd2Pairs(j.usb2, (j.CC1, j.CC2), GND);/Esd2Pairs(j.usb2, (j.CC1, j.CC2, j.SBU1), GND);/'
mutate "$usb" usb_c.weft usb_c.tvs_reversed     differ        's/VBUS -- \[Smf5v0a() -- GND\] -- /tvs = Smf5v0a();\n  tvs.A2 ~ VBUS;\n  tvs.A1 ~ GND;\n  VBUS -- /'
mutate "$usb" usb_c.weft usb_c.pair_to_net      compile_error 's/j.rx1 ~ mux.rx1;/j.rx1 ~ mux.CC1;/'
mutate "$usb" usb_c.weft usb_c.bad_signal       compile_error 's/u.ch1 ~ x;/u.ch1 ~ x.q;/'
mutate "$usb" usb_c.weft usb_c.globs_unused_clash equal       's/^use kicad::Device::{R, C, D_TVS};/use kicad::Device::*;\nuse kicad::Simulation_SPICE::*;/'
mutate "$usb" usb_c.weft usb_c.globs_used_clash compile_error 's/^use kicad::Device::{R, C, D_TVS};/use kicad::Device::*;\nuse kicad::Simulation_SPICE::*;/; s/part Smf5v0a = D_TVS {/part Smf5v0a = D {/'
mutate "$usb" usb_c.weft usb_c.qualified        equal         's/^use kicad::Device::{R, C, D_TVS};/use kicad::Device as dev;/; s/\([^A-Za-z_:]\)\([RC]\)(/\1dev::\2(/g; s/= D_TVS {/= dev::D_TVS {/'
mutate "$usb" usb_c.weft usb_c.not_imported     compile_error 's/^use kicad::Device::{R, C, D_TVS};/use kicad::Device::{R, C};/'
mutate "$usb" usb_c.weft usb_c.cap_flipped_strict differ    's/a -- C(100nF) -- b;/b -- C(100nF) -- a;/' \
       Weft.toml 's/^reference = .*/&\nstrict_pins = true/'
# bom.csv: manufacturing data out of the source
mutate "$usb" bom.csv    usb_c.bom_hole       differ        '/^R,910k/s/,Resistor_SMD.*$/,/'
mutate "$usb" bom.csv    usb_c.bom_row_lost   differ        '/^R,200k/d'
mutate "$usb" bom.csv    usb_c.bom_source_wins equal        '/^Smf5v0a/s/D_SOD-123F/D_SMA/'
mutate "$usb" bom.csv    usb_c.bom_semicolons equal         's/,/;/g'
mutate "$usb" bom.csv    usb_c.bom_dup_row    compile_error '/^R,910k/p'
mutate "$usb" usb_c.weft usb_c.bom_one_override differ      's/a -- C(100nF) -- b;/a -- C(100nF, footprint = "Capacitor_SMD:C_0603_1608Metric") -- b;/'
mutate "$usb" usb_c.weft usb_c.bom_new_group  differ        's/R(910k)/R(1M)/'

dcdc="$root/examples/dcdc_sheet/dcdc"
mutate "$dcdc" dcdc.weft dcdc.wrong_divider   differ        's/R(33k)/R(30k)/'
mutate "$dcdc" dcdc.weft dcdc.missing_boot    differ        's/u.VBST -- C(100nF) -- u.SW;//'

# ---- 3. bom.csv merge ----
# The committed bom.csv files are up to date; merging keeps hand-written cells
# and columns, keeps rows of removed groups that hold something, and is stable.
for manifest in $(find "$root/examples" -name Weft.toml | sort); do
  dir=$(dirname "$manifest"); name=${dir#"$root"/}
  [ -f "$dir/bom.csv" ] || continue
  rm -rf "$tmp/fresh"; cp -r "$(dirname "$dir")" "$tmp/fresh"
  copy="$tmp/fresh/$(basename "$dir")"
  if (cd "$copy" && "$weft" check) > "$tmp/log" 2>&1 && cmp -s "$dir/bom.csv" "$copy/bom.csv"; then
    ok "$name: bom.csv up to date"
  else
    diff "$dir/bom.csv" "$copy/bom.csv" >> "$tmp/log"; bad "$name: bom.csv is stale (run weft check)" "$tmp/log"
  fi
done
work="$tmp/merge"; rm -rf "$work"; cp -r "$root/examples/usb_c" "$work"
sed -i 's/^part,value,qty,refs,footprint$/part,value,qty,refs,footprint,note/; /^R,910k/s/$/,check divider/; $a R,1M,1,R99,Resistor_SMD:R_0402_1005Metric,old value' "$work/bom.csv"
sed -i 's/R(4.7k)/R(4.75k)/' "$work/usb_c.weft"
(cd "$work" && "$weft" check && cp bom.csv bom.1 && "$weft" check) > "$tmp/log" 2>&1
if grep -q '^R,910k,1,R6,Resistor_SMD:R_0402_1005Metric,check divider$' "$work/bom.csv" &&
   grep -q '^R,1M,0,,Resistor_SMD:R_0402_1005Metric,old value$' "$work/bom.csv" &&
   grep -q '^R,4.75k,2,R4 R5,,$' "$work/bom.csv" &&
   grep -q '^R,4.7k,0,,Resistor_SMD:R_0402_1005Metric,$' "$work/bom.csv" &&
   cmp -s "$work/bom.1" "$work/bom.csv"; then
  ok "bom.csv merge keeps hand-written data"
else
  cat "$work/bom.csv" >> "$tmp/log"; bad "bom.csv merge" "$tmp/log"
fi

# ---- 4. stock libraries ----
if [ "$1" = "--libs" ]; then
  libs=$("$weft" lib path)/kicad
  n=0; nfail=0
  for f in "$libs"/*.weft; do
    n=$((n + 1))
    mkdir -p "$tmp/lib"
    cp "$f" "$tmp/lib/lib.weft"
    printf 'use lib;\nmodule Main() {}\n' > "$tmp/lib/main.weft"
    if ! "$weft" check "$tmp/lib/main.weft" > "$tmp/log" 2>&1; then
      nfail=$((nfail + 1)); echo "      $(basename "$f"): $(head -1 "$tmp/log")"
    fi
  done
  if [ "$n" -gt 0 ] && [ "$nfail" -eq 0 ]; then ok "all $n converted libraries load"; else bad "$nfail of $n libraries do not load (run weft lib sync first)"; fi
fi

echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
