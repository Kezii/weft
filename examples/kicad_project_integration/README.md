# KiCad project integration

weft has two modes:

- **weft is the schematic.** No Eeschema: `weft build` writes the
  `.kicad_sch` that goes to pcbnew, and weft owns the designators
  (`weft.lock`, keyed by what each component connects, so a change in the
  `.weft` does not shuffle the PCB). This is what `examples/usb_c` does.
- **weft inside a KiCad project** (this example). KiCad owns the project and
  its numbering; weft only supplies blocks, like a package manager: each
  module listed in `[sheets]` is written as a sheet that KiCad places and
  annotates.

```
board/                  KiCad project
  board.kicad_pro
  board.kicad_sch       root, hand-drawn: connectors + two sheets using dcdc.kicad_sch
  dcdc.kicad_sch        generated from module Buck: do not edit
dcdc/                   weft project
  Weft.toml             [sheets] Buck = "../board/dcdc.kicad_sch"
  dcdc.weft             the circuit
  bom.weft              footprints and part codes
  flat.weft             the same board entirely in weft, for comparison
```

## Workflow

1. Start from a KiCad project, new or existing (`board/`).
2. Next to it, `weft new dcdc`, write the circuit, and list the modules to
   export in `Weft.toml`:
   ```toml
   [sheets]
   Buck = "../board/dcdc.kicad_sch"
   ```
3. `weft build` in `dcdc/` writes the sheet files. Each module is flattened
   into its file; its ports become hierarchical labels.
4. In KiCad, on the root: *Add hierarchical sheet*, file `dcdc.kicad_sch`, as
   many times as needed. The ports (`Buck(VIN, VOUT, GND)`) are the sheet
   pins; wire them like any other sheet.
5. *Annotate* in KiCad: the generated symbols come unannotated (`R?`).

After a change to the `.weft`: `weft build`, reopen the schematic in KiCad
(it does not reload a changed sheet by itself), annotate again. The symbols
keep their UUIDs across builds (they follow the component's identity in the
module), so the PCB stays linked to its footprints.

What weft still guarantees: `weft check` checks every sheet module, including
the fields `[bom] required` asks for (footprint, LCSC, ...), which end up on
the symbols. The BOM itself comes from KiCad, together with the hand-drawn
parts.

Notes:

- weft never overwrites a schematic it did not generate (an empty one, as
  KiCad creates for a new sheet, is fine).
- The generated files embed their symbols, so the KiCad project needs no weft
  library.
- Without `top` or `out` in `Weft.toml`, a project with `[sheets]` builds no
  top schematic; `weft bom` refers you to KiCad.
- ERC on the root reports `VIN` and `GND` of the regulators as power inputs
  not driven: the supply comes from a connector, and the root has no
  `PWR_FLAG`. That is the root's business, not the sheets'.
