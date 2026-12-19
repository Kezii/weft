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
4. `weft build` writes `.kicad_sch` + `.net` (+ `.kicad_dru` when DRC rules exist); `weft bom [--format jlcpcb]` the BOM table; `weft layout [--format dru|krt]` exports `.kicad_dru` or `KiCadRoutingTools` JSON.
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
  alias sbu1 = SBU1 : Io;                                  // alias (+ optional direction)
  dir VBUS, GND : PowerIn;                                 // refine pin direction for ERC
  iface tx1 : DiffPair = (TX1_P, TX1_N);                   // `TX1+`/`TX1-`, `~{CS}`, `RAS#`, `/` unpacked as aliases
  iface i2c : I2c = (scl = SCL, sda = SDA);
}

module AcCouple(a, b, const c = 100nF) ends(a, b) {
  a -- C(c) -- b;                                          // `ends(a, b)`: two-terminal module usable in `--` chains
}

module Root(VBUS, GND, bus: I2c, dq[8]) { // top module: ports become sheet pins
  net v3v3 "+3.3V", mid[8];               // declare nets (optional KiCad export label) and arrays
  u = Ch32h417();                         // named instance: u.PA5, u.3, u["D+"]
  v3v3 ~ u.VDD33 ~ u.VDDIO;
  (u.VDD33.pins, u.VDDIO.pins) -- C(100nF, near = 2.5mm) -- GND; // `.pins` + pad-exact `near`
  v3v3 -- 4 * [C(10uF) -- GND];           // repeat multiplier on a shunt branch
  v3v3 -- R(4.7k) -- bus;                 // chain with a bundle: one R per signal
  dq -- AcCouple() -- mid;                // two-terminal module broadcast across 8-wire array
  d[2] = LED(["GREEN", "YELLOW"]);        // component array + `.join`
  [VBUS, v3v3] -- R(1k) -- d.A;  d.K.join ~ GND;
  nc u.tx1, u.PA1;                        // `nc` accepts pins, interfaces, sub-signals, and slices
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
  `R(10k)`, `LED("GREEN")`, `R(1k, ref = "R50")`, `R(100R, tol = "0.1%")`,
  `R(10k, fitted = false)`. A named field must exist on the part or be one of
  `value`/`footprint`/`datasheet`/`ref`/`fitted`/`bom`/`tol`/`voltage`/`current`/`power`/`near`.
  Values are text: `4.7k`, `100nF`, `3.3V`, `1k5`, `"GREEN"`. (`near` takes a distance like `2.5mm`, a component/pin target like `u` / `u.VIN`, or `false`.)
- A polarised two-terminal (LED, diode) names its ends in a chain:
  `VCC -- R(1k) -- LED("YELLOW")[A, K] -- GND;` — the pin on the left first. Bare
  `LED(...)` in a chain is an error (*is polarised: name its ends*); without
  `[p, q]` the part's `ends` or its pin order decide (fine for R, C).
- Pins: `u.VCC`, `u.3` (pad number), `u["D+"]` (name not an identifier).
- Name an instance to reach its pins: `u = Part(...);` or inline `x: Part(...)` in a chain.
- The module compiled is `Root`, by name: a file without it does not compile (`weft build
  FILE.weft -o OUT.kicad_sch --top MODULE` builds another one). A module that no entry point
  reaches is dead code: `weft check` and the LSP warn, with its definition line.
- Modules can be called standalone (`Sub(a, b);`, `s = Sub(a, b);`, `N * Sub(a, b);`) or placed
  inline in `--` chains when they declare `module Sub(a, b, gnd) ends(a, b)` (called as
  `x -- Sub(gnd) -- y;`, or `x -- Sub(gnd)[b, a] -- y;`; both scalar and bundle ends work).
  Ports accept a net, a pin (`u.EN`), a tuple, a component (typed `u: Part`), a bundle/array
  (`dq[64]`, `dqs[8]: DiffPair`), or a compile-time value (`const r_top`, `const n = 4`).
  Passing an outer array `T[N]` (or `[v0, v1, ...]`) to a port expecting `T` (or `const`) broadcasts
  the module call across `N` instances.
- Loop-free vectorial primitives (there is no `for` or `if` in `.weft`):
  - `interface` supports `dq[64]: Io;` and `dqs[8]: DiffPair;`; `part` supports `iface a[4] = (2, 1, 4, 3);`
    and nested `((p, n), ...)`.
  - Indexing & combinators: `x[i]`, `x[0..4]`, `x[0..=3]`, gather `x[0, 1, 4, 5]`, field projection on
    interface/component arrays (`u.ck.p -- R(100) -- u.ck.n`), `.chunks(K)` + inner selection
    `dq.chunks(8)[.., 0, 1, 4, 5]`, `.pins` (physical pads of a multi-pad pin), and `.join` (ties all
    wires of a wire array onto one net).
  - Component arrays `led[3] = Ws2816a();` project pins across elements and handle boundary stages via
    slices (`led[0..2].DO ~ d; nc led[2].DO;`).
  - Repeat multipliers `N * [C(100nF) -- gnd]`, `N * L(10nH)`, and `N * Sub(...)`.
  - Top-module interface/array ports become `<port>_<signal>` (`dq_0`, `ck_0_p`).
- Declarative voltage, domain, and passive rating ERC:
  - Tag operating voltages on `net` (`net GND @ 0V, vsys @ 5V..9V;`), `interface` signals
    (`v3v3 "+3.3V" @ 3.3V;`), or top-module ports; shorted conflicting rails fail `weft check`.
  - Tag allowed voltage windows on submodule ports (`vin @ 2.5V..5.5V`) and part pins
    (`dir VIN @ 2.5V..5.5V : PowerIn;`, `dir SCL, SDA @ 0V..5.5V;`).
  - Bind IC pins or part interfaces to a supply pin with `domain VCCIO0 : uhsif;` inside `part`;
    `weft check` rejects direct connections between mismatched domains or strapping above `V_dom`.
  - Two-terminal fitted passives with `voltage` (set in source or `bom.weft`, e.g. `voltage = 16V`)
    across two tagged rails are checked for `|Va - Vb| <= voltage` (plus optional `[erc] voltage_derating`
    warnings in `Weft.toml`).
- First-class layout, EM, timing, placement, and autorouter hints:
  - Top-level `netclass Name { impedance = 50ohm; diff_impedance = 90ohm; skew = 0.15mm; width = ...; clearance = ...; max_vias = 2; route = trace|plane; return_vias = true; layers = "outer"; }`
  - Repeatable `@` on `net`, `interface` signals, `module` ports, and `part` `iface`: `@ 3.3V @ PowerPlane`, `@ 90ohm`, `@ UsbSs`.
  - Proximity: `C(100nF, near = 2.5mm)` (binds pad-to-pad in chains, incl. `.pins`), `near = u`, `near = false` (exempt distributed cap), or `near(subject, target, 2.5mm);`.
  - Module directives: `match(fpga.dq.chunks(8), dqs, tol = 1.2mm);` (broadcasts across 2D `.chunks(K)` and traces XNets across series passives), `keep_away(sw, fb, 2.0mm);`, `flow(j, esd, mux);`, `kelvin(u.VOSNS, vout);`.
  - Swappability: `swappable(a, b);` / `swappable(p1, p2);` in `part`, and `swappable(fpga.dq.chunks(8));` / `swappable(ss_tx);` in `module` (checked against `domain` voltages).
  - `[erc] layout_hints` (`"warn"` default, `"off"`, `"error"`) warns on active `DiffPair`s without impedance and fitted bypass caps, crystals, or controlled-impedance series passives without `near`.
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
  R                       { footprint = "Resistor_SMD:R_0402_1005Metric"; }   // default for every R
  C(100nF)                { LCSC = "C1525"; }                                 // one value
  C(100nF, voltage = 50V) { LCSC = "C307331"; }                               // value + source attribute selector
}
```

Hand-written only. An entry applies to a component if its part is in the component's
composition chain, its value matches by magnitude (`4k7` = `4.7k`), and no field
contradicts the source; most specific entry wins, two equally specific = error.
`[bom] required` (default `["footprint"]`) → warning in `check`/`build`, **error** in `weft bom`.
A footprint that is a design decision (0805 for DC bias) stays in the source:
`part C0805 = C { footprint = "..."; }`.
`fitted = false` marks a part **not fitted** (DNP: Tag-Connect, optional straps):
KiCad sets `dnp yes` + `in_bom no`, `weft bom` marks `fitted = no`, and `--format jlcpcb`
omits it. `bom = false` marks a **non-BOM PCB feature** (mounting holes, bare test points,
solder jumpers): KiCad sets `dnp no` + `in_bom no`, and BOM exports omit it. Both exempt the
component from `[bom] required` except `footprint`, and both can also be set on a `part` or call.
Reusable `.weft` modules may embed a `bom { ... }` block scoped to components instantiated inside
that module; root `bom.weft` overrides or extends inner module `bom` blocks field by field.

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
