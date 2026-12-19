#!/usr/bin/env bash
# Integration tests for weft.
#
# 1. Every project with a Weft.toml under examples/ runs `weft test`
#    (its netlist must equal a real KiCad schematic).
# 2. Mutations: a copy of a project gets one source change that must be noticed,
#    either as a netlist difference or as a compile error. Without these, a test
#    that passes proves nothing.
# 3. weft.lock is up to date and designators survive reordering; `weft bom`
#    exports the table and enforces [bom] required.
# 4. The lexer accepts and rejects exactly what rustc does (tests/lex/cases.txt).
# 5. The language server and the tree-sitter grammar (editors/).
# 6. With --libs: every converted stock KiCad library must load (weft lib sync first).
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

# ---- 0. style: rustfmt (weft/rustfmt.toml) and clippy without warnings ----
if (cd "$root/weft" && cargo fmt --check) > "$tmp/log" 2>&1; then
  ok "rustfmt: sources formatted"
else
  echo "run: cd weft && cargo fmt" >> "$tmp/log"
  bad "rustfmt: sources not formatted" "$tmp/log"
fi
if (cd "$root/weft" && cargo clippy --release -q -- -D warnings) > "$tmp/log" 2>&1; then
  ok "clippy: no warnings"
else
  bad "clippy: warnings" "$tmp/log"
fi

if (cd "$root/weft" && cargo test --release -q) > "$tmp/log" 2>&1; then
  ok "cargo test: unit tests"
else
  bad "cargo test: unit tests" "$tmp/log"
fi

# ---- 1. project tests ----
for manifest in $(find "$root/examples" -name Weft.toml | sort); do
  dir=$(dirname "$manifest")
  name=${dir#"$root"/}
  if grep -q '^\[\[test\]\]' "$manifest"; then
    if (cd "$dir" && "$weft" test) > "$tmp/log" 2>&1; then ok "$name"; else bad "$name" "$tmp/log"; fi
  else
    if (cd "$dir" && "$weft" check) > "$tmp/log" 2>&1; then ok "$name (check)"; else bad "$name (check)" "$tmp/log"; fi
  fi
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
mutate "$usb" bom.weft   usb_c.wrong_fp       differ        's/^}$/  R(910k) { footprint = "Resistor_SMD:R_0603_1608Metric"; }\n}/'
mutate "$usb" usb_c.weft usb_c.extra_part     differ        's/^  nc j.SBU1, j.SBU2;/  j.SBU1 -- R(0R) -- j.SBU2;/'
mutate "$usb" usb_c.weft usb_c.extra_pullup   differ        's/v1v8 -- R(4.7k) -- u.i2c;/v1v8 -- R(4.7k) -- u.i2c;\n  v1v8 -- R(4.7k) -- u.i2c.sda;/'
mutate "$usb" usb_c.weft usb_c.gnd_strap      compile_error 's/ ~ u.PORT;/;/'
mutate "$usb" usb_c.weft usb_c.cap_flipped    equal         's/a -- C(100nF) -- b;/b -- C(100nF) -- a;/'
mutate "$usb" usb_c.weft usb_c.no_nc          compile_error 's/^  nc j.SBU1, j.SBU2;//'
mutate "$usb" usb_c.weft usb_c.typo           compile_error 's/u.VDD5 ~ vbus;/u.VDD5 ~ vbuss;/'
mutate "$usb" usb_c.weft usb_c.bad_pin        compile_error 's/u.DIR;/u.DIRR;/'
mutate "$usb" usb_c.weft usb_c.dangling       compile_error 's/v3v3 -- C(100nF) -- gnd;/v3v3 -- C(100nF);/'
mutate "$usb" usb_c.weft usb_c.wrong_type     compile_error 's/Hd3ss3220Config(mux,/Hd3ss3220Config(j,/'
mutate "$usb" usb_c.weft usb_c.swap_pair_order  differ        's/AcCouple(mux.tx1, j.tx1);/AcCouple(mux.tx1, (j["TX1-"], j["TX1+"]));/'
mutate "$usb" usb_c.weft usb_c.swap_tuple       differ        's/(j.CC1, j.CC2) ~ (mux.CC1, mux.CC2);/(j.CC1, j.CC2) ~ (mux.CC2, mux.CC1);/'
mutate "$usb" usb_c.weft usb_c.wrong_iface      compile_error 's/AcCouple(mux.tx1, j.tx1);/AcCouple(mux.i2c, j.tx1);/'
mutate "$usb" usb_c.weft usb_c.duplicate_port   compile_error 's/(u: Hd3ss3220, vbus, v3v3, v1v8, gnd)/(u: Hd3ss3220, vbus, v1v8, v1v8, gnd)/'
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
# bom.weft: manufacturing data out of the source
mutate "$usb" bom.weft   usb_c.bom_entry_lost differ        '/^  R {/d'
mutate "$usb" bom.weft   usb_c.bom_value_first equal        's/^}$/  R(910k) { footprint = "Resistor_SMD:R_0402_1005Metric"; }\n}/; s/^  R { footprint = "Resistor_SMD:R_0402_1005Metric"; }/  R { footprint = "Resistor_SMD:R_0603_1608Metric"; }\n  R(0R) { footprint = "Resistor_SMD:R_0402_1005Metric"; }\n  R(200k) { footprint = "Resistor_SMD:R_0402_1005Metric"; }\n  R(4.7k) { footprint = "Resistor_SMD:R_0402_1005Metric"; }/'
mutate "$usb" bom.weft   usb_c.bom_source_wins equal        's/Diode_SMD:D_SOD-123F/Diode_SMD:D_SMA/' \
  usb_c.weft 's/value = "SMF5.0A";/& footprint = "Diode_SMD:D_SOD-123F";/'
mutate "$usb" bom.weft   usb_c.bom_dup_entry  compile_error '/^  R {/p'
mutate "$usb" bom.weft   usb_c.bom_value_spelling differ    's/^}$/  R(4k7) { footprint = "Resistor_SMD:R_0603_1608Metric"; }\n}/'
mutate "$usb" bom.weft   usb_c.bom_value_field compile_error 's/^  R {/  R { value = "1k";/'
mutate "$usb" bom.weft   usb_c.bom_unknown_part compile_error 's/^  R {/  Rx {/'
mutate "$usb" bom.weft   usb_c.bom_not_a_part compile_error 's/^use kicad::Device::{R, C};/&\nuse usb_c::AcCouple;/; s/^}$/  AcCouple { MPN = "x"; }\n}/'
mutate "$usb" bom.weft   usb_c.bom_def_inside compile_error '$a part X = R { }'
mutate "$usb" usb_c.weft usb_c.bom_in_source_overridden equal '$a bom { R { footprint = "Resistor_SMD:R_0603_1608Metric"; } }'
mutate "$usb" usb_c.weft usb_c.bom_in_source_fallback   differ '$a bom { R { footprint = "Resistor_SMD:R_0603_1608Metric"; } }' \
       bom.weft '/^  R {/d'
mutate "$usb" usb_c.weft usb_c.bom_one_override differ      's/a -- C(100nF) -- b;/a -- C(100nF, footprint = "Capacitor_SMD:C_0603_1608Metric") -- b;/'
mutate "$usb" usb_c.weft usb_c.bom_new_group  differ        's/R(910k)/R(1M)/'

# The dcdc example uses [sheets] (KiCad annotates): here a copy in the mode
# where weft is the schematic (top Buck, its own weft.lock), with the build of
# the unchanged source as the reference.
dcdc="$tmp/dcdc_pure/dcdc"
rm -rf "$tmp/dcdc_pure"; mkdir -p "$tmp/dcdc_pure"; cp -r "$root/examples/kicad_project_integration/dcdc" "$dcdc"
printf '[package]\nname = "dcdc"\nsource = "dcdc.weft"\nref_base = 200\n\n[[test]]\nname = "unchanged"\nreference = "../reference.kicad_sch"\n' > "$dcdc/Weft.toml"
sed -i 's/^module Buck(/module Root(/' "$dcdc/dcdc.weft"
if (cd "$dcdc" && "$weft" build -o ../reference.kicad_sch && "$weft" test) > "$tmp/log" 2>&1; then
  ok "dcdc: the copy where weft is the schematic builds and passes its test"
else
  bad "dcdc: the copy where weft is the schematic builds and passes its test" "$tmp/log"
fi
mutate "$dcdc" dcdc.weft dcdc.wrong_divider   differ        's/R(33k)/R(30k)/'
mutate "$dcdc" dcdc.weft dcdc.missing_boot    compile_error 's/u.VBST -- C(100nF) -- u.SW;//'
mutate "$dcdc" dcdc.weft dcdc.inputs_only     compile_error 's/  VIN -- R(100k) -- u.EN;//; s/Feedback(VOUT, u.VFB, GND);/u.VFB ~ u.EN;/'
mutate "$dcdc" dcdc.weft dcdc.two_outputs     compile_error 's/  u.SW -- L(4.7uH) -- VOUT;/  u.SW -- L(4.7uH) -- VOUT;\n  u2 = TPS563200();\n  u2.SW ~ u.SW;/'
mutate "$dcdc" dcdc.weft dcdc.nc_connected    compile_error 's/^use kicad::Regulator_Switching::TPS563200;/&\nuse kicad::Comparator::LM319;/; s/^  u.GND ~ GND;/&\n  cmp = LM319();\n  cmp.NC ~ GND;/'

# ---- 2c. the top module is `Root`: named, never guessed ----
top="$tmp/top"; rm -rf "$top"; mkdir -p "$top"
printf '[package]\nname = "top"\nsource = "t.weft"\n' > "$top/Weft.toml"
printf 'use kicad::Device::R;\nmodule Board(a, b) {\n  a -- R(1k) -- b;\n}\n' > "$top/t.weft"
if (cd "$top" && "$weft" build -o "$tmp/top.kicad_sch") > "$tmp/log" 2>&1; then
  bad "top: a file without \`Root\` does not compile (it did)" "$tmp/log"
elif [ -f "$tmp/top.kicad_sch" ] || ! grep -q 'no `Root` module: the top module must be called `Root`' "$tmp/log"; then
  bad "top: a file without \`Root\` does not compile" "$tmp/log"
else
  ok "top: a file without \`Root\` does not compile"
fi
printf '[package]\nname = "top"\nsource = "t.weft"\ntop = "Board"\n' > "$top/Weft.toml"
if (cd "$top" && "$weft" check) > "$tmp/log" 2>&1 || ! grep -q 'unknown field `top`' "$tmp/log"; then
  bad "top: \`top =\` is not a setting any more (it was accepted)" "$tmp/log"
else
  ok "top: \`top =\` is not a setting any more"
fi
printf '[package]\nname = "top"\nsource = "t.weft"\n' > "$top/Weft.toml"
printf 'use kicad::Device::R;\nmodule Root(a, b) {\n  a -- R(1k) -- b;\n}\n\nmodule Spare(a, b) {\n  a -- R(2k) -- b;\n}\n' > "$top/t.weft"
if (cd "$top" && "$weft" check) > "$tmp/log" 2>&1 &&
   grep -q 't.weft:6:1: warning: module `Spare` is dead code: nothing calls it' "$tmp/log"; then
  ok "dead code: a module no entry point reaches is a warning"
else
  bad "dead code: a module no entry point reaches is a warning" "$tmp/log"
fi

# ---- 3. weft.lock and the BOM ----
# The committed lock is up to date.
for manifest in $(find "$root/examples" -name Weft.toml | sort); do
  dir=$(dirname "$manifest"); name=${dir#"$root"/}
  rm -rf "$tmp/fresh"; cp -r "$(dirname "$dir")" "$tmp/fresh"
  copy="$tmp/fresh/$(basename "$dir")"
  grep -q '^\[sheets\]' "$manifest" && continue   # KiCad numbers sheets: no lock
  if ! (cd "$copy" && "$weft" check) > "$tmp/log" 2>&1; then
    bad "$name: weft check failed" "$tmp/log"
    continue
  fi
  for f in weft.lock; do
    if [ -f "$dir/$f" ] && cmp -s "$dir/$f" "$copy/$f"; then
      ok "$name: $f up to date"
    else
      diff "$dir/$f" "$copy/$f" >> "$tmp/log"; bad "$name: $f is missing or stale (run weft check)" "$tmp/log"
    fi
  done
done
# `weft bom`: the table, one row per part, value and fields; a component
# without a required field is a warning for check and an error for the export.
work="$tmp/bom"; rm -rf "$work"; cp -r "$root/examples/usb_c" "$work"
sed -i 's/^}$/  C(100nF) { LCSC = "C1525"; }\n  R(1M) { LCSC = "C1"; }\n}/' "$work/bom.weft"
if (cd "$work" && "$weft" bom -o out.csv) > "$tmp/log" 2>&1 &&
   grep -q '^part,value,qty,refs,footprint,LCSC$' "$work/out.csv" &&
   grep -q '^C,100nF,6,C1 C2 C3 C4 C5 C6,Capacitor_SMD:C_0402_1005Metric,C1525$' "$work/out.csv" &&
   grep -q '^R,4.7k,2,R4 R5,Resistor_SMD:R_0402_1005Metric,$' "$work/out.csv" &&
   grep -q 'bom.weft:[0-9]*:[0-9]*: warning: no component is a `R` with value `1M`' "$tmp/log"; then
  ok "weft bom: the table"
else
  cat "$work/out.csv" >> "$tmp/log"; bad "weft bom: the table" "$tmp/log"
fi
# JLCPCB format: Comment,Designator,Footprint,LCSC Part #; designators in one cell
if (cd "$work" && "$weft" bom --format jlcpcb -o jlc.csv) > "$tmp/log" 2>&1 &&
   [ "$(head -1 "$work/jlc.csv")" = 'Comment,Designator,Footprint,LCSC Part #' ] &&
   grep -qx '100nF,"C1,C2,C3,C4,C5,C6",C_0402_1005Metric,C1525' "$work/jlc.csv" &&
   grep -qx '4.7k,"R4,R5",R_0402_1005Metric,' "$work/jlc.csv"; then
  ok "weft bom --format jlcpcb"
else
  cat "$work/jlc.csv" >> "$tmp/log"; bad "weft bom --format jlcpcb" "$tmp/log"
fi
# `fitted = false` (DNP): marked in the table, left out of the JLCPCB assembly BOM
dwork="$tmp/dnp"; rm -rf "$dwork"; mkdir -p "$dwork"
printf '[package]\nname = "t"\nsource = "t.weft"\n[bom]\nrequired = ["footprint", "LCSC"]\n' > "$dwork/Weft.toml"
printf 'part R = kicad "Device:R" { prefix = "R"; pins 1, 2 : Passive; }\npart C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }\nmodule Root() {\n  net A, B;\n  A -- R(1k) -- B;  A -- C(1u) -- B;\n}\n' > "$dwork/t.weft"
printf 'use t::{R, C};\nbom {\n  R     { fitted = false; footprint = "F"; }\n  C(1u) { footprint = "F"; LCSC = "x"; }\n}\n' > "$dwork/bom.weft"
if (cd "$dwork" && "$weft" bom -o out.csv && "$weft" bom --format jlcpcb -o jlc.csv) > "$tmp/log" 2>&1 &&
   grep -q 'part,value,qty,refs,footprint,LCSC,fitted' "$dwork/out.csv" &&
   grep -qx 'C,1u,1,C1,F,x,yes' "$dwork/out.csv" && grep -qx 'R,1k,1,R1,F,,no' "$dwork/out.csv" &&
   [ "$(tail -n +2 "$dwork/jlc.csv")" = '1u,C1,F,x' ]; then
  ok "weft bom: fitted = false is marked in the table, out of the JLCPCB BOM"
else
  cat "$dwork/out.csv" "$dwork/jlc.csv" >> "$tmp/log" 2>/dev/null; bad "weft bom: fitted = false (DNP)" "$tmp/log"
fi
printf '\n[bom]\nrequired = ["footprint", "LCSC"]\n' >> "$work/Weft.toml"
if (cd "$work" && "$weft" check) > "$tmp/log" 2>&1 && grep -q '`R(910k)` (R6): no `LCSC`' "$tmp/log" &&
   ! (cd "$work" && "$weft" bom -o out2.csv) >> "$tmp/log" 2>&1 && [ ! -f "$work/out2.csv" ]; then
  ok "weft bom: a missing required field warns in check, fails the export"
else
  bad "weft bom: required fields" "$tmp/log"
fi

# Which entry applies (dcdc: C0805 = C { footprint = 0805 }; bom.weft has
# R, C (0402) and L(4.7uH) entries): an entry for C covers C0805, values
# compare by magnitude, an entry is what it says plus what the entries covering
# it say, it does not apply where that contradicts the source (and says why),
# the one agreeing with more of the source wins, two equal ones are an error.
bom_case() {
  local name=$1 entries=$2 want=$3
  local work="$tmp/bomcase/$name"; rm -rf "$work"; mkdir -p "$work"
  cp -r "$tmp/dcdc_pure"/. "$work/"
  local d="$work/dcdc"
  python3 -c "import sys; p=sys.argv[1]; s=open(p).read(); open(p,'w').write(s.replace('\n}\n', '\n' + sys.argv[2] + '\n}\n') + 'use dcdc::C0805;\n')" "$d/bom.weft" "$entries"
  (cd "$d" && "$weft" bom -o out.csv; cat out.csv) > "$tmp/log" 2>&1
  if grep -qF -- "$want" "$tmp/log"; then ok "bom: $name"; else echo "want: $want" >> "$tmp/log"; bad "bom: $name" "$tmp/log"; fi
}
bom_case inherited_and_spelled \
  '  C(10u) { footprint = "Capacitor_SMD:C_0805_2012Metric"; LCSC = "C15850"; }' \
  'C0805,10uF,2,C201 C202,Capacitor_SMD:C_0805_2012Metric,C15850'
bom_case contradiction_explained \
  '  C(22uF) { footprint = "Capacitor_SMD:C_0402_1005Metric"; LCSC = "C59461"; }' \
  '`C(22uF)` (line 11) does not apply to C205: it sets `footprint` = `Capacitor_SMD:C_0402_1005Metric`, the source `Capacitor_SMD:C_0805_2012Metric`'
bom_case covering_entry_counts \
  '  C(22uF) { LCSC = "C59461"; }' \
  '`C(22uF)` (line 11) does not apply to C205: it sets `footprint` = `Capacitor_SMD:C_0402_1005Metric` (from `C` at line 9), the source `Capacitor_SMD:C_0805_2012Metric`'
bom_case covered_value_entry \
  '  C(100n) { LCSC = "C1525"; }' \
  'C,100nF,2,C203 C204,Capacitor_SMD:C_0402_1005Metric,C1525'
bom_case agreeing_wins \
  '  C0805(10uF) { LCSC = "A"; }
  C0805(10uF) { footprint = "Capacitor_SMD:C_0805_2012Metric"; LCSC = "B"; }' \
  'C0805,10uF,2,C201 C202,Capacitor_SMD:C_0805_2012Metric,B'
bom_case shadowed \
  '  C0805(10uF) { LCSC = "A"; }
  C0805(10uF) { footprint = "Capacitor_SMD:C_0805_2012Metric"; LCSC = "B"; }' \
  'bom.weft:11:3: warning: never applies: C201 C202 take a more specific entry'
bom_case ambiguous \
  '  L(4u7) { LCSC = "C1"; }' \
  'L201 match both `L(4.7uH)` here and `L(4u7)` at line 11'

# Edge cases of bom.weft on scratch projects that need no KiCad library (the
# symbols are only names). bomx NAME EXIT SOURCE BOM WANT...: `weft bom` must
# exit with EXIT and its output (messages, then the table) must contain each
# WANT line, or not contain it when it starts with `!`. $BOMX_TOML adds
# Weft.toml lines (a `[bom]` table). bom.weft starts on line 1.
bomx_parts='part R = kicad "Device:R" { prefix = "R"; pins 1, 2 : Passive; }
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }
part C0805 = C { footprint = "F0805"; }
part C0805X = C0805 { }'
bomx() {
  local name=$1 want_rc=$2 src=$3 bomtxt=$4; shift 4
  local work="$tmp/bomx/$name"; rm -rf "$work"; mkdir -p "$work"
  printf '[package]\nname = "t"\nsource = "t.weft"\n%s\n' "$BOMX_TOML" > "$work/Weft.toml"
  printf '%s\nmodule Root() {\n  net A, B;\n%s\n}\n' "$bomx_parts" "$src" > "$work/t.weft"
  printf '%s\n' "$bomtxt" > "$work/${BOMX_FILE:-bom.weft}"
  (cd "$work" && "$weft" bom -o out.csv; echo "exit=$?"; cat out.csv 2>/dev/null) > "$tmp/log" 2>&1
  local good=1 w
  grep -qx "exit=$want_rc" "$tmp/log" || { good=0; echo "want: exit=$want_rc" >> "$tmp/log"; }
  for w in "$@"; do
    case $w in
      '!'*) if grep -qF -- "${w#!}" "$tmp/log"; then good=0; echo "unwanted: ${w#!}" >> "$tmp/log"; fi ;;
      *) grep -qF -- "$w" "$tmp/log" || { good=0; echo "want: $w" >> "$tmp/log"; } ;;
    esac
  done
  if [ $good = 1 ]; then ok "bom: $name"; else bad "bom: $name" "$tmp/log"; fi
}
# no requirement unless a case says so: only the table's content matters
BOMX_TOML='[bom]
required = []'

# values compare by magnitude, whatever the spelling, the unit or the case of k
bomx value_spellings 0 \
  '  A -- R(4k7) -- B;  A -- C(0.1u) -- B;  A -- R(2.2k) -- B;  A -- C(10u) -- B;' \
  'use t::{R, C};
bom {
  R(4.7kΩ) { footprint = "FA"; }
  C(100nF) { footprint = "FB"; }
  R(2200)  { footprint = "FC"; }
  C(10µF)  { footprint = "FD"; }
}' \
  'R,4k7,1,R1,FA' 'C,0.1u,1,C1,FB' 'R,2.2k,1,R2,FC' 'C,10u,1,C2,FD' '!warning'
bomx value_mismatch 0 \
  '  A -- R(1M) -- B;  A -- R(4k7) -- B;  A -- C(10U) -- B;' \
  'use t::{R, C};
bom {
  R(1m)  { footprint = "milli"; }
  R(47k) { footprint = "47k"; }
  C(10u) { footprint = "lower"; }
  R      { footprint = "Fr"; }
}' \
  'bom.weft:3:3: warning: no component is a `R` with value `1m`' \
  'bom.weft:4:3: warning: no component is a `R` with value `47k`' \
  'bom.weft:5:3: warning: no component is a `C` with value `10u`' \
  'R,1M,1,R1,Fr' 'C,10U,1,C1,' '!milli,'
# an entry for a part covers the parts derived from it, not the other way round
bomx lineage 0 \
  '  A -- C(1u) -- B;  A -- C0805(2u) -- B;  A -- C0805X(3u) -- B;' \
  'use t::{C, C0805, C0805X};
bom {
  C      { MPN = "base"; }
  C0805  { LCSC = "mid"; }
}' \
  'part,value,qty,refs,footprint,LCSC,MPN' 'C,1u,1,C1,,,base' 'C0805,2u,1,C2,F0805,mid,base' 'C0805X,3u,1,C3,F0805,mid,base' '!warning'
bomx derived_entry_not_on_base 0 \
  '  A -- C(1u) -- B;' \
  'use t::{C, C0805};
bom {
  C0805  { LCSC = "mid"; }
}' \
  'bom.weft:3:3: warning: no component is a `C0805`' 'C,1u,1,C1,' '!mid'
# the most derived entry first, then the ones it agrees with
bomx specificity 0 \
  '  A -- C0805(10u) -- B;  A -- C(10u) -- B;  A -- C(22u) -- B;' \
  'use t::{C, C0805};
bom {
  C(10u)  { LCSC = "val"; }
  C       { LCSC = "any"; MPN = "m-any"; }
  C0805   { LCSC = "d0805"; }
}' \
  'C0805,10u,1,C1,F0805,d0805,m-any' 'C,10u,1,C2,,val,m-any' 'C,22u,1,C3,,any,m-any' '!warning'
# two entries equally specific for one component: an error naming both, no table
bomx ambiguous_value_spelling 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R(1k)    { LCSC = "a"; }
  R(1000)  { MPN = "b"; }
}' \
  'bom.weft:3:3: error: R1 match both `R(1k)` here and `R(1000)` at line 4' '!part,value'
bomx ambiguity_resolved_by_source_field 0 \
  '  A -- R(1k, footprint = "F1") -- B;  A -- R(2k, footprint = "F2") -- B;' \
  'use t::R;
bom {
  R { footprint = "F1"; LCSC = "a"; }
  R { footprint = "F2"; MPN = "b"; }
}' \
  'R,1k,1,R1,F1,a,' 'R,2k,1,R2,F2,,b' '!error'
# an entry whose field contradicts the source does not apply, and the message says which field
bomx contradiction_names_field 0 \
  '  A -- C0805(22u) -- B;' \
  'use t::{C, C0805};
bom {
  C(22u)  { footprint = "F0402"; LCSC = "x"; }
}' \
  'bom.weft:3:3: warning: `C(22u)` (line 3) does not apply to C1: it sets `footprint` = `F0402`, the source `F0805`' \
  'C0805,22u,1,C1,F0805' '!LCSC'
bomx contradiction_on_instance 0 \
  '  A -- R(1k, footprint = "FX") -- B;' \
  'use t::R;
bom {
  R(1k)  { footprint = "F1"; LCSC = "x"; }
}' \
  'it sets `footprint` = `F1`, the source `FX`' 'R,1k,1,R1,FX' '!LCSC'
# fields from the covering entries, except the ones the part's definition sets
bomx inheritance 0 \
  '  A -- C(100n) -- B;  A -- C0805(10u) -- B;' \
  'use t::{C, C0805};
bom {
  C           { footprint = "F0402"; MPN = "base"; }
  C(100n)     { LCSC = "c100n"; }
  C0805(10u)  { LCSC = "c10u"; }
}' \
  'C,100n,1,C1,F0402,c100n,base' 'C0805,10u,1,C2,F0805,c10u,base' '!warning'
bomx inheritance_conflict 0 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R      { footprint = "F1"; LCSC = "a"; }
  R(1k)  { footprint = "F2"; MPN = "m"; }
}' \
  'R,1k,1,R1,F2,a,m' 'bom.weft:3:3: warning: never applies: R1 take a more specific entry'
# [bom] required: the groups without a field, and the entries that would have given it
BOMX_TOML='[bom]
required = ["footprint", "LCSC"]'
bomx required_missing 1 \
  '  A -- R(1k) -- B;  A -- R(1k) -- B;  A -- R(2k) -- B;  A -- C(1u) -- B;  A -- C0805(1u) -- B;' \
  'use t::{R, C};
bom {
  R(2k)  { footprint = "F"; LCSC = "x"; }
  R      { LCSC = "y"; }
}' \
  '`C(1u)` (C1): no `footprint`, `LCSC` (required by [bom] in Weft.toml)' \
  '`C0805(1u)` (C2): no `LCSC` (required by [bom] in Weft.toml)' \
  '`R(1k)` (R1 R2): no `footprint` (required by [bom] in Weft.toml)' \
  'error: BOM not exported: 3 group(s) without a required field' '!`R(2k)`' '!part,value'
bomx required_by_inheritance 0 \
  '  A -- R(1k) -- B;  A -- R(2k) -- B;' \
  'use t::R;
bom {
  R      { footprint = "F"; }
  R(1k)  { LCSC = "x"; }
  R(2k)  { LCSC = "y"; }
}' \
  'part,value,qty,refs,footprint,LCSC' 'R,1k,1,R1,F,x' 'R,2k,1,R2,F,y' '!warning'
bomx required_explained 1 \
  '  A -- C0805(22u) -- B;' \
  'use t::C;
bom {
  C(22u)  { footprint = "F0402"; LCSC = "x"; }
}' \
  'bom.weft:3:3: warning: `C0805(22u)` (C1): no `LCSC` (required by [bom] in Weft.toml); `C(22u)` (line 3) does not apply to C1: it sets `footprint` = `F0402`, the source `F0805`'
BOMX_TOML='[bom]
required = []'
bomx required_none 0 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
}' \
  'part,value,qty,refs,footprint' 'R,1k,1,R1,' '!warning'
BOMX_TOML='[bom]
file = "parts.weft"'
BOMX_FILE=parts.weft bomx custom_file 0 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R { footprint = "F"; }
}' \
  'R,1k,1,R1,F' '!warning'
# an empty BOM file: nothing applies, the default requires a footprint
BOMX_TOML=
bomx empty_file 1 '  A -- R(1k) -- B;' '' \
  'warning: `R(1k)` (R1): no `footprint`' 'error: BOM not exported'
# an empty value (the placeholder of the code action) is still missing
bomx required_empty_value 1 '  A -- R(1k) -- B;' 'use t::R;
bom {
  R { footprint = ""; }
}' \
  'warning: `R(1k)` (R1): no `footprint`' 'error: BOM not exported'
# entries that match nothing are warnings, positioned on the entry
bomx matches_nothing 0 \
  '  A -- R(1k) -- B;' \
  'use t::{R, C};
bom {
  C      { footprint = "F"; }
  R(2k)  { footprint = "F"; }
  R(1k)  { footprint = "F"; }
}' \
  'bom.weft:3:3: warning: no component is a `C`' 'bom.weft:4:3: warning: no component is a `R` with value `2k`' 'R,1k,1,R1,F' '!bom.weft:5'
# errors in the BOM file, with positions
bomx parse_errors 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R { footprint = "F" }
  R(1k { LCSC = "m"; }
}' \
  'bom.weft:3:23: error: expected `;`, found the end of the block' 'bom.weft:4:4: error: unclosed `(`' '!part,value'
bomx parse_errors_values 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R() { LCSC = "a"; }
  R(1k) { LCSC = "a"; LCSC = "b"; }
  R(1k, 2) { }
}' \
  'bom.weft:3:5: error: expected a value' 'bom.weft:4:23: error: field `LCSC` set twice' 'bom.weft:5:7: error: a BOM entry takes a single value'
bomx unterminated_string 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R { footprint = "F; }
}' \
  'bom.weft:3:19: error: unterminated string'
bomx unknown_name 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  Rx { LCSC = "a"; }
}' \
  'bom.weft:3:3: error'
bomx value_as_field 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R { value = "1"; }
}' \
  'bom.weft:3:7: error: the value goes in parentheses'
# `fitted = false` (DNP): exempt from [bom] required except `footprint`
BOMX_TOML='[bom]
required = ["footprint", "LCSC"]'
bomx fitted_required_exempt 0 \
  '  A -- R(1k) -- B;  A -- C(1u) -- B;' \
  'use t::{R, C};
bom {
  R      { fitted = false; footprint = "F"; }
  C(1u)  { footprint = "F"; LCSC = "x"; }
}' \
  'part,value,qty,refs,footprint,LCSC,fitted' 'C,1u,1,C1,F,x,yes' 'R,1k,1,R1,F,,no' '!warning'
bomx fitted_missing_footprint 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R { fitted = false; }
}' \
  'warning: `R(1k)` (R1): no `footprint`' 'error: BOM not exported' '!no `LCSC`'
BOMX_TOML='[bom]
required = []'
bomx fitted_inherits 0 \
  '  A -- R(1k) -- B;  A -- R(2k) -- B;' \
  'use t::R;
bom {
  R      { footprint = "F"; fitted = false; }
  R(2k)  { fitted = true; }
}' \
  'part,value,qty,refs,footprint,fitted' 'R,1k,1,R1,F,no' 'R,2k,1,R2,F,yes' '!warning'
bomx fitted_string 1 \
  '  A -- R(1k) -- B;' \
  'use t::R;
bom {
  R { fitted = "false"; }
}' \
  'error: field `fitted` takes `true` or `false`' '!part,value'

# weft.lock: designators follow what a component connects, not where it is
# written. lock_case NAME PROJECT FILE PYTHON_EXPR EXPECTED_LOCK_DIFF
lock_case() {
  local name=$1 proj=$2 file=$3 expr=$4 want=$5
  local work="$tmp/lock/$name"; rm -rf "$work"; mkdir -p "$work"
  cp -r "$(dirname "$proj")"/. "$work/"
  local copy="$work/$(basename "$proj")"
  python3 -c "import sys; p=sys.argv[1]; s=open(p).read(); t=$expr; assert t != s, 'no change'; open(p,'w').write(t)" "$copy/$file" || { bad "lock: $name: the edit did not apply"; return; }
  if ! (cd "$copy" && "$weft" check) > "$tmp/log" 2>&1; then
    bad "lock: $name (check failed)" "$tmp/log"
    return
  fi
  local got; got=$(diff "$proj/weft.lock" "$copy/weft.lock" | grep '^[<>]' | tr '\n' ';')
  if [ "$got" = "$want" ]; then ok "lock: $name"; else echo "got:  $got" >> "$tmp/log"; echo "want: $want" >> "$tmp/log"; bad "lock: $name" "$tmp/log"; fi
}
lock_case reorder_modules "$usb" usb_c.weft \
  's.replace("  AcCouple(mux.tx1, j.tx1);\n  AcCouple(mux.tx2, j.tx2);", "  AcCouple(mux.tx2, j.tx2);\n  AcCouple(mux.tx1, j.tx1);")' ''
lock_case reorder_parts "$usb" usb_c.weft \
  's.replace("  v3v3 -- R(200k) -- u.DIR;\n  v3v3 -- R(200k) -- u[\"INT_N/OUT3\"];", "  v3v3 -- R(200k) -- u[\"INT_N/OUT3\"];\n  v3v3 -- R(200k) -- u.DIR;")' ''
lock_case new_value "$usb" usb_c.weft 's.replace("R(910k)", "R(1M)")' ''
lock_case removed "$usb" usb_c.weft 's.replace("  u.ADDR -- R(0R) -- gnd;", "  u.ADDR ~ gnd;")' \
  '< R1 Hd3ss3220Config/R(gnd,u.ADDR);'
lock_case insert_first "$dcdc" dcdc.weft \
  's.replace("  vout -- R(33k)", "  net sense;\n  vout -- R(0R) -- sense -- C(1nF) -- gnd;\n  vout -- R(33k)")' \
  '> R204 Feedback/R(sense,vout);> C207 Feedback/C(gnd,sense);'

# ---- 3b. [sheets]: weft inside a KiCad project ----
ex="$root/examples/kicad_project_integration"
rm -rf "$tmp/sheets"; cp -r "$ex" "$tmp/sheets"
sheet="$tmp/sheets/board/dcdc.kicad_sch"
if (cd "$tmp/sheets/dcdc" && "$weft" build) > "$tmp/log" 2>&1 && cmp -s "$ex/board/dcdc.kicad_sch" "$sheet"; then
  ok "sheets: the example's generated sheet is up to date"
else
  bad "sheets: the example's generated sheet is stale (run weft build in examples/kicad_project_integration/dcdc)" "$tmp/log"
fi
# unannotated (KiCad numbers it), ports as hierarchical labels, no lock, no top
if ! grep -q '(instances' "$sheet" && ! grep -q '(property "Reference" "[A-Z]*[0-9]' "$sheet" &&
   grep -q '(hierarchical_label "VIN"' "$sheet" && [ ! -f "$tmp/sheets/dcdc/weft.lock" ]; then
  ok "sheets: written unannotated, ports as hierarchical labels"
else
  bad "sheets: written unannotated, ports as hierarchical labels"
fi
# symbol UUIDs follow identity: reordering the source changes nothing
python3 -c "import sys; p=sys.argv[1]; s=open(p).read(); a='  VOUT -- [C0805(22uF) -- GND] -- C0805(22uF) -- GND;\n'; b='  u.VBST -- C(100nF) -- u.SW;\n'; assert a in s and b in s; open(p,'w').write(s.replace(b, '').replace(a, a + b))" "$tmp/sheets/dcdc/dcdc.weft"
if (cd "$tmp/sheets/dcdc" && "$weft" build) > "$tmp/log" 2>&1 &&
   diff <(grep -A12 '(symbol$' "$ex/board/dcdc.kicad_sch" | grep -o 'uuid "[^"]*"' | sort) \
        <(grep -A12 '(symbol$' "$sheet" | grep -o 'uuid "[^"]*"' | sort) >> "$tmp/log"; then
  ok "sheets: symbol UUIDs survive reordering"
else
  bad "sheets: symbol UUIDs survive reordering" "$tmp/log"
fi
# a hand-drawn schematic where the sheet goes is not overwritten
cp "$ex/board/board.kicad_sch" "$sheet"
if ! (cd "$tmp/sheets/dcdc" && "$weft" build) > "$tmp/log" 2>&1 && grep -q 'was not generated by weft: not overwritten' "$tmp/log" &&
   cmp -s "$ex/board/board.kicad_sch" "$sheet"; then
  ok "sheets: a hand-drawn file is not overwritten"
else
  bad "sheets: a hand-drawn file is not overwritten" "$tmp/log"
fi
# `weft check` checks every sheet module, also one no top reaches
w="$tmp/sheets2"; rm -rf "$w"; mkdir -p "$w"
printf 'use kicad::Device::R;\nmodule A(x, y) { x -- R(1k) -- y; }\nmodule B(x, y) { x -- R(2k) -- y; }\n' > "$w/main.weft"
printf '[package]\nname = "s"\n[bom]\nrequired = ["LCSC"]\n[sheets]\nA = "a.kicad_sch"\nB = "b.kicad_sch"\n' > "$w/Weft.toml"
printf 'use kicad::Device::R;\nbom {\n  R(1k) { LCSC = "C1"; }\n}\n' > "$w/bom.weft"
if (cd "$w" && "$weft" check) > "$tmp/log" 2>&1 && grep -q '`R(2k)` (R1): no `LCSC`' "$tmp/log" && ! grep -q 'R(1k)' "$tmp/log"; then
  ok "sheets: weft check checks every sheet module"
else
  bad "sheets: weft check checks every sheet module" "$tmp/log"
fi

# ---- 3c. `~` and `--` ----
f="$root/tests/chain_ops.weft"
want=$(grep -n '// error$' "$f" | cut -d: -f1 | tr '\n' ' ')
got=$("$weft" check "$f" 2>&1 | sed -n 's/^[^:]*:\([0-9]*\):[0-9]*: error.*/\1/p' | sort -nu | tr '\n' ' ')
grep -v '// error$' "$f" > "$tmp/chain_ok.weft"
if [ "$got" = "$want" ] && "$weft" check "$tmp/chain_ok.weft" > "$tmp/log" 2>&1; then
  ok "chains: \`~\` only between nets, \`--\` only next to a part"
else
  echo "want: $want"; echo "got:  $got"; bad "chains: ~ and --" "$tmp/log"
fi

# The ends of a two-terminal: `[A, K]` says which pin is on the left. The pin
# numbering of Device:LED is K = 1, A = 2, so the two orders must disagree.
ends="$tmp/ends"; rm -rf "$ends"; mkdir -p "$ends"
printf '[package]\nname = "ends"\nsource = "main.weft"\n' > "$ends/Weft.toml"
ends_case() {
  printf 'use kicad::Device::LED;\nmodule Root() {\n  net L, R;\n  L -- LED("X")%s -- R;\n}\n' "$2" > "$ends/main.weft"
  rm -f "$ends/weft.lock"
  got=$( (cd "$ends" && "$weft" ir) 2> "$tmp/log" | python3 -c '
import json, sys
for c in json.load(sys.stdin)["components"]:
    if c["part"].startswith("LED"):
        print(c["pins"]["1"], c["pins"]["2"])' )
  if [ "$got" = "$3" ]; then ok "ends: $1"; else echo "want: $3, got: $got" >> "$tmp/log"; bad "ends: $1" "$tmp/log"; fi
}
ends_case "\`[A, K]\` puts the anode left" "[A, K]" "R L"
ends_case "\`[K, A]\` puts the cathode left" "[K, A]" "L R"

# ---- 3c2. a polarised part names its ends ----
# checkfail NAME SOURCE WANT...: `weft check` must fail, and say every WANT.
checkfail() {
  local name=$1 src=$2
  shift 2
  local work="$tmp/ends/$name"
  rm -rf "$work"; mkdir -p "$work"
  printf '[package]\nname = "e"\nsource = "t.weft"\n' > "$work/Weft.toml"
  printf '%s\n' "$src" > "$work/t.weft"
  if (cd "$work" && "$weft" check) > "$tmp/log" 2>&1; then
    bad "ends: $name (it compiles)" "$tmp/log"; return
  fi
  local w
  for w in "$@"; do
    if ! grep -qF -- "$w" "$tmp/log"; then
      echo "want: $w" >> "$tmp/log"; bad "ends: $name" "$tmp/log"; return
    fi
  done
  ok "ends: $name"
}
checkfail naked 'use kicad::Device::LED;
module Root() { net a, b; a -- LED("Y") -- b; }' \
  '`LED` is polarised: name its ends, `LED[A, K]`'
checkfail one_pin_twice 'use kicad::Device::LED;
module Root() { net a, b; a -- LED("Y")[A, A] -- b; }' \
  'both ends of `LED` are pin `A`'
checkfail no_such_pin 'use kicad::Device::LED;
module Root() { net a, b; a -- LED("Y")[X, K] -- b; }' \
  '`LED` has no pin `X`; pins: K, A'
checkfail alone 'use kicad::Device::LED;
module Root() { LED("Y")[A, K]; }' \
  '`[p, q]` names the two ends of a part in a chain'
checkfail polarized_without_ends 'part X = kicad "Device:LED" { pin K = 1 : Passive; pin A = 2 : Passive; polarized = true; }
module Root() { net a, b; a -- X() -- b; }' \
  '`X` is polarized but declares no `ends`'
checkfail ends_unknown_pin 'part X = kicad "Device:LED" { pin K = 1 : Passive; pin A = 2 : Passive; ends = (A, Q); }
module Root() { net a, b; a -- X() -- b; }' \
  '`X` has no pin `Q`; pins: K, A'

# ---- 3c-bis. arrays, nested interfaces, const params, multipliers, and vectorial combinators ----
if "$weft" build "$root/tests/arrays_vectorial.weft" -o "$tmp/alc.kicad_sch" > "$tmp/log" 2>&1 \
   && [ -f "$tmp/alc.kicad_dru" ] \
   && grep -q '(rule "diff_skew_' "$tmp/alc.kicad_dru" \
   && "$weft" layout --format krt -o "$tmp/alc_krt" "$root/tests/arrays_vectorial.weft" >> "$tmp/log" 2>&1 \
   && [ -f "$tmp/alc_krt/floorplan.json" ] && [ -f "$tmp/alc_krt/routing.krt.json" ] \
   && kicad-cli sch export netlist --format kicadsexpr -o "$tmp/alc.net" "$tmp/alc.kicad_sch" >> "$tmp/log" 2>&1 \
   && "$root/tools/rustlex.sh" "$root/tests/arrays_vectorial.weft" >> "$tmp/log" 2>&1; then
  ok "arrays/const/vectorial/layout: builds schematic, .kicad_dru, KRT bundle, and passes rustlex"
else
  bad "arrays/const/vectorial/layout: build, layout export, or rustlex failed" "$tmp/log"
fi
checkfail layout_swappable_domain_mismatch 'part Chip = kicad "L:C" {
  prefix = "U"; pin V18 = 1 : PowerIn; pin V33 = 2 : PowerIn; pin A = 3 : Io; pin B = 4 : Io;
  domain V18 : A; domain V33 : B;
}
module Root(X, Y) { net v18 @ 1.8V, v33 @ 3.3V; u = Chip(); u.V18 ~ v18; u.V33 ~ v33; u.A ~ X; u.B ~ Y; swappable(u.A, u.B); }' \
  'mixes incompatible voltage domains'
checkfail layout_keep_away_shorted 'use kicad::Device::R;
module Root(A, B) { A ~ B; A -- R(1k) -- B; keep_away(A, B, 2mm); }' \
  '`keep_away`: aggressor and victim share the same net'
checkfail layout_conflicting_impedance 'use kicad::Device::R;
module Root() { net a @ 50ohm, b @ 75ohm, g; a ~ b; a -- R(50R) -- g; }' \
  'conflicting impedances: `50ohm` and `75ohm`'
checkfail layout_near_no_adjacent_pin 'use kicad::Device::C;
module Root() { net v, g; v -- C(100nF, near = 2.0mm) -- g; }' \
  'has no adjacent component pin in its chain'
checkfail circular_iface 'interface A { b: B; } interface B { a: A; } module Root() {}' \
  'circular interface definition involving `A`'
checkfail slice_oob 'use kicad::Device::R; module Root(A[4], B[4]) { A[1..5] -- R(1k) -- B; }' \
  'slice end 5 out of bounds for length 4'
checkfail missing_const 'use kicad::Device::R; module M(a, b, const r) { a -- R(r) -- b; } module Root(A, B) { M(A, B); }' \
  'unconnected ports: r'
checkfail chunks_indivisible 'use kicad::Device::R; module Root(A[6]) { A.chunks(4)[.., 0] -- R(1k) -- A[0..1]; }' \
  'cannot split length 6 into chunks of 4'
checkfail vec_len_mismatch 'use kicad::Device::R; module M(a, b) { a -- R(1k) -- b; } module Root(A[2], B[3]) { M(A, B); }' \
  'vectorized arguments to `M` have different lengths: 2 (`a`) and 3 (`b`)'
checkfail series_zero_repeat 'use kicad::Device::R; module Root(A, B) { A -- 0 * R(1k) -- B; }' \
  'repeat count must be at least 1, got 0'
checkfail dup_export_net 'module Root() { net a "+3.3V", b "+3.3V"; }' \
  'net export name `"+3.3V"` declared twice in this module'
checkfail bad_dir_override 'use kicad::Device::R; part R2 = R { dir 1 : Bogus; } module Root() {}' \
  'unknown direction `Bogus`'
checkfail chain_mod_no_ends 'use kicad::Device::R; module M(a, b) { a -- R(1k) -- b; } module Root(A, B) { A -- M() -- B; }' \
  'module `M` has no `ends(...)`'
checkfail dup_iface_export 'interface P { a "+3V3"; b "+3V3"; } module Root() {}' \
  'signal export name `"+3V3"` declared twice in interface `P`'
checkfail erc_short_rails 'module Root() { net v3 @ 3.3V, v1 @ 1.8V; v3 ~ v1; }' \
  'shorts conflicting voltages: `3.3V` (v3) and `1.8V` (v1)'
checkfail erc_pin_overvolt 'use kicad::Regulator_Switching::TLV62568DBV;
part Buck = TLV62568DBV { dir VIN @ 2.5V..5.5V : PowerIn; }
module Root() { net vsys @ 5V..9V, gnd @ 0V; u = Buck(); u.VIN ~ vsys; u.GND ~ gnd; nc u.EN, u.SW, u.FB; }' \
  'U1.VIN allows `2.5V..5.5V`, but net vsys is `5V..9V`'
checkfail erc_domain_mismatch 'part A = kicad "L:A" { prefix = "U"; pin VDD = 1 : PowerIn; pin TX = 2 : Out; domain VDD : TX; }
part B = kicad "L:B" { prefix = "U"; pin VDD = 1 : PowerIn; pin RX = 2 : In; domain VDD : RX; }
module Root() { net v3 @ 3.3V, v1 @ 1.8V; a = A(); b = B(); a.VDD ~ v3; b.VDD ~ v1; a.TX ~ b.RX; }' \
  'connects incompatible voltage domains'
checkfail erc_cap_overvolt 'use kicad::Device::C;
module Root() { net vsys @ 5V..20V, gnd @ 0V; vsys -- C(100nF) -- gnd; }
bom { C(100nF) { footprint = "C_0402"; voltage = 16V; } }' \
  'up to `20V` across pins (vsys `5V..20V` and gnd `0V`), exceeds rated `voltage = 16V`'

# ---- 3d. every pin is used ----
f="$root/tests/unconnected.weft"
want=$(grep -n '// error$' "$f" | cut -d: -f1 | tr '\n' ' ')
"$weft" check "$f" > "$tmp/log" 2>&1
got=$(sed -n 's/^[^:]*:\([0-9]*\):[0-9]*: error.*/\1/p' "$tmp/log" | sort -n | tr '\n' ' ')
grep -v '// error$' "$f" > "$tmp/unconnected_ok.weft"
if [ "$got" = "$want" ] && grep -qF '`u3` (U): unconnected pins B, D+; connect them or mark them `nc u3.B, u3["D+"];`' "$tmp/log" \
   && "$weft" check "$tmp/unconnected_ok.weft" >> "$tmp/log" 2>&1; then
  ok "pins: an unconnected pin is an error unless marked nc"
else
  echo "want: $want"; echo "got:  $got"; bad "pins: unconnected" "$tmp/log"
fi

# ---- 3e. automatic net names ----
# usb_c: nets without a declared name are named after the outermost pin
# reference (`j.tx1` -> j.tx1_p, j.tx1_n), also through a component port
# (`u` in Hd3ss3220Config is `mux`); never after a submodule's port.
if (cd "$root/examples/usb_c" && "$weft" build -o "$tmp/names.kicad_sch") > "$tmp/log" 2>&1 &&
   grep -o '(label "[^"]*"' "$tmp/names.kicad_sch" | sort -u > "$tmp/names" &&
   grep -q '"j.tx1_p"' "$tmp/names" && grep -q '"j.CC1"' "$tmp/names" && grep -q '"mux.DIR"' "$tmp/names" \
   && ! grep -q '#\|"_N' "$tmp/names"; then
  ok "net names: from the outermost pin reference"
else
  cat "$tmp/names" >> "$tmp/log"; bad "net names: from the outermost pin reference" "$tmp/log"
fi

# Multi-unit symbols: pins with the same name on distinct units must stay
# distinct (never merged onto one pin name that would short the units).
if python3 "$root/weft/py/kicad2weft.py" 4xxx:4013 Amplifier_Operational:LM358 > "$tmp/multi.weft" 2> "$tmp/log" \
   && grep -q 'pin Q_1 *= *1 : Out;' "$tmp/multi.weft" \
   && grep -q 'pin Q_2 *= *13 : Out;' "$tmp/multi.weft" \
   && grep -q 'pin "-_1" *= *2 : In;' "$tmp/multi.weft" \
   && grep -q 'pin "-_2" *= *6 : In;' "$tmp/multi.weft" \
   && printf '\nmodule Root() {}\n' >> "$tmp/multi.weft" \
   && "$weft" check "$tmp/multi.weft" > "$tmp/log" 2>&1; then
  ok "kicad2weft: multi-unit pins stay distinct per unit"
else
  bad "kicad2weft: multi-unit pins stay distinct per unit" "$tmp/log"
fi

# Stacked pins in KiCad symbols (Crystal_GND24 pins 2 and 4 share (0, -5.08)):
# same net succeeds, conflicting nets or net/nc fails loudly instead of shorting.
cat > "$tmp/stacked_ok.weft" <<'EOF'
use kicad::Device::Crystal_GND24;
module Root() {
  net X1, X2, GND;
  y = Crystal_GND24();
  y.1 ~ X1; y.3 ~ X2; y.G ~ GND;
}
EOF
cat > "$tmp/stacked_bad.weft" <<'EOF'
use kicad::Device::Crystal_GND24;
module Root() {
  net X1, X2, A, B;
  y = Crystal_GND24();
  y.1 ~ X1; y.3 ~ X2; y.2 ~ A; y.4 ~ B;
}
EOF
if "$weft" build "$tmp/stacked_ok.weft" -o "$tmp/stacked_ok.kicad_sch" > "$tmp/log" 2>&1 \
   && ! "$weft" build "$tmp/stacked_bad.weft" -o "$tmp/stacked_bad.kicad_sch" > "$tmp/log" 2>&1 \
   && grep -q 'stacked' "$tmp/log"; then
  ok "ir2sch: stacked pins reject conflicting nets and allow shared net"
else
  bad "ir2sch: stacked pins reject conflicting nets and allow shared net" "$tmp/log"
fi

# --top on a project submodule must never overwrite weft.lock, and --locked enforces an up-to-date lock.
rm -rf "$tmp/top-lock" && cp -r "$root/examples/usb_c" "$tmp/top-lock"
if (cd "$tmp/top-lock" && "$weft" check --top AcCouple && "$weft" build --top AcCouple -o "$tmp/sub.kicad_sch") > "$tmp/log" 2>&1 \
   && cmp -s "$root/examples/usb_c/weft.lock" "$tmp/top-lock/weft.lock" \
   && (cd "$tmp/top-lock" && "$weft" check --locked) >> "$tmp/log" 2>&1 \
   && rm -f "$tmp/top-lock/weft.lock" \
   && ! (cd "$tmp/top-lock" && "$weft" check --locked) >> "$tmp/log" 2>&1 \
   && [ ! -f "$tmp/top-lock/weft.lock" ]; then
  ok "lock: --top does not overwrite weft.lock and --locked checks read-only"
else
  bad "lock: --top does not overwrite weft.lock and --locked checks read-only" "$tmp/log"
fi

# Python unit tests covering all 6 modules in weft/py/.
if python3 -m unittest "$root/tests/test_py.py" > "$tmp/log" 2>&1; then
  ok "python unit tests (weft/py)"
else
  bad "python unit tests (weft/py)" "$tmp/log"
fi

# sexpr/symlib: stray ')', KiCad 10 version sort, cyclic extends, inherited overrides.
if python3 - "$root/weft/py" > "$tmp/log" 2>&1 <<'PY'
import sys
sys.path.insert(0, sys.argv[1])
import sexpr as sx, symlib
try:
    sx.loads(')')
    raise AssertionError('expected ValueError')
except ValueError:
    pass
for s in ['a\tb', 'a\rb', 'a\nb', 'a"b\\c']:
    assert sx.loads(sx.dumps(s)) == s
paths = ['/x/10.0/sym-lib-table', '/x/9.0/sym-lib-table', '/x/8.0/sym-lib-table']
assert [p.split('/')[-2] for p in sorted(paths, key=symlib._kicad_ver_key)] == ['8.0', '9.0', '10.0']
cyc = {'A': sx.loads('(symbol "A" (extends "B"))'), 'B': sx.loads('(symbol "B" (extends "A"))')}
try:
    symlib._flatten(cyc, 'A', 'L:A')
    raise AssertionError('expected KeyError')
except KeyError:
    pass
syms = {
    'Base': sx.loads('(symbol "Base" (in_bom yes) (power) (property "Value" "Base") (symbol "Base_1_1"))'),
    'Child': sx.loads('(symbol "Child" (extends "Base") (in_bom no) (property "Value" "Child"))'),
}
assert symlib._is_power(syms, 'Child')
assert sx.value(symlib._flatten(syms, 'Child', 'L:Child'), 'in_bom') == 'no'
PY
then
  ok "symlib/sexpr: version sort, extends overrides/cycles, stray ')'"
else
  bad "symlib/sexpr: version sort, extends overrides/cycles, stray ')'" "$tmp/log"
fi

# ---- 4. lexer: weft and rustc agree ----
# Every value in tests/lex/cases.txt is accepted or rejected by both (rustc
# sees the file as the input of a macro, like a future `weft!`).
if command -v rustc > /dev/null; then
  mkdir -p "$tmp/lex"; nlex=0; badlex=""
  while IFS= read -r v; do
    case "$v" in ''|'#'*) continue ;; esac
    nlex=$((nlex + 1))
    printf 'part X = kicad "Device:R" {\n  f = %s;\n  pins 1, 2 : Passive;\n}\nmodule Root() {}\n' "$v" > "$tmp/lex/c.weft"
    if "$root/tools/rustlex.sh" "$tmp/lex/c.weft" > /dev/null 2>&1; then r=ok; else r=error; fi
    if "$weft" check "$tmp/lex/c.weft" > /dev/null 2>&1; then w=ok; else w=error; fi
    [ "$r" = "$w" ] || badlex="$badlex $v(rustc:$r,weft:$w)"
  done < "$root/tests/lex/cases.txt"
  if [ -z "$badlex" ]; then ok "lexer agrees with rustc on $nlex values"; else bad "lexer disagrees with rustc:$badlex"; fi
fi

# Error recovery: every line of tests/lex/broken.weft that ends with
# `// error` is reported, and no other line.
want=$(grep -n '// error$' "$root/tests/lex/broken.weft" | cut -d: -f1 | tr '\n' ' ')
got=$("$weft" check "$root/tests/lex/broken.weft" 2>&1 | sed -n 's/^[^:]*:\([0-9]*\):[0-9]*: error.*/\1/p' | sort -nu | tr '\n' ' ')
if [ "$got" = "$want" ]; then ok "error recovery: all errors reported"; else echo "want: $want"; echo "got:  $got"; bad "error recovery"; fi

# ---- 5. editors ----
# The language server reports errors like an editor needs them.
if python3 "$root/tests/lsp.py" "$weft" "$root" > "$tmp/log" 2>&1; then
  ok "language server ($(grep -c '^ok' "$tmp/log") checks)"
else
  bad "language server" "$tmp/log"
fi
# The tree-sitter grammar (editors/tree-sitter-weft) is a second description
# of the syntax: it must stay in step with the compiler. tools/tree-sitter.sh
# installs the CLI on first use.
ts="$root/tools/tree-sitter.sh"
gram="$root/editors/tree-sitter-weft"
rm -rf "$tmp/gram"; mkdir -p "$tmp/gram"; cp -r "$gram/grammar.js" "$tmp/gram/"
if (cd "$tmp/gram" && "$ts" generate) > "$tmp/log" 2>&1 && cmp -s "$tmp/gram/src/parser.c" "$gram/src/parser.c"; then
  ok "tree-sitter: generated parser matches grammar.js"
else
  echo "run: cd editors/tree-sitter-weft && ../../tools/tree-sitter.sh generate" >> "$tmp/log"
  bad "tree-sitter: src/ is stale" "$tmp/log"
fi
ls "$root"/examples/*/*.weft "$root"/examples/*/*/*.weft "$root"/weft/std/*.weft "$root"/tests/lex/*.weft > "$tmp/ts-files"
echo "$root/tests/chain_ops.weft" >> "$tmp/ts-files"   # `[p, q]`, and the `~`/`--` forms
echo "$root/tests/arrays_vectorial.weft" >> "$tmp/ts-files"
grep -v broken.weft "$tmp/ts-files" > "$tmp/ts-good"
if (cd "$gram" && "$ts" parse --quiet --paths "$tmp/ts-good") > "$tmp/log" 2>&1; then
  ok "tree-sitter: grammar parses every source"
else
  bad "tree-sitter: grammar fails on a source the compiler accepts" "$tmp/log"
fi
# Zed fetches the grammar from git at the commit named in extension.toml.
if git -C "$root" diff --quiet HEAD -- editors/tree-sitter-weft 2>/dev/null; then
  last=$(git -C "$root" log -1 --format=%H -- editors/tree-sitter-weft)
  if grep -q "^rev = \"$last\"" "$root/editors/zed/extension.toml"; then
    ok "zed: extension points at the latest grammar"
  else
    bad "zed: extension.toml names an old grammar commit (run editors/zed/update-grammar.sh, commit)"
  fi
fi

# ---- 6. stock libraries ----
if [ "$1" = "--libs" ]; then
  libs=$("$weft" lib path)/kicad
  n=0; nfail=0
  for f in "$libs"/*.weft; do
    n=$((n + 1))
    mkdir -p "$tmp/lib"
    cp "$f" "$tmp/lib/lib.weft"
    printf 'use lib;\nmodule Root() {}\n' > "$tmp/lib/main.weft"
    if ! "$weft" check "$tmp/lib/main.weft" > "$tmp/log" 2>&1; then
      nfail=$((nfail + 1)); echo "      $(basename "$f"): $(head -1 "$tmp/log")"
    fi
  done
  if [ "$n" -gt 0 ] && [ "$nfail" -eq 0 ]; then ok "all $n converted libraries load"; else bad "$nfail of $n libraries do not load (run weft lib sync first)"; fi
fi

echo "$pass passed, $fail failed"
[ "$fail" -eq 0 ]
