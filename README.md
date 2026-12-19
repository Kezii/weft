# Weft

Weft is a hardware description language that compiles `.weft` schematics to KiCad `.kicad_sch` files.
It is isomorphic to a KiCad schematic (without 2D placement) and adds modules, signal bundles, and compile-time checks.

## Features

- `rustc_lexer` syntax
- Single-binary CLI (`weft`) and built-in LSP server (`weft lsp`)
- Direct KiCad symbol import: stock libraries (`use kicad::Device`), project libraries (`[libs]`, `sym-lib-table`, `easyeda2kicad`)
- Series/shunt chain notation (`~`, `--`, `[...]`), polarized end checks (`[A, K]`)
- Part composition, signal bundles (`interface`, `iface`), and typed component ports
- Compile-time checks: unconnected pins, single-connection typos, fighting outputs, undriven inputs, connected `Nc` pins
- Separate manufacturing data (`bom.weft`): footprints, distributor codes, DNP (`fitted = false`), generic and JLCPCB BOM export
- Stable designators across source edits (`weft.lock`)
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

### Series / shunt chains

```c
use kicad::Device::{C, L};

module PiFilter(in, out, gnd) {
  in -- [C(1uF) -- gnd] -- L(1uH) -- [C(1uF) -- gnd] -- out;

  //  in ------- L ------- out
  //        C         C
  //        |         |
  //       gnd       gnd
}
```

### Part composition, signal bundles, and component ports

Extend KiCad symbols with typed pin groups (`iface`), run chains across whole bundles, and pass components into helper modules:

```c
use kicad::Device::{R, C};
use kicad::Connector::USB_C_Receptacle;
use std::iface::{DiffPair, I2c};

part UsbC = USB_C_Receptacle {
  iface usb2 : DiffPair = ("D+", "D-");
  iface tx1  : DiffPair = ("TX1+", "TX1-");
}

// One capacitor per signal in the bundle (2 capacitors total).
module AcCouple(a: DiffPair, b: DiffPair) {
  a -- C(100nF) -- b;
}

// One pull-up per signal in the bundle.
module PullUps(i2c: I2c, v1v8) {
  v1v8 -- R(4.7k) -- i2c;
}

// Component port: passes the part instance instead of listing its pins.
module UsbPower(j: UsbC, vbus, gnd) {
  j.VBUS ~ vbus;
  gnd ~ j.GND ~ j.SHIELD;
  nc j.SBU1, j.SBU2;
}
```

Full projects are in [examples/](examples/) (`usb_c`, `stm32sdr`, `kicad_project_integration`).

### Manufacturing data (`bom.weft`)

Keep footprints, part numbers, and DNP flags out of circuit files. Entries match by part lineage and normalized value (`4k7`, `4.7k`, `4700` match the same entry):

```c
use kicad::Device::{R, C};

bom {
  R         { footprint = "Resistor_SMD:R_0402_1005Metric"; }
  R(10k)    { LCSC = "C25744"; }
  C         { footprint = "Capacitor_SMD:C_0402_1005Metric"; }
  R(0R)     { fitted = false; }  // DNP in KiCad and omitted from JLCPCB BOM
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
```

## Requirements

- `python3`
- `kicad-cli` (KiCad 9 or newer; emitted schematics use S-expression format `20250114`)

`$WEFT_HOME` stores converted libraries, extracted scripts, and build outputs.
It defaults to the OS cache directory (`~/.cache/weft` on Linux, `~/Library/Caches/weft` on macOS, `%LOCALAPPDATA%\weft` on Windows).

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
