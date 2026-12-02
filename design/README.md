# weft — design

The design of the full language. The implemented subset (v0) and the
repository layout are in `../ARCHITECTURE.md`.

| file | content |
|------|---------|
| `spec.md` | language specification, draft 0.3 |
| `open-questions.md` | design questions raised by real use cases, waiting for a decision |
| `TODO.md` | deliberately postponed features (solvers, allocation) |
| `atopile-notes.md` | what we learned from atopile and from KiCad's symbol data |
| `examples/usb_c_ideal.weft` | the USB-C bench as it should read with interfaces |
| `examples/std/core.weft` | `Dir`, `Pin` and pin types, basic abstract parts |
| `examples/std/suppliers.weft` | LCSC, DigiKey, Mouser as `supplier`s (superseded by `bom.weft`, spec §5) |
| `examples/std/protocols.weft` | UART, SPI, I2C, SWD, JTAG, ADC, USB, CAN, Rf50 |
| `examples/std/passives.weft` | generic R, C, L, LED, TVS, crystal, DNP |
| `examples/lib/vendors.weft` | from generic parts to `mpn`s with LCSC codes (superseded by `bom.weft`) |
| `examples/lib/st/stm32f103.weft` | die, 3 packages, 4 parts, 5 mpns, package-generic core module |
| `examples/rf_frontend.weft` | chains: LC ladder, pi match, balun, front end |
| `examples/main.weft` | a full board and the errors it should produce |
| `examples/project.weft` | board and outputs; its `resolve` table is superseded by `bom.weft` |

The files in `examples/` are design material: most of them use features the
compiler does not have yet.

## Decisions

1. **v1 is manual: the compiler checks, it does not choose.** Pinmux maps, ADC
   channels and GPIOs are written by the user; footprints and part codes are
   written in `bom.weft`. Solvers and allocation are in `TODO.md`.
2. **One definition mechanism: composition** (`part X = A + B { }`). No classes
   or traits: weft describes data, not behaviour.
3. **Pins are defined in the library** (`std/core.weft`). The direction is an
   enum; a passive part's limits are between its pins, not on them.
4. **Manufacturing data stays out of the circuit.** `bom.weft` gives
   footprints, manufacturer part numbers and distributor codes to the parts it
   matches (spec §5); `LCSC` is an ordinary field name, nothing is built in.
   (Earlier drafts ended every part hierarchy in an `mpn` with `supplier`
   fields; `suppliers.weft`, `vendors.weft` and `resolve` show that design.)
5. **Chip = part without a package**; the package is a pad table imported from
   the KiCad symbol; the orderable part fixes the package.
6. **Protocols: mechanism in the language, protocols in the library.**
7. **Chains with branches and parallels** (`--`, `[...]`, `||`), SMILES-style
   (`||` not implemented yet).
8. **Rust tokens**: the lexer accepts a subset of Rust tokens, so every file is
   also valid input for `weft! { }`. The compiler is in Rust; KiCad I/O is in
   Python, embedded in the binary.
9. **The design stays open**: real use cases that do not fit reopen it
   (`open-questions.md`).

## Lexical constraints (checked with rustc)

| written | result | write instead |
|---------|--------|---------------|
| `0ohm`, `0bps` | error: `0o`/`0b` are octal/binary | `0Ω`, `0R`, `0 bps` |
| units starting with `e`/`E` | error: exponent | none exist in electronics |
| `mpn"X"` | error: string prefix | `mpn "X"` |
| `3V3` as a name | it is a number | `net V3V3 "+3V3"` |
| `100k` `1.5pF` `4.7kΩ` `10µF` `0Ω` `1k5` `0402` `115200baud` | ok | — |
| `--` `[...]` `\|\|` `~` `~?` `@` `->` `<P: X>` | ok | — |

Every statement ends with `;`.
