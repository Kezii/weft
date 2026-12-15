---
name: weft
description: Write, edit, check and build weft (.weft) electrical schematics as code that compile to KiCad. Use when the task involves .weft files, a Weft.toml or bom.weft, the `weft` CLI (new/check/build/bom/test/import/lib), designing a circuit as code with KiCad symbols, or debugging weft compiler errors such as "unconnected pin", "single connection" or "no field".
---

# weft

weft is a language for electrical schematics. A `.weft` file is the schematic;
the `weft` binary compiles it to a KiCad `.kicad_sch` (+ netlist, BOM). It
describes **connectivity**, not layout: parts, values, nets, and the checks that
catch wiring mistakes.

Only what the compiler (v0) accepts is documented here. `design/spec.md` and
`design/examples/` describe a larger *draft* language (`+` composition, `||`,
`net X "name" : power(..)`, `periph`, `package`, ...): **do not copy syntax from
them**. For anything not covered below see `references/language.md`.

Changing the compiler, the Python scripts, the tests or the repository layout
is a different job: the `weft-dev` skill.

## Workflow

1. `weft new NAME` creates `NAME/Weft.toml` + `NAME/main.weft` (or write them by hand).
2. Find the parts (see "Finding parts"), write modules, run `weft check`.
3. Footprints and part numbers go in `bom.weft`, never in the circuit.
4. `weft build` writes `.kicad_sch` + `.net`; `weft bom [--format jlcpcb]` the BOM table.
5. Iterate on `weft check` output: errors are precise (file:line:col) and
   usually say the fix. Fix all errors, then read the warnings.

`weft check` and `weft build` also rewrite `weft.lock` (designators) and warn on
every added/removed component: expected, commit the file.
Requires `python3` and `kicad-cli`. Run `weft` from the project directory.

## The language in one screen

```weft
use kicad::Device::{R, C, LED};          // KiCad library, converted on first use
use std::iface::{DiffPair, I2c};         // embedded standard interfaces
use mcu::Ch32h417;                       // another file: mcu.weft next to the main one

part Led = LED { value = "GREEN"; }      // refine a part: set fields (one base only)
part UsbC = USB_C_Receptacle {
  iface tx1 : DiffPair = ("TX1+", "TX1-");                 // group pins, by order
  iface i2c : I2c = (scl = "SCL/OUT2", sda = "SDA/OUT1");  // or by signal name
}

module Divider(top, mid, gnd) {          // ports: nets
  top -- R(33k) -- mid -- R(10k) -- gnd; // chain: `--` puts a part in series
}

module Root(VBUS, GND, bus: I2c) {       // top module: ports become sheet pins
  net V3V3;                              // declare a net (also OK with one connection)
  u = Ch32h417();                        // named instance: u.PIN, u.3, u["D+"]
  u.VDD33 ~ V3V3;                        // `~` joins nodes on one net
  V3V3 -- [C(100nF) -- GND] -- [C(10uF) -- GND] -- u.VDDK;   // [..] = branch
  V3V3 -- R(4.7k) -- bus;                // chain with a bundle: one R per signal
  Divider(VBUS, u.ADC0, GND);            // module call; ports by position or `port = x`
  d = LED("GREEN");  VBUS -- R(1k) -- d.A;  d.K ~ GND;
  nc u.PA1, u["PA2/ADC"];                // explicitly unconnected pins
}
```

Rules that matter (each is enforced by the compiler):

- Statements end with `;`; definitions ending in `}` take none. Comments `//`, `/* */`
  (never `///` or `//!`).
- **Every pin of every part must be connected or listed in `nc`.** This is the most
  common error when instantiating a chip: one `nc` list per module, or wire it.
  Pins marked `Nc`/`Free` in the symbol are exempt; pins sharing a name (e.g. several
  `VBUS`, `GND`) count once and are joined together.
- `--` needs a part on at least one side; `~` needs nodes on both. `a -- b` and
  `a ~ R(1k)` are errors. A chain may not **end** on a part (floating end).
- A new lowercase name in a chain creates a net; a net with a single connection is an
  error (typo guard) unless declared with `net x;`. Ports and declared nets are exempt.
- Part arguments: **one positional (the value) + fields by name**:
  `R(10k)`, `LED("GREEN")`, `R(1k, ref = "R50")`,
  `R(1k, footprint = "...")`. A named field must exist on the part (or be
  `value`/`footprint`/`datasheet`/`ref`): `C(1uF, voltage = "25V")` is an error on a stock
  KiCad `C` unless a refinement declares `voltage`. Values are text: `4.7k`, `100nF`, `3.3V`,
  `1k5`, `"GREEN"`. There is no `R(10k 1%)`, no unit checking.
- A polarised two-terminal (LED, diode) names its ends in a chain:
  `VCC -- R(1k) -- LED("YELLOW")[A, K] -- GND;` — the pin on the left first. Bare
  `LED(...)` in a chain is an error (*is polarised: name its ends*); without
  `[p, q]` the part's `ends` or its pin order decide (fine for R, C).
- Pins: `u.VCC`, `u.3` (pad number), `u["D+"]` (name not an identifier).
- Name an instance to reach its pins: `u = Part(...);` or inline `x: Part(...)` in a chain.
- The module compiled is `Root`, by name: a file without it does not compile (`weft build
  FILE.weft -o OUT.kicad_sch --top MODULE` builds another one). A module that no entry point
  reaches is dead code: `weft check` and the LSP warn, with its definition line.
- Modules cannot sit in a chain: call them as statements, `Sub(a, b);` or `s = Sub(a, b);`.
  Ports accept a net, a pin (`u.EN`), a tuple, a component (typed `u: Part`) or a bundle.
- Interface bundles: a chain containing a bundle is repeated once per signal; a single net
  joined directly to a bundle is an error; tuples `(a, b)` match any 2-signal bundle.
  Ports of the top module typed with an interface become `<port>_<signal>`.
- Lexer limits (it must stay valid Rust tokens): identifiers cannot start with a digit
  (`V3V3`, not `3V3`); no suffix starting with `o`/`b`/`x`/`e` after a lone `0` (`0R`, `0Ω`);
  a string needs a space before it (`mpn "X"`); strings do not span lines.

## Finding parts and pins

Never guess part or pin names; read them:

- Converted stock libraries: `$(weft lib path)/kicad/<Lib>.weft` (e.g. `Device.weft`):
  `grep -n 'part LED' -A6 "$(weft lib path)/kicad/Device.weft"` shows prefix, default
  value and **pin names/types**. `weft import Device:LED` prints one converted part.
- Symbol names are sanitised into identifiers (digit-leading → leading `_`:
  `kicad::"PCM_JLCPCB-Capacitors"::_0603_3pF`); library names that are not identifiers
  are written as strings: `kicad::"74xx"`.
- Project-local libraries (easyeda2kicad, JLCPCB): `[libs]` in Weft.toml, or the
  project's `sym-lib-table`; then `use kicad::<name>::SYMBOL;`.
- Pin types come from the symbol and drive the checks (see `references/language.md`,
  "Checks"). Pin lists in a part body are generated: do not hand-write them for KiCad parts.
- The language server (`weft lsp`) gives completion and hover for all of this.

## bom.weft (manufacturing data)

```weft
use kicad::Device::{R, C};
bom {
  R         { footprint = "Resistor_SMD:R_0402_1005Metric"; }   // default for every R
  C(100nF)  { LCSC = "C1525"; }                                  // one value
  C0805(10uF) { footprint = "..."; MPN = "..."; LCSC = "C15850"; }
}
```

Hand-written only. An entry applies to a component if its part is in the component's
composition chain, its value matches by magnitude (`4k7` = `4.7k`), and no field
contradicts the source; most specific entry wins, two equally specific = error.
`[bom] required` (default `["footprint"]`) → warning in `check`/`build`, **error** in `weft bom`.
A footprint that is a design decision (0805 for DC bias) stays in the source:
`part C0805 = C { footprint = "..."; }`.
`fitted = false` marks a part **not fitted** (DNP: SMA, Tag-Connect, test points,
solder jumpers): it inherits along the entries like the fields, exempts the
component from `required` except `footprint`, and `weft bom --format jlcpcb`
leaves it out (the plain table marks it in a `fitted` column; `weft build` sets
KiCad's DNP / exclude-from-BOM flags).

## Examples to copy from (they compile and are tested)

- `examples/kicad_project_integration/dcdc/dcdc.weft` — small, idiomatic (+ `bom.weft`).
- `examples/stm32sdr/` — a full board: MCU, RF, USB-C with interfaces, local libraries.
- `examples/usb_c/usb_c.weft` — iface-heavy.
- Repo-root `tests/chain_ops.weft`, `tests/unconnected.weft` — the exact
  accepted/rejected forms of chains and pin coverage.

`design/examples/*` are aspirational and mostly **do not compile**.

## Other commands

`weft test` (netlist must equal a reference schematic; `[[test]]` in Weft.toml),
`weft diff A B`, `weft ir` (JSON), `weft lib sync`, `weft import SCH.kicad_sch`.
Inside a hand-drawn KiCad project use `[sheets] Module = "../board/x.kicad_sch"`: weft writes
unannotated sheets and KiCad owns designators. Don't edit generated `.kicad_sch` sheets or
converted library files; don't edit reference schematics under `examples/*/tests/`.
