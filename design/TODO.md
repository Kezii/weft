# TODO — after v1

Nice things deliberately left out of the first version. v1 is manual: the
compiler checks, it does not choose. Each item below adds a *solver* or some
*state*, which is why it waits. Language questions that need a decision first
are in `open-questions.md`.

## Identity

- [x] **Lockfile** (`weft.lock`): designators (and UUIDs, derived from them)
      fixed across builds, keyed by connectivity identity (spec §10).
- [ ] Re-matching after a rename (net, port, module instance): pair the
      removed and added entries of one module 1:1 when unambiguous.
- [ ] Choices (pinmux, resolved parts) in the lock, once there are any.

## Pinmux

- [ ] **Pinmux solver**: with `mcu.USART1 ~ gps.uart` and no `@`, try every map
      and pick a conflict-free combination. A small constraint problem, but it
      needs determinism, stability (needs the lockfile) and messages that
      explain *why* there is no solution.
- [ ] **Allocation**: `mcu.ADC1.any`, `mcu.gpio`, `mcu.gpio(Stm32Io_FT)`.
- [ ] **Resource ports**: a submodule asking for "a GPIO" without seeing `mcu`.
- [ ] v1 conflicts list the alternatives in a *note*; next step: propose the fix.

## Parts

- [ ] Requirements in the source (`C(22uF, voltage >= 16V)`) checked against
      the BOM entries: today an entry applies when no field contradicts the
      source by equality (spec §5); extend to ranges and inequalities, with
      entry fields as part parameters (`voltage = 25V`).
- [ ] Vendor CPL export (JLCPCB format; needs board positions). The BOM is done:
      `weft bom --format jlcpcb`.
- [ ] Parts not assembled (DNP, hand-soldered): exempt from `[bom] required`.
- [x] LSP code action: add the `bom.weft` entries of the groups that lack a
      required field.

- [ ] **Parametric selection**: `TvsDiode(c_j <= 0.3pF)` picks a part from a
      catalogue (jlcparts) satisfying the constraints. atopile's approach.
- [ ] `resolve` with constraints, not only equality and ranges.
- [ ] Parts from an LCSC code (easyeda2kicad: symbol, footprint, 3D), written
      into a project-local library.
- [ ] Full chip importer: remap groups from ST's `STM32_open_pin_data`,
      electrical limits from datasheets.

## Checks

- [x] Pin directions on each net (spec §9): outputs fighting, `Nc` connected,
      inputs nothing drives.
- [ ] A way to correct a wrong pin direction of a library symbol from a
      composition (today only by fixing the symbol: compositions cannot touch
      pins). EasyEDA imports have most pins `Unspecified`/`Io`.
- [ ] Port directions inferred from the pins inside a module, shown as inlay
      hints, and used for the sheet pin shapes in KiCad.

- [ ] Voltage propagation through passives (dividers), level shifters, LDOs.
- [ ] Current budget: sum of `i_max` on a `power` net vs. the source.
- [ ] SRF warning: an inductor used above a fraction of its self-resonance.

## Netclasses and RF

- [ ] Impedance propagated along the main path of chains between `Rf50` ports.
- [ ] Differential pairs from interface `diffpair` declarations.

## Schematic

- [ ] Real automatic layout (ELK / elkjs) instead of "grid + labels".
- [ ] SPICE export from the parts' `spice` fields.

## Tooling

- [x] Parallel `weft lib sync` (223 stock libraries: 2:16 -> 19 s on 16 cores).
- [x] Error-tolerant lexer and parser (`rustc_lexer`, recovery, all errors).
- [ ] Keep comments in the token stream (formatter, doc comments on parts).
- [x] LSP: diagnostics, completion, hover; tree-sitter grammar; Zed extension.
- [x] LSP: go to definition (project, std, converted libraries, pins, signals).
- [x] LSP: references, highlight, rename (checked by elaboration; weft.lock and
      bom.weft follow), signature help, document/workspace symbols, inlay hints
      (designators, pin directions, interface types).
- [x] LSP code action: add a missing `use`.
- [ ] LSP: code action to declare an implicit net; formatting (after `weft fmt`).
- [ ] `weft fmt`.
- [ ] `.kicad_sch` → `.weft` import of whole schematics.
- [ ] Port the Python KiCad I/O to Rust if the python3 dependency becomes a problem.
- [ ] Direct `.net` / pcbnew update without going through `.kicad_sch`.
