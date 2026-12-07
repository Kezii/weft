# Weft hardware description language

Weft is a domain-specific hardware description language, designed to be isomorphic to a .kicad_sch file*, offering better abstraction and modularization.

* ignoring the 2d schematic part

## Hello World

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

## Pi filter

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