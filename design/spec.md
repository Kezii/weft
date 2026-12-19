# weft — language specification (draft 0.3)

File extension `.weft`. This is the design of the full language; the compiler
implements a subset (v0), listed in `.agents/skills/weft-dev/SKILL.md`. Nothing here is frozen:
real use cases that do not fit reopen the design. Open questions and
unimplemented parts are tracked as project issues.

**Changes since 0.2:**
- One mechanism for definitions: **composition** (`=`, `+`). No classes, no
  traits, no `chip`, `series`, `pintype`.
- Pin types are not built into the compiler: they live in `std/core.weft`.
- Manufacturing data (MPN, distributor codes, footprints that are not a
  design choice) is out of the circuit: it lives in the project's BOM file,
  `bom.weft` (§5).

Principles:

1. **Everything is a set of fields**, combined by composition.
2. **The pin is the basic object**, defined in the library like everything else.
3. **The protocol mechanism is in the language, the protocols are not.**
4. **The compiler checks, it does not choose** (v1 is manual).
5. **Names only where they are needed.**

Definition keywords: `enum`, `pin`, `part`, `package`, `interface`,
`module`. Plus `net`, `board`.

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
- A string does not span lines (stricter than Rust, so still a subset): an
  unclosed `"` is then reported on its own line instead of swallowing the
  file up to the next `"`, which matters while typing.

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
enum Dir { In, Out, Io, Od, Oe, Tri, Passive, PowerIn, PowerOut, Nc, Free, Unspecified }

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
project uses them as they are (footprints in `bom.weft`, §5) or refines them
where the package is a design decision (`part C0805 = C { footprint = "..."; }`).

### 4.2 Chips: die, package (not implemented)

Today a chip is a KiCad symbol (`part X = kicad "Lib:Sym"`), pins and pads
included; `package`, `periph` and `import kicad` below are the target design.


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

### 4.3 Optional signals and physical pads

- `~` to a non-bonded pin is an error; `~?` connects only if bonded;
  `if mcu.VBAT.bonded { ... }` (not implemented).
- `u.VDD.pins` (implemented) exposes the physical pads of a multi-pad pin as a
  wire array (`net[N]`): `u.VCC ~ v1v1; u.VCC.pins -- C(100nF) -- gnd;` or
  `(u.VDD33.pins, u.VDDIO.pins) -- C(100nF) -- gnd;`.
- `alias` and `dir` in `part` bodies (implemented): `kicad2weft` unpacks
  unambiguous `/`-separated multifunction pin names, active-low (`~{CS}`, `RAS#`
  → `CS_N`, `RAS_N`), subscript (`IO_{0}` → `IO0`), and differential (`TX1+`/`TX1-`
  → `TX1_P`/`TX1_N`) pins into explicit `alias` declarations (documenting
  collisions in comments), and `part` refinements can declare semantic aliases
  (`alias vsense = PA5 : In;`) or override `Unspecified` pin directions
  (`dir PG, INT_N : Od;`).

## 5. Manufacturing data: `bom.weft` and module `bom` blocks (implemented)

The source describes the circuit: parts, values, connections, and the design
decisions that make it work. What is needed only to buy and place it
(footprint when it is not a design choice, MPN, distributor codes) lives in
the project's BOM file, `bom.weft` (`[bom] file` in Weft.toml, which holds only
`use` declarations and `bom` blocks), or in module-scoped `bom` blocks inside
reusable `.weft` files (where outer `bom.weft` > caller `.weft` > callee `.weft`
overrides field by field).

```
use kicad::Device::{R, C};
use dcdc::C0805;

bom {
  R            { footprint = "Resistor_SMD:R_0402_1005Metric"; }
  C            { footprint = "Capacitor_SMD:C_0402_1005Metric"; }
  C(100nF)     { LCSC = "C1525"; }
  C0805(10uF)  { Manufacturer = "Murata"; MPN = "GRM21BR61E106KA73L"; LCSC = "C15850"; }
}
```

- An entry names a part, an optional value, and optional source-field selectors
  (`C(100nF, voltage = 50V) { LCSC = "C307331"; }`, `R(100R, tol = "0.1%") { ... }`):
  an entry with head selectors applies only to components that set those fields
  with matching values in the circuit source, and outranks plain `C(100nF)`.
- An entry describes its own fields plus those of the **less specific
  entries that cover it**, except fields its part's definition sets:
  `C(100nF) { LCSC = "C1525"; }` under `C { footprint = "...0402"; }` is a
  0402 capacitor; `C0805(10uF) { ... }` does not take that footprint, since
  `part C0805` sets its own.
- An entry **applies** to a component when its part is in the component's
  composition chain (an entry for `C` covers `C0805 = C { ... }`), its value,
  if it has one, is the component's, and none of its fields contradicts a
  field the source sets (part definition or instance). Values compare by
  magnitude: `4k7` = `4.7k` = `4700`, `10u` = `10uF` = `10µF`, `4R7` = `4.7`;
  values that are not numbers (`TPS563200`) compare as written.
- Of the entries that apply, the **most specific** goes first: most derived
  part, then with a value, then the one agreeing with more of the source's
  fields. It fills the fields the component lacks; less specific ones follow
  while they still agree (so `R { footprint }` is a default under
  `R(910k) { LCSC }`). Two entries equally specific that both apply are an
  **error**: tell them apart with a field, in the source or in the entries.
  The source is never overridden: an entry that disagrees with it simply
  does not apply, and the messages say so (`` `C(22uF)` (line 11) does not
  apply to C205: it sets `footprint` = `...0402` (from `C` at line 9), the
  source `...0805` ``).
- The file is **written by hand only**: the compiler never rewrites it. The
  language server shows what each entry applies to as an inlay hint
  (`C(100nF) 6× C1 C2 C3 +3`), and on a part call what it got from the file.
- Limit: an entry that says nothing about a field (no footprint of its own,
  none from a covering entry) cannot be checked against it. Give part-number
  entries a footprint, or a covering `Part { footprint = ...; }`.
- `[bom] required` in Weft.toml (default `["footprint"]`) lists the fields
  every component must end up with. A component without one is a
  **warning** in `weft check`, `weft build` and the editor, and an **error**
  in `weft bom`, which exports the table: the schematic can be worked on
  before the parts are chosen, an order cannot be placed without them.
- An entry (or a `part` definition / part call) may say `fitted = false` (a
  boolean, so a text value is an error): the components it applies to are
  **not fitted** (DNP: hand-soldered or left off the board). It is inherited
  along the entries like the fields, and `fitted = true` (or explicit call
  `fitted = ...`) overrides a covering entry. An unfitted component is exempt
  from `[bom] required` except `footprint` (its pads are on the board); KiCad
  marks it `dnp` and excluded from its BOM.
- An entry (or a `part` definition / part call) may say `bom = false`: the
  component is placed on the PCB (`dnp no` when `fitted = true`) but excluded
  from BOM exports (`in_bom no`, omitted from `weft bom` and `--format jlcpcb`,
  and exempt from `[bom] required` except `footprint`), for bare copper or
  mechanical features such as mounting holes, test points, and solder jumpers.
- Also warnings: an entry in the project's BOM file or main file that applies
  to nothing (a stale value, a contradiction with the source, a more specific
  entry always winning).
  Errors: an unknown name, a name that is not a part, two entries equally
  specific for one component in the same file, `value` as a field, a definition
  inside the dedicated BOM file.
- `weft bom [-o OUT.csv]` writes the table (default
  `<target>/<name>.bom.csv`, or `[bom] out`): one row per part, value and
  fields, with quantity and designators; columns `footprint`, the required
  fields, then every other field the BOM file set, and a `fitted` column
  (yes/no) when some component is not fitted, so such rows stay visible
  without being ordered.
- `weft bom --format jlcpcb` writes JLCPCB's assembly BOM instead (default
  `<target>/<name>.jlcpcb.csv`): columns `Comment,Designator,Footprint,LCSC
  Part #`, one row per value, footprint and code, designators comma-separated
  in one quoted cell; Comment is the value, Footprint the footprint name
  without its library, the code the `LCSC` field (empty if absent; add `LCSC`
  to `[bom] required` to make it an error). Components that are not fitted
  are left out: they are not assembled. The CPL (positions) is not
  exported.

History: the in-language `mpn` / `supplier` / `resolve` design (draft 0.3)
put this data in the circuit; then a `bom.csv` merged by the compiler kept it
out, but had no editor support (no go to definition, no rename-safe names, no
diagnostics where the data is written) and mixed what the user writes with
what the compiler derives.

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
  Used as `j.tx1`; one signal as `j.tx1.p`. Worth it for a part used in
  several places (an MCU, a library part); for a pair used once a tuple does
  the same: `(j["TX1+"], j["TX1-"]) ~ mux.tx1`.
- **Signal arrays and nested interfaces** (implemented):
  ```
  interface DdrByte {
    dq[8] : Io;
    dqs   : DiffPair;
  }
  interface DdrChannel {
    bytes[8] : DdrByte;
    ck[2]    : DiffPair;
  }
  ```
  `part` `iface` declarations support untyped wire arrays (`iface a[4] = (2, 1, 4, 3);`),
  typed interface arrays (`iface ck[2]: DiffPair = ((J1, J2), (J15, P12));`), and
  nested positional or named mappings (`dqs[0].p = A1` or `dqs = ((p = A1, n = B1), ...)`).
- **Indexing, slicing, gathering, projections, and `.chunks(K)`** (implemented):
  - 1D indexing & slicing: `bus[i]`, half-open `bus[0..4]`, inclusive `bus[0..=3]`,
    and multi-index gather `dq[0, 1, 4, 5]` (with `+`, `-`, `*`, `/`, `%` on integer
    literals and `const` parameters);
  - field projection across interface arrays: `u.ck.p -- R(100) -- u.ck.n;`
    (`DiffPair[N]` -> `net[N]`);
  - `.chunks(K)` reshapes a length-`N` array (`N % K == 0`) into `[N/K][K]`, and
    `[.., i0, i1, ...]` slices the inner dimension across every outer element
    (`fpga_dq.chunks(8)[.., 0, 1, 4, 5]` -> `net[4][8]`);
  - `.join` explicitly ties all wires of a wire array onto a single net
    (`gnd ~ u.dm.join;`, `v3v3 ~ led.VDD.join;`).
- **Module ports** typed with an interface or array: `module AcCouple(a: DiffPair, b: DiffPair)`,
  `module Slot(dq[64], dqs[8]: DiffPair)` (or `dqs: DiffPair[8]`).
  On the top module they become one port per leaf signal, named `<port>_<signal>`
  (`host_tx_p`, `dq_0`, `dqs_0_p`): sheet pins in KiCad.
- **Local bundles and arrays**: `net lane0, lane1 : DiffPair;`, `net mid[8];`,
  `net ck[2] : DiffPair;`.
- **Tuples** `(a, b)` of nets or sub-bundles (splatted in leaf order), matched by
  position to any bundle or array of the same width: `Esd2Pairs(j.usb2, (j.CC1, j.CC2), GND)`.

How they connect:

- `a ~ b` between bundles of the same interface (or a tuple of the same width)
  connects signal by signal.
- **A chain containing bundles runs once per signal.** Parts are instantiated
  once per copy; single nets are shared by all copies:
  ```
  a -- C(100nF) -- b;            // two capacitors, p-p and n-n
  v1v8 -- R(4.7k) -- u.i2c;      // one pull-up per I2C line
  a -- [C(1pF) -- GND] -- b;         // one shunt per signal
  ```
- A single net joined **directly** (no part in between) to a bundle is an
  error: it would short the signals together.
- Bundles of different interfaces or widths in one chain are an error.

### 6.1 Definition (not implemented)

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

### 6.2 Topologies and roles (not implemented)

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

### 6.3 Peripherals and pinmux (not implemented)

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

### 6.4 Use: everything explicit (not implemented)

`~` between bundles exists (§6.0); `@`, maps, channels and `off` do not.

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
u.VCC33 ~ v3v3 -- C(100nF) -- gnd;
```

- `--` puts a part in series, `~` joins nodes on the same net: `--` needs a
  part on at least one side, `~` a node on both (`a -- b` and `a ~ R(1k)` are
  errors). Next to a branch either is accepted.
- An element is a **node** (net, pin, pad, port, single-signal interface) or a
  **two-terminal** (a two-pin part, or a module declaring `ends(a, b)` / called
  with `M(...)[a, b]`; implemented).
- A pin is `u.NAME`, `u.3` by pad number, or `u["D+"]` when its name is not
  an identifier (`u["SCL/OUT2"]`).
- Consecutive two-terminals: an anonymous net between them. Consecutive nodes:
  the same net.
- `[ ... ]` is a **branch** from the current node (SMILES-style branches).
- `A || B` is a parallel pair, itself a two-terminal (not implemented).
- A new name in a chain creates a local net; a net with a single connection is
  an error, so typos do not pass.
- A chain may not end on a two-terminal (its far end would be left floating).
- `q: Npn(BC847)[c, e]`: a 3+ pin part in a chain, then `q.b ~ ...;` (not
  implemented).
- A two-terminal names its ends in the chain when it matters:
  `LED("YELLOW")[A, K]` (the pin on the left, the pin on the right). Without
  them the ends are the part's `ends` (§4.1), else the order the pins are
  declared in; a `polarized` part has to name them.
- `name: Part(...)` names an instance inside a chain (fixes its designator, §10).
- `N * [ ... ]` repeats a parallel shunt branch `N` times from the current node
  (`v1v1 -- 23 * [C(100nF) -- gnd];`), `N * Part(...)` places `N` copies of
  a two-terminal part in series (`a -- 2 * L(10nH) -- b;`), and standalone
  `N * Module(...)` instantiates a module `N` times (implemented).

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

A **`const` value parameter** (`module Divider(top, mid, gnd, const r_top, const r_bot = 10k)`)
passes a compile-time value (resistance, capacitance, color string, or integer count)
into a module, usable as a part/module value argument or inside integer expressions
(including port/net array lengths such as `module PullUps(lines[n], vcc, const n)`).

**Vectorized module calls and component arrays** (implemented) replace imperative
loops with declarative broadcasting:
- **Module-call broadcasting**: passing an `N`-element array `T[N]` (or an array
  literal `[v0, v1, ...]`) to a port expecting `T` (or `const`) instantiates the
  module `N` times, sharing non-vectorized arguments across all `N` instances
  (the same rank-broadcasting law as chains). `N * Module(...)` repeats a module
  call `N` times when all arguments are shared.
- **Component and module arrays**: `led[3] = Ws2816a();` creates 3 instances
  (`led[0]..led[2]` in `weft.lock`). Member access projects across the array
  (`led.DI` is `net[3]`, `led.VDD.join ~ v3v3;`), while slicing handles boundary
  stages without conditionals (`led[0..2].DO ~ d; nc led[2].DO;`).

The ports of the top module become hierarchical labels in the generated
schematic, i.e. sheet pins when it is used as a sheet in KiCad.

**Net names.** A net takes the name seen from the outermost scope that
touches it: a `net` or port name, prefixed by the module instance path
(`usb.vbus`); failing that, a pin of a named component as written there,
`j.CC1`, or `j.tx1_p` for a signal of a part interface (through a component
port, the component's own name: `mux.DIR`, not `u.DIR`). The name of a
submodule's port is used only when nothing outside names the net. Nets between
two parts in a chain, which nothing names, are `_N1`, `_N2`, ...

## 9. Checks

All local, no search:

- incompatible directions on one net (implemented): two push-pull outputs
  (`Out`, `PowerOut`) or one against an open collector/emitter (`Od`, `Oe`);
  a pin marked `Nc` connected to anything; a net with only inputs (`In`,
  `PowerIn`) that does not reach a port of the top module (a port is driven
  from outside the sheet). `Unspecified` and `Free` pins are not checked;
- nets with a single connection;
- every pin is used, like every variant in a Rust `match` (implemented):
  connected, or marked `nc u.X;` (drawn as a no-connect flag). Pins marked
  `Nc` or `Free` in the symbol are exempt; pins sharing a name count once;
- interfaces: type, roles, `require`, `unique`;
- pinmux: pins used twice, non-bonded, `reset_on`, `exclusive`;
- pin voltages (implemented): rails declare operating voltages on `net`,
  `interface` signals, or top-module ports (`@ 3.3V`, `@ 5V..9V`); submodule
  ports and part pins (`pin`, `alias`, `dir`) declare allowed windows
  (`@ 2.5V..5.5V`); `domain <supply> : <pin_or_iface>, ...;` binds IC pins or
  interfaces to a supply pin on the same part and verifies direct rail straps
  (`[0V, V_dom]`) and cross-component I/O domain agreement (with per-pin `@`
  overrides for tolerant inputs);
- two-terminal voltages (implemented): after `bom` resolution merges `voltage`
  fields from source and `bom` entries, any fitted two-terminal component across
  two nets with known operating voltages checks worst-case `|Va - Vb| <= voltage`
  (error) and optional `[erc] voltage_derating` in `Weft.toml` (warning);

## 10. Identity and designators: `weft.lock` (implemented)

A component's identity does not depend on where it is written:

- named component: `<module path>/<name>` (`u`, `Esd2Pairs(...)/u`);
- unnamed: `<module path>/<prefix>(<nets it touches>)`, the nets as the
  module sees them: port, then local net, then `u.PIN` of a named component
  or component port, else `_`. `Feedback/R(fb,vout)`.
- twins (same prefix and nets) get `[value]`, then `#n` in source order:
  `C(GND,VIN)[10uF]#1`. Twins are interchangeable, so the order is harmless.
- module path: an instance's name, or the module name; when a module is
  instantiated several times in one module, its arguments are added:
  `AcCouple(mux.TX1p,j.TX1+)/`.

The value and the part name are not part of the identity: `33k -> 30k` or
`R0402 -> R` keeps the designator.

`weft.lock` (project root, committed) holds one line per component,
`<designator> <identity>`. `weft build` and `weft check` update it: locked
components keep their designator, new ones are appended with the next free
number (above everything in the lock, so a number is not reused at once),
removed ones are dropped. Every addition or removal is a warning, so a
designator never changes silently. An explicit `ref = "R5"` wins. Deleting the
file renumbers everything in source order from `ref_base + 1`.

KiCad UUIDs are a hash of the designator, so the PCB stays linked as long as
the designator does.

What still changes a designator: rewiring a component (it is a different
component), renaming a net or port it touches, renaming the module instance
it lives in. Each is reported.

Undeclared nets are named as in §8 (net names).

## 11. Project, layout hints, and board

Project settings live in `Weft.toml` (see `weft/src/manifest.rs`): source (the
top module is the one called `Root`: named, never guessed), output path,
designator base, modules written as sheets for a KiCad project (`[sheets]`:
unannotated, KiCad numbers them, no `weft.lock`), local libraries, `[erc]`
(`voltage_derating`, `layout_hints`), and tests against reference schematics.

First-class physical, EM, timing, placement, and autorouter hints (implemented in v0):

- `netclass Name { impedance = 50ohm; diff_impedance = 90ohm; skew = 0.15mm; width = ...; min_width = ...; diff_gap = ...; clearance = ...; via_diameter = ...; via_drill = ...; max_vias = 2; route = trace | plane; return_vias = true; layers = "outer"; }`
- Repeatable `@` specs on `net`, `interface` signals, `module` ports, and `part` `iface`: `@ 3.3V @ PowerPlane`, `@ 90ohm`, `@ 50Ω`, `@ UsbSs`.
- Placement proximity: inline `C(100nF, near = 2.5mm)` (pad-exact in chains, incl. `.pins`), `near = u` / `near = u.VIN`, `near = false` (distributed plane cap exemption), and module directive `near(subject, target, [max_mm]);`.
- Module EM/topology directives: `match(sigs..., tol = 1.2mm | 10ps, name = "...");` (with 2D `.chunks(K)` outer-dimension broadcasting and automatic XNet tracing across inline series passives), `keep_away(aggressor, victim, gap_mm);`, `flow(stage1, stage2, ...);`, `kelvin(sense_pin, target);`.
- Autorouter swappability: `swappable(a, b);` / `swappable(p1, p2, ...);` in `part` (coupled multi-element packs and pin swap groups), and `swappable(fpga.dq.chunks(8));` / `swappable(ss_tx);` in `module` (checked against `PowerIn`/`PowerOut` and `domain` voltage compatibility).
- Exported in `weft ir` (`"layout"`), to `<name>.kicad_dru` during `weft build` / `weft layout --format dru`, and to `KiCadRoutingTools` JSON (`weft layout --format krt`).

Stackup-level board settings (not implemented):

```
board Demo {
  top    = Root();
  layers = 4;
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
