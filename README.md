# Weft hardware description language

Weft is a domain-specific hardware description language, designed to be isomorphic to a .kicad_sch file*, offering better abstraction and modularization.

* ignoring the 2d schematic part

## Features

- rustc_lexer based syntax
- full fledged LSP server
- single-binary cli tool
- kicad library interop, can include global and local symbols (i.e. easyeda2kicad)
- compile-time ERC checks
- compile into a single .kicad_sch
- or to several .kicad_sch for kicad interop, settings in Weft.toml

## Examples

### Hello world

```weft
use kicad::Device::{R, C, LED};
use kicad::Regulator_Linear::AMS1117_3_3;


module led(vcc, gnd) {
  led = LED("YELLOW");
  vcc -- R(1k) -- led.A;
  led.K ~ gnd;
}

module Root() {
  net VCC, V3V3, GND;

  ldo = AMS1117_3_3();
  ldo.VI ~ VCC -- C(1uF) -- GND;
  ldo.VO ~ V3V3 -- C(22uF) -- GND;
  ldo.GND ~ GND;
  
  led(VCC, V3V3);
}
```

```bash
weft new test1

[...]

weft build
weft bom
```

### Series / shunt dipole representation

```weft
module PiFilter(in, out, gnd){
  in -- [C(1uF) -- gnd] -- L(1uH) -- [C(1uF) -- gnd] -- out;

  // Equivalent to:
  // 
  //  in ------- L ------- out
  //        C         C
  //        |         |
  //       gnd       gnd
}
```

### Installation

```bash
cargo install --git https://github.com/Kezii/weft.git --locked
```

```bash
weft --help
```