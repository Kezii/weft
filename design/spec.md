# weft — language specification (draft 0.3)

File extension `.weft`. This is the design of the full language; the compiler
implements a subset (v0), listed in `ARCHITECTURE.md`. Nothing here is frozen:
real use cases that do not fit reopen the design (`design/open-questions.md`).

**Changes since 0.2:**
- One mechanism for definitions: **composition** (`=`, `+`). No classes, no
  traits, no `chip`, `series`, `pintype`.
- Pin types are not built into the compiler: they live in `std/core.weft`.
- **`mpn`** is the last level of every component, the physical part.
  Distributor codes (LCSC, DigiKey, …) attach to the `mpn`; distributors are
  declared with `supplier`, not built in.

Principles:

1. **Everything is a set of fields**, combined by composition.
2. **The pin is the basic object**, defined in the library like everything else.
3. **The protocol mechanism is in the language, the protocols are not.**
4. **The compiler checks, it does not choose** (v1 is manual; see `TODO.md`).
5. **Names only where they are needed.**

Definition keywords: `enum`, `pin`, `part`, `package`, `mpn`, `supplier`,
`interface`, `module`. Plus `net`, `resolve`, `board`.

---

## 0. Lexical level

The lexer accepts a **subset** of Rust tokens: every valid `.weft` file is also
valid input for a Rust macro (§12). `tools/rustlex.sh` checks this with `rustc`.

- Comments `//` and `/* */`. Do not use `//!` and `///`: Rust turns them into attributes.
- Imports and namespaces: see §0.1.
- Path segments that are not identifiers are strings: `use kicad::"74xx";`.
- Every statement ends with `;`. Newlines carry no meaning. Definitions that
  end with `}` take no `;`.
- Quantities are numeric literals with a suffix: `100k`, `1.5pF`, `3.3V`,
  `25mA`, `1k5`, `4.7kΩ`, `10µF`, `0Ω`, `0R`.
- Only two restrictions, both from the Rust lexer:
  - after a lone `0`, no suffix starting with `o`, `b`, `x` (octal, binary,
    hex): write `0Ω`, `0R`, `0 bps`, not `0ohm`, `0bps`;
  - no suffix starting with `e`/`E` (exponent). Electronics has none.
- Identifiers do not start with a digit: `V3V3`, not `3V3` (§8).
- A string must be separated by a space from the previous token: `mpn "X"`,
  not `mpn"X"` (reserved prefix in Rust 2021+).

### 0.1 Namespaces and imports (implemented)

Every file is a namespace, as in Rust. A `use` path names a file, and
optionally an item in it:

| path | file |
|------|------|
| `kicad::<Lib>` | converted KiCad library: project-local (`[libs]`, project sym-lib-table) or stock |
| `std::<name>` | standard library embedded in the compiler (`std::iface`) |
| `a::b` | `a/b.weft` next to the main file |

```
use kicad::Device;                    // namespace: Device::R, Device::C
use kicad::Device as dev;             // namespace alias: dev::R
use kicad::Device::R;                 // one item: R
use kicad::Device::{R, C as Cap};     // several items, with an alias
use kicad::Device::*;                 // every item (glob)
```

Name lookup for `X`: the file's own definitions, then items imported by name,
then globs. Two globs that provide the same name are **not** an error until
that name is used; then the error names both sources and asks for an explicit
import or a qualified name. `Namespace::X` needs the namespace imported with
`use`; longer paths are not allowed in expressions.

Why: 223 stock libraries contain real collisions (`D` in Device and
Simulation_SPICE, `Fuse` in Device and Auxiliary_Items), so one global
namespace cannot work; erroring only on use keeps globs convenient.

## 1. Physical quantities

```
100k;   1.5pF;   3.9nH;   25mA;   3.3V;   0R;   -40degC;
3.3V 3%                 // symmetric tolerance
3.0V .. 3.6V            // range
-0.3V .. VDD + 0.3V     // range with an expression
```

Units are checked: `R(3.3V)` is a type error.

## 2. Composition

The only mechanism to define `pin` and `part`.

```
part A { x : voltage; y : ratio = 1%; }        // declarations, one with a default
part B { z : str; }
part X = A + B { x = 3.3V; z = "hello"; }       // composition
part Y = X { y = 5%; }                           // refinement: the same `=`
```

- A field is **declared** (`x : type;`), declared **with a default**
  (`x : type = v;`) or **assigned** (`x = v;`). `?` makes it optional.
- `= A + B { ... }` merges the fields of the bases, then applies the body.
- **The body wins over the bases.** If two bases assign the same field
  different values and the body does not decide, it is an error.
- The body may narrow a type (`tol : ratio <= 1%;`); it cannot remove fields
  or pins.
- A definition with required fields that have no value is **abstract**.
  Instance arguments complete it: `R(10k)` assigns the first required field,
  the others go by name (`C(1uF, voltage = 25V)`). If something is still
  missing, the error lists the fields.
- `<P: X>` in a module accepts any definition built from `X`.
- Enum variants are written without a prefix when the field type is known:
  `dielectric = C0G;`, `color = Red;`. The prefix (`Dielectric::C0G`) is only
  needed when ambiguous.

## 3. Pins

Defined in `std/core.weft`, not in the compiler. The compiler recognises only
`Pin` and the `Dir` enum, which it needs for checks and for KiCad pin types.

```
enum Dir { In, Out, Io, Od, Tri, Passive, PowerIn, PowerOut, Nc }

pin Pin {
  dir    : Dir;
  domain : pin?;                 // a supply pin of the same part
  v      : range<voltage>?;      // operating voltage (supply pins)
  v_abs  : range<voltage>?;      // absolute maximum to GND
  i_max  : current?;
  pull   : pull?;
}
pin LogicIn  = Pin { vih_min : voltage;  vil_max : voltage; }
pin LogicOut = Pin { voh_min : voltage;  vol_max : voltage; }
pin Passive  = Pin { dir = Passive; }
pin PowerIn  = Pin { dir = PowerIn; }
pin Ground   = PowerIn { v = 0V; }
```

Passive pins are just `Passive`: **a passive part's limits are between its
pins, not on them**, and they are fields of the part (`voltage` of a
capacitor, `power` of a resistor). The check compares the voltage difference
between the two nets (§9).

## 4. Parts

### 4.1 Simple parts

```
part C = TwoTerminal + Sized {
  prefix "C";
  symbol "Device:C";
  pins 1, 2 : Passive;
  ends = (1, 2);
  value      : capacitance;
  voltage    : voltage = 16V;          // limit between the pins
  dielectric : Dielectric = X7R;
}
```

`pins` declares the part's pins. For a simple part the pin name is the pad
number; for a chip the package maps names to pads (§4.2).

In practice most parts come from KiCad: `use kicad::Device;` provides
`part R = kicad "Device:R" { ... }` with pins taken from the symbol, and a
project refines them (`part R0402 = R { footprint = "..."; }`).

### 4.2 Chips: die, package

A die is a part whose `package` is declared but not assigned:

```
part STM32F103_MD {
  prefix "U";
  package : package;
  pins VDD  : PowerIn { v = 2.0V .. 3.6V; }
  pins VSS  : Ground;
  pins PA[0..7] : Stm32Io;
  periph USART1 : Uart { ... }
}

package LQFP48 for STM32F103_MD = import kicad "MCU_ST_STM32F1:STM32F103C_8-B_Tx" {
  footprint "Package_QFP:LQFP-48_7x7mm_P0.5mm";
}

part STM32F103C8T6 = STM32F103_MD {
  package = LQFP48;
  symbol  = "MCU_ST_STM32F1:STM32F103C8Tx";
  flash   = 64kB;
}
```

`import kicad` reads the symbol and builds the pad → pin table, checking that
every symbol pin exists in the die. Die pins missing from the package are
**not bonded**: using them is an error.

### 4.3 Optional signals and pads

- `~` to a non-bonded pin is an error; `~?` connects only if bonded;
  `if mcu.VBAT.bonded { ... }`.
- `for pad in mcu.VDD.pads { ... }` iterates over the physical pads of a pin.

## 5. From generic to physical part: `mpn`, `supplier`, `resolve`

A component's hierarchy always ends with an `mpn`:

```
R  →  R_UniRoyal_0402 (package, tolerance)  →  mpn "0402WGF1002TCE" (10k)
STM32F103_MD (die)  →  STM32F103C8T6 (package)  →  mpn "STM32F103C8T6"
                                                 →  mpn "STM32F103C8T6TR" (reel)
```

### 5.1 `mpn`

```
mpn "STM32F103C8T6" by "STMicroelectronics" = STM32F103C8T6 {
  lcsc = "C8734";
}
mpn "STM32F103C8T6TR" by "STMicroelectronics" = STM32F103C8T6 {
  packaging = reel;
}
```

An `mpn` is a composition like any other, with two differences: it must be
**complete** (no required field without a value), and fields named after a
`supplier` are **that distributor's codes**.

Table form, for families with one code per value:

```
mpn table by "UNI-ROYAL" = R_UniRoyal_0402 (value, mpn, lcsc) {
  (1k,   "0402WGF1001TCE", "C11702"),
  (10k,  "0402WGF1002TCE", "C25744"),
  (100k, "0402WGF1003TCE", "C25741"),
}
```

Each row is `mpn "<mpn>" by "UNI-ROYAL" = R_UniRoyal_0402 { value = <value>; lcsc = "<lcsc>"; }`.
Columns are part fields, `mpn`, or supplier names.

### 5.2 `supplier`

```
supplier lcsc {
  sku    = "C[0-9]+";                                 // validation regex
  url    = "https://www.lcsc.com/product-detail/{sku}.html";
  field  = "LCSC";                                    // KiCad symbol field
}
```

Defined in `std/suppliers.weft` or in the project. The toolchain uses them to
validate codes, write them as symbol fields in `.kicad_sch` (JLCPCB plugins
read the `LCSC` field), and produce BOM columns. A `digikey = "..."` field on
an `mpn` without `supplier digikey` is an error.

### 5.3 `resolve`

An instance in the circuit can be at any level: `R(10k)`,
`R_UniRoyal_0402(10k)`, `STM32F103C8T6`. For the BOM every instance must reach
**exactly one** `mpn`.

1. If exactly one `mpn` is built from the instance's part with the same values
   (`R_UniRoyal_0402(10k)` → `"0402WGF1002TCE"`), that is it.
2. Otherwise the project's `resolve` table decides, top to bottom, first match:

```
resolve {
  R                    => R_UniRoyal_0402;     // then rule 1 on the value
  C if value <= 1nF    => C_Murata_GJM1555;
  STM32F103C8T6        => "STM32F103C8T6";     // two possible mpns: pick one
}
```

3. Zero or several possible `mpn`s is an error that lists them. `weft bom`
   fails listing unresolved instances; the schematic is generated anyway.

## 6. Interfaces and protocols

### 6.0 Signal bundles (implemented, v0)

In v0 an interface is a named, ordered group of signals. Directions may be
written but are not checked yet; roles and topologies (§6.1–6.3) come later.

```
interface DiffPair { p; n; }               // std::iface also has I2c, Uart, Spi, Swd, Usb2
```

Where bundles come from:

- **On a part**, grouping pins once where the part is defined:
  ```
  part UsbC = USB_C_Receptacle {
    iface tx1 : DiffPair = ("TX1+", "TX1-");              // by signal order
    iface i2c : I2c      = (scl = "SCL/OUT2", sda = "SDA/OUT1");   // by name
  }
  ```
  Used as `j.tx1`; one signal as `j.tx1.p`.
- **Module ports** typed with an interface: `module AcCouple(a: DiffPair, b: DiffPair)`.
  On the top module they become one port per signal, named `<port>_<signal>`
  (`host_tx_p`, `host_tx_n`): sheet pins in KiCad.
- **Local bundles**: `net lane0, lane1 : DiffPair;`.
- **Tuples** `(a, b)` of single nets, matched by position to any interface of
  the same width: `Esd2Pairs(j.usb2, (j.CC1, j.CC2), GND)`.

How they connect:

- `a ~ b` between bundles of the same interface (or a tuple of the same width)
  connects signal by signal.
- **A chain containing bundles runs once per signal.** Parts are instantiated
  once per copy; single nets are shared by all copies:
  ```
  a -- C0402(100nF) -- b;            // two capacitors, p-p and n-n
  v1v8 -- R0402(4.7k) -- u.i2c;      // one pull-up per I2C line
  a -- [C(1pF) -- GND] -- b;         // one shunt per signal
  ```
- A single net joined **directly** (no part in between) to a bundle is an
  error: it would short the signals together.
- Bundles of different interfaces or widths in one chain are an error.

### 6.1 Definition

Interface signals have a direction (`Dir`):

```
interface Uart {
  tx  : Out;
  rx  : In;
  rts : Out?;
  cts : In?;
  topology p2p cross(tx, rx) cross(rts, cts);
}
```

### 6.2 Topologies and roles

| topology | meaning |
|----------|---------|
| `p2p`    | two ends. `cross(a, b)` swaps signals (UART). Without `cross`, one end must have the opposite role. |
| `bus`    | N ends. `shared` signals are common, `private` ones are one per peripheral. |

```
interface Spi {
  role controller { sck : Out; mosi : Out; miso : In; cs : Out; }
  role peripheral = flip(controller);
  topology bus { one controller; many peripheral; shared sck, mosi, miso; private cs; }
}

interface I2c {
  scl : Od;
  sda : Od;
  address : int?;
  topology bus { shared scl, sda; require pullup(scl, sda); unique address; }
}
```

`require` and `unique` are checks, not actions.

### 6.3 Peripherals and pinmux

Inside a part:

```
periph USART1 : Uart {
  map default { tx = PA9; rx = PA10; }
  map remap   { tx = PB6; rx = PB7; }
}
periph ADC1 : Adc { ch[0..7] = PA[0..7]; ch[8] = PB0; }
reset_on SWD, JTAG;
exclusive USB, CAN;
```

For chips where each signal picks its pin independently: `tx = PA9 | PB6;`.

### 6.4 Use: everything explicit

```
mcu.USART1 ~ gps.uart;              // `default` map
mcu.USART1 @ remap ~ gps.uart;      // map chosen by hand
mcu.USART1.tx @ PB6;                // F4 style: pin chosen by hand
mcu.ADC1.ch[1] ~ vsense;            // explicit channel
mcu.PB1 -- R(1k) -- Led(Red) -- GND;
mcu.JTAG off;
```

Without `@` the `default` map is used; the compiler never tries other maps. It
checks pins used twice, non-bonded pins, `reset_on`, `exclusive`, types and
roles. On conflict a *note* lists the alternatives without applying them.

## 7. Chains

```
a -- X -- Y -- b;
```

- An element is a **node** (net, pin, pad, port, single-signal interface) or a
  **two-terminal** (part or module with `ends`).
- Consecutive two-terminals: an anonymous net between them. Consecutive nodes:
  the same net.
- `[ ... ]` is a **branch** from the current node (SMILES-style branches).
- `A || B` is a parallel pair, itself a two-terminal.
- A new name in a chain creates a local net; a net with a single connection is
  an error, so typos do not pass.
- A chain may not end on a two-terminal (its far end would be left floating).
- `rev X` reverses a polarised two-terminal.
- `q: Npn(BC847)[c, e]`: a 3+ pin part in a chain, then `q.b ~ ...;`.
- `name: Part(...)` names an instance inside a chain (fixes its designator, §10).
- `for` inside a chain expands repeated segments.

```
in -- [C(1pF) -- GND] -- L(2.7nH) -- [C(1.2pF) -- GND] -- out;
in -- (L(10nH) || C(1pF)) -- out;
```

## 8. Modules and nets

```
module VbatSense(vbat, adc, gnd) {
  vbat -- R(100k) -- adc -- R(100k) -- gnd;
}
module Lpf5(a, b) ends(a, b) { ... }
module Config(u: Hd3ss3220, vcc, gnd) { ... }   // component port
module Stm32f103Core<P: STM32F103_MD>(V3: power, GND: ground) {
  pub mcu = P();
}

net V3V3 "+3V3" : power(3.3V 3%);     // the string is the name shown in KiCad
net GND         : ground;
```

A **component port** (`u: Part`) receives a component instead of a net: a
configuration block for a chip (straps, pull-ups, decoupling) needs one port
instead of one per pin.

The ports of the top module become hierarchical labels in the generated
schematic, i.e. sheet pins when it is used as a sheet in KiCad.

## 9. Checks

All local, no search:

- incompatible directions on one net (`Out`–`Out`, `Nc` connected);
- nets with a single connection;
- interfaces: type, roles, `require`, `unique`;
- pinmux: pins used twice, non-bonded, `reset_on`, `exclusive`;
- pin voltages: a pin on a `power` net checks `v`/`v_abs`; a signal driven by
  a pin with a `domain` checks the receiver's `v_abs` and `vih_min` (direct
  connections only);
- two-terminal voltages: if both ends are on `power` nets, the difference is
  checked against the part's limit (`voltage` for C, etc.; the part names the
  field with `v_rating = voltage;`);
- `supplier` codes match their regex.

## 10. Identity and designators (no lockfile)

- Path: explicit name if any, otherwise `<module>/<Part>#<n>`.
- KiCad UUID = hash of the path. Designators in path order, starting at
  `ref_base + 1`.
- Known limit: inserting an unnamed component before others with the same
  prefix renumbers them. Remedy: name what you care about.
- Undeclared nets: interface signal, then local net, then the innermost port
  name (see open question Q7).

## 11. Project and board

Project settings live in `Weft.toml` (see `weft/src/manifest.rs`): source,
top module, output path, KiCad root for sheets, designator base, local
libraries, tests against reference schematics.

Board-level settings (not implemented):

```
board Demo {
  top    = Main();
  layers = 4;
  bom    { columns = [ref, value, footprint, mfr, mpn, lcsc]; }
  netclass rf50 { impedance = 50Ω; interfaces = [Rf50]; }
}
```

## 12. Rust integration (not implemented)

One AST from two inputs:

- **`.weft` files** (main mode).
- **`weft! { ... }` macro** inside Rust code, for cases that need a real
  language. Here tokens come from `rustc`; the token subset guarantees the
  parser sees the same thing.

```rust
use weft::prelude::*;

fn chebyshev_lpf(order: usize, fc: Hertz, ripple_db: f64) -> Module {
    let (series, shunt) = weft::filters::chebyshev(order, fc, ripple_db, 50.0.ohm());
    weft! {
        module ChebyshevLpf(a, b) ends(a, b) {
            a -- [#(shunt[0]) -- GND]
              -- for i in 0..#(series.len()) { #(series[i]) -- [#(shunt[i + 1]) -- GND] }
              -- b;
        }
    }
}
```

`#(expr)` interpolates a Rust value, only inside `weft!`. A project with Rust
generators is a cargo crate; one without is a folder of `.weft` files.
