# Weft

Weft is a hardware description language that compiles `.weft` schematics to KiCad `.kicad_sch` files.
It is isomorphic to a KiCad schematic (without 2D placement) and adds modules, signal bundles, and compile-time checks.

## Features

- `rustc_lexer` syntax
- Single-binary CLI (`weft`) and built-in LSP server (`weft lsp`)
- Direct KiCad symbol import: stock libraries (`use kicad::Device`), project libraries (`[libs]`, `sym-lib-table`, `easyeda2kicad`)
- Series/shunt chain notation (`~`, `--`, `[...]`), two-terminal modules in chains (`module Filter(...) ends(a, b)`), repeat multipliers (`23 * [...]`, `2 * L(...)`), polarized end checks (`[A, K]`)
- Part composition, pin aliases & direction overrides (`alias`, `dir`, automatic `/`, active-low `~{CS}`/`RAS#`, subscript `IO_{0}`, and diff `TX1+`/`TX1-` alias unpacking), signal arrays & nested interfaces (`interface`, `iface`, `dq[0..8]`), typed component ports
- Loop-free vectorial primitives: parameterized modules (`const`), module-call broadcasting, array field projection (`ck.p`), `.chunks(K)[.., ...]`, component arrays (`led[3] = Part()`), `.pins`, `.join`, and tuple splatting (`(u1.tx, u1.rx) ~ (u2.rx, u2.tx)`)
- Compile-time checks: unconnected pins (`nc` on pins, interfaces, or slices), single-connection typos, fighting outputs, undriven inputs, connected `Nc` pins, rail voltage conflicts (`@ 3.3V`, `@ 5V..9V`), pin/port voltage bounds, IC supply-domain compatibility (`domain VCCIO0 : uhsif;`), post-BOM passive voltage rating / derating (`[erc] voltage_derating`), `swappable` voltage-domain safety, and missing layout-hint warnings (`[erc] layout_hints`)
- First-class layout, EM, timing, placement, and autorouter hints: `netclass`, inline `@ 90ohm` / `@ 50Ω` / `@ <Netclass>`, pad-exact `near`, XNet-aware `match` (with 2D `.chunks(K)` broadcasting), `keep_away`, `flow`, `kelvin`, and `swappable` (pins, resistor-pack channels, `DiffPair` polarity), compiling to KiCad `.kicad_dru` and `KiCadRoutingTools` floorplan/routing JSON (`weft layout`)
- Hierarchical manufacturing data (`bom.weft` and module-scoped `bom` blocks): value + attribute selectors (`C(100nF, voltage = 50V)`), footprints, distributor codes, DNP (`fitted = false`), PCB copper features (`bom = false`), generic and JLCPCB BOM export
- Stable designators across source edits (`weft.lock`) and explicit KiCad export net labels (`net v3v3 "+3.3V";` and `interface Rails { v3v3 "+3.3V"; }`)
- Standalone `.kicad_sch` builds or KiCad project sub-sheets (`[sheets]` in `Weft.toml`)
- Netlist equivalence tests against reference `.kicad_sch` files (`weft test`, `weft diff`)

## Examples

### Hello world

```c
use kicad::Device::{R, C, LED};
use kicad::Regulator_Linear::AMS1117_3_3;

module Led(vcc, gnd) {
  vcc -- R(1k) -- LED("YELLOW")[A, K] -- gnd;
}

module Root() {
  net VCC, V3V3, GND;

  ldo = AMS1117_3_3();
  ldo.VI ~ VCC -- C(1uF) -- GND;
  ldo.VO ~ V3V3 -- C(22uF) -- GND;
  ldo.GND ~ GND;

  Led(V3V3, GND);
}
```

```sh
weft new test1
cd test1
weft check
weft build
weft bom --format jlcpcb
```

### Series / shunt chains and two-terminal modules

```c
use kicad::Device::{C, L};

module PiFilter(in, out, gnd, const l = 1uH, const c = 1uF) ends(in, out) {
  in -- [C(c) -- gnd] -- L(l) -- [C(c) -- gnd] -- out;

  //  in ------- L ------- out
  //        C         C
  //        |         |
  //       gnd       gnd
}

// Use PiFilter inline inside any chain: `vin -- PiFilter(gnd) -- vout;`
```

### Part composition, signal bundles, and component ports

Extend KiCad symbols with typed pin groups (`iface`), run chains across whole bundles, and pass components into helper modules:

```c
use kicad::Device::{R, C};
use kicad::Connector::USB_C_Receptacle;
use std::iface::{DiffPair, I2c};

part UsbC = USB_C_Receptacle {
  iface usb2 : DiffPair = (D_P, D_N);
  iface tx1  : DiffPair = (TX1_P, TX1_N);
  iface rx1  : DiffPair = (RX1_P, RX1_N);
}

// Two-terminal module (`ends(a, b)`): runs once per signal in a bundle chain.
module AcCouple(a, b, const c = 100nF) ends(a, b) {
  a -- C(c) -- b;
}

// One pull-up per signal in the bundle.
module PullUps(i2c: I2c, v1v8) {
  v1v8 -- R(4.7k) -- i2c;
}

// Component port: passes the part instance instead of listing its pins.
module UsbPower(j: UsbC, vbus, gnd) {
  j.VBUS ~ vbus;
  gnd ~ j.GND ~ j.SHIELD;
  nc j.tx1, j.rx1, j.SBU1, j.SBU2;
}
```

### Parameterized modules, arrays, combinators, and broadcasting

```c
use kicad::Device::{R, C, R_Pack04};
use std::iface::DiffPair;

interface LaneGroup {
  dq[16] : Io;
  dqs[2] : DiffPair;
}

part RPack4 = R_Pack04 {
  iface a[4] = (2, 1, 4, 3);
  iface b[4] = (7, 8, 5, 6);
}

// `const` value parameters with optional defaults.
module BuckFb(vout, fb, gnd, const r_top = 100k, const r_bot) {
  vout -- R(r_top) -- fb -- R(r_bot) -- gnd;
}

module DqPack(a[4], b[4]) {
  rn = RPack4(15R);
  rn.a ~ a;
  rn.b ~ b;
}

// Loop-free vectorial wiring: multipliers, `.pins`, field projection, `.chunks`, and broadcast calls.
module MemoryBank(u: Fpga, dimm_dq[16], v1v1, gnd) {
  // Repeat multiplier: 16 parallel decoupling capacitors.
  v1v1 -- 16 * [C(100nF) -- gnd];

  // `.pins` expands multi-pad power pins into one wire per physical ball/pad.
  v1v1 ~ u.VCC ~ u.VCCAUX;
  (u.VCC.pins, u.VCCAUX.pins) -- C(100nF) -- gnd;

  // Field projection across an array of interfaces (`DiffPair[2]` -> `net[2]`).
  u.lane.dqs.p -- R(100) -- u.lane.dqs.n;

  // `.chunks(8)[.., ...]` + module-call broadcasting (2 byte lanes * 2 nibble packs = 4 packs).
  DqPack(u.lane.dq.chunks(8)[.., 0, 1, 4, 5], dimm_dq.chunks(8)[.., 0, 1, 4, 5]);
  DqPack(u.lane.dq.chunks(8)[.., 2, 3, 6, 7], dimm_dq.chunks(8)[.., 2, 3, 6, 7]);
}
```

Full projects are in [examples/](examples/) (`usb_c`, `stm32sdr`, `kicad_project_integration`).

### Manufacturing data (`bom.weft` and module `bom` blocks)

Keep footprints, part numbers, DNP flags (`fitted = false`), and non-BOM copper flags (`bom = false`) in `bom` blocks. Reusable `.weft` modules can embed a module-scoped `bom` block with default footprints and part numbers; root `bom.weft` overrides or extends them per field:

```c
use kicad::Device::{R, C};
use kicad::Mechanical::MountingHole_Pad;

bom {
  R                         { footprint = "Resistor_SMD:R_0402_1005Metric"; }
  R(10k)                    { LCSC = "C25744"; }
  R(100R, tol = "0.1%")     { LCSC = "C705627"; }
  C                         { footprint = "Capacitor_SMD:C_0402_1005Metric"; }
  C(100nF)                  { voltage = 16V; LCSC = "C1525"; }
  C(100nF, voltage = 50V)   { LCSC = "C307331"; }
  R(0R)                     { fitted = false; }  // DNP in KiCad and omitted from JLCPCB BOM
  MountingHole_Pad          { footprint = "MountingHole:MountingHole_2.2mm_M2_Pad"; bom = false; }
}
```

### KiCad project integration (`Weft.toml`)

Compile modules as unannotated KiCad sheets (`R?`) with hierarchical labels as sheet pins. Component UUIDs follow circuit identity, so PCB links stay intact when you rebuild and re-annotate in KiCad:

```toml
[package]
name   = "dcdc"
source = "dcdc.weft"

[sheets]
Buck = "../board/dcdc.kicad_sch"

[libs]
easyeda2kicad = "lib/easyeda2kicad.kicad_sym"

[bom]
required = ["footprint", "LCSC"]

[erc]
voltage_derating = 0.8
layout_hints     = "warn"
```

### Voltage and supply-domain ERC

Declare rail voltages (`@ 3.3V`, `@ 5V..9V`), allowed pin/port windows, and IC supply domains (`domain <supply> : <pins/ifaces>;`). `weft check` rejects shorted rails, out-of-range inputs, cross-domain I/O mismatches, and two-terminal passives whose `voltage` rating (from source or `bom`) is exceeded:

```c
interface PowerRails {
  v3v3 "+3.3V" @ 3.3V;
  v1v8 "1V8"   @ 1.8V;
}

part Buck1A = TLV62568DBV {
  dir VIN @ 2.5V..5.5V : PowerIn;
  dir GND @ 0V         : PowerIn;
}

part Fpga = LFE5U_25F_7BG256I {
  domain VCCIO0 : uhsif;
  domain VCCIO8 : jtag, uart, flash_qspi;
}

module Root() {
  net GND @ 0V, VSYS @ 5V..9V;
  net rails : PowerRails;
  VSYS -- C(100nF, voltage = 50V, near = false) -- GND;   // 16 V default 0402 cap here would fail ERC
}
```

### Layout, EM, timing, and autorouter hints

Physical intent lives alongside connectivity with no wrapper block. `weft build` emits `<name>.kicad_dru` when DRC rules exist; `weft layout --format dru|krt` exports `.kicad_dru` or `KiCadRoutingTools` JSON (`floorplan.json`, `groups.json`, `routing.krt.json`). `weft check` and `weft lsp` warn when an active `DiffPair` lacks impedance or a bypass capacitor, crystal, or controlled-impedance series passive lacks `near`:

```c
netclass UsbSs {
  diff_impedance = 90ohm;
  skew           = 0.15mm;
  max_vias       = 2;
  return_vias    = true;
}

netclass PowerPlane {
  route     = plane;
  clearance = 0.2mm;
}

part RPack4 = R_Pack04 {
  iface a[4] = (1, 2, 3, 4);
  iface b[4] = (8, 7, 6, 5);
  swappable(a, b);                                         // coupled 2-pin pack channels + XNet link
}

module HighSpeed(fpga: Fpga, dimm_dq[64], dimm_dqs[8]: DiffPair, gnd @ 0V @ PowerPlane) {
  net ss_tx @ UsbSs : DiffPair, clk_50m @ 50ohm;
  net v1v5 "+1.5V" @ 1.5V @ PowerPlane;

  // Pad-exact proximity: each cap pairs 1-to-1 with its physical ball of `fpga`.
  (fpga.VCC.pins, fpga.VCCIO1.pins) -- C(100nF, near = 2.5mm) -- gnd;

  // 2D `.chunks(8)` broadcasts `match` and `swappable` into 8 byte-lane groups,
  // tracing XNets automatically across inline series resistor packs.
  match(fpga.dq.chunks(8), dimm_dqs, tol = 1.2mm);
  swappable(fpga.dq.chunks(8));
  swappable(ss_tx);                                        // DiffPair P/N polarity swap

  keep_away(sw_node, fb_node, 2.0mm);
  kelvin(reg.VOSNS, v1v5);
  flow(j_usb, esd, mux);
}
```

## Requirements

- `python3`
- `kicad-cli` (KiCad 9 or newer; emitted schematics use S-expression format `20250114`)

`$WEFT_HOME` stores converted libraries, extracted scripts, and build outputs.
It defaults to `/tmp/weft`.

## Installation

```sh
cargo install --git https://github.com/Kezii/weft.git --locked
weft --help
```

## Zed setup

`editors/zed` provides the tree-sitter grammar and runs `weft lsp`.

1. Install `weft` on `PATH` (or build locally with `cd weft && cargo build --release`).
2. Open the Zed command palette and run `zed: install dev extension`.
3. Select `editors/zed`.

If `weft` is not on `PATH`, set the binary path in Zed `settings.json`:

```json
{
  "lsp": {
    "weft": {
      "binary": {
        "path": "/path/to/weft"
      }
    }
  }
}
```

Enable inlay hints globally in `settings.json` to show designators and pin types (Zed ignores per-language settings for dev extensions):

```json
{
  "inlay_hints": {
    "enabled": true
  }
}
```

See [editors/README.md](editors/README.md) for full LSP details.
