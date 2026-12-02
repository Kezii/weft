# Open questions

Language questions raised by real use cases. Each one needs a decision with
the user before it is implemented (see "The language design is always open"
in ARCHITECTURE.md). Newest first. Resolved questions stay here, marked
**[resolved]**, with the decision taken.

## From using bom.csv (manufacturing data)

**Q16. Which BOM entry applies to a component. [resolved]** The first
`bom.weft` matched on (part, value) as written: `C(10uF)` did not cover a
`C0805(10uF)` nor `10u`, and an entry whose LCSC code was a 0402 landed on a
component the source made 0805 (the source kept its footprint, the code came
anyway: a consistent-looking, wrong BOM). A part derived only to change a
field was needed to get its own BOM group. **Decision:** the source states
constraints, an entry describes a buyable part (its fields plus those of the
entries covering it); an entry applies when its part is in the component's
composition chain, its value is the same magnitude and nothing it describes
contradicts the source; most specific first, ties are errors; messages say
why an entry did not apply (spec §5). Derived parts are again just names for
design decisions. Next step on the same mechanism: ranges and inequalities
(`C(22uF, voltage >= 16V)`).

**Q15. A BOM table the editor cannot see. [resolved]** `bom.csv` (Q13) had no
language server: no go to definition from a row to its part, rename only by
rewriting the file, holes reported on the command line, not where the data
is written. And it mixed what the user writes (footprints, codes) with what
the compiler derives (quantities, designators, empty rows to fill), so the
compiler rewrote a file the user edits. **Decision:** the input becomes
`bom.weft`, a weft file written only by hand (`use` + `bom { Part(value) {
field = ...; } }`, an entry without a value covers every value); the table
becomes an output, `weft bom`. `[bom] required` in Weft.toml lists the fields
every component needs: a warning while designing, an error for the export
(spec §5). Tables pasted from spreadsheets are given up for editor support.

## From examples/kicad_project_integration (manufacturing data)

**Q13. Manufacturing data in the source. [resolved, revised by Q15]** The DC-DC source started
with four parts that only set a footprint (`R0402`, `C0402`, `C0805`, `L4x4`),
and LCSC codes would have added more. **Decision:** the source is the circuit
plus its design decisions; the rest goes in `bom.csv`, one row per
(part, value), merged by the compiler, source wins (spec §5). A footprint that
is a design decision (`C0805` for DC bias) stays in the source.

**Q14. Stable identity of unnamed components. [resolved]** An unnamed instance was
`<module>/<Part>#<n>`: inserting one before others renumbers them, and
renaming a part (`R0402` -> `R`) changes every path, so every KiCad UUID
changes (seen when converting the DC-DC sheet). bom.csv is immune (it is per
group), but designators and the PCB link are not. Options: identify an
unnamed component by part + the nets it touches, falling back to the ordinal
for parallel twins; then a `weft.lock` (TODO.md) mapping identity ->
designator, so a new component takes the next free number and nothing moves.
**Decision:** identity = module path + prefix + the nets the component
touches (named as the module sees them), `[value]` and `#n` only for twins;
unnamed module instances add their arguments when repeated. `weft.lock` maps
identity -> designator: kept, appended, dropped, each change reported. UUIDs
follow the designator. Kept simple on purpose: no fuzzy re-matching, so a
renamed net renumbers what touches it (reported). Spec §10.

## From the stock library conversion (223 libraries, 22 808 symbols)

**Q1. Symbol names that are not identifiers.** 1 047 KiCad symbols start with
a digit (`74HC00`, `4011`). Today `kicad2weft` writes them as `_74HC00`, which
is ugly and surprising. Options:
- keep `_` (works, zero design cost);
- allow a string callee: `"74HC00"()`;
- namespaced access: `kicad::"74xx"::"74HC00"()` — see Q2.

**Q2. Namespaces. [resolved]** All `use`d definitions shared one global
namespace, so two libraries with the same symbol name (stock examples: `D` in
Device and Simulation_SPICE, `Fuse` in Device and Auxiliary_Items) could not be
used together. **Decision:** Rust-like (spec §0.1). Every file is a namespace;
`use kicad::Device;` gives `Device::R`; aliases, item lists and globs as in
Rust; glob clashes are errors only when the name is used. Still open: the 31
symbols renamed with a trailing `_` inside a library (`LM317_TO-220` vs
`LM317_TO_220`) — part of Q1, since exact string names would remove them.

## From examples/usb_c (USB-C + HD3SS3220)

See `design/examples/usb_c_ideal.weft` for the target syntax; numbers refer to it.

**Q3. Differential pairs and pin groups on parts (1, 2, 3, 6). [resolved]**
Half of the USB-C sheet was `_P/_N` bookkeeping: 12 single-ended connections,
an `Esd4` with four positional ports whose order was easy to get wrong.
**Decision:** interfaces as signal bundles (spec §6.0): `iface` declarations on
parts, interface-typed module ports, tuples, `~` signal by signal, chains run
once per signal with single nets shared, a direct net-to-bundle join is an
error (it would short the pair). Directions, roles and topologies stay in the
spec for later. `examples/usb_c/usb_c.weft` now uses all of it and still matches
the KiCad netlist.

**Q4. Mixed `~` and `--` in one chain (4).** `u.VCC33 ~ v3v3 -- C(100nF) -- gnd`
is natural but v0 treats `~` and `--` the same. Decide whether they should
differ at all (`~` = same net, `--` = series) or merge into one operator.

**Q5. Fan-out (5).** Two identical pull-ups from the same rail need two chains.
`v3v3 -- R0402(200k) -- (u.DIR, u.INT)` could mean "one part per target".
Risk: hides component count. Maybe not worth it.

**Q6. Implicit nets as module arguments (7).** In the v0 file, `VBUS` comes into
existence because it is first used as an argument of `Hd3ss3220Config(...)`.
That is legal (implicit net) but reads like a typo. Option: implicit nets only
inside chains, `net` required elsewhere.

**Q7. Automatic net names.** A net created inside a submodule gets the port
name of the innermost module (`Esd2Pairs#2.x_p`), while KiCad users expect
`J1_TX1_P`-style names. Options: prefer the pin name of the "biggest" component
on the net, or of a connector; let a part declare which of its pins name nets.

## From examples/kicad_project_integration (weft sheet in a KiCad root)

**Q8. Designator ranges per sheet.** `ref_base = 200` gives R201, C201… It works,
but two weft sheets with overlapping ranges are not detected. weft could read
the root and the other sheets' designators and refuse overlaps; with
`weft.lock` the designators are known without building, which makes the check
cheap.

**Q9. Reusing one weft sheet several times in KiCad.** If the root uses the
same file for two sheets, both get the same designators (KiCad stores one
reference per instance path, and weft writes the same one for all). Needs a
per-instance designator scheme.

**Q10. Sheet pins from interfaces. [resolved]** An interface port of the top
module becomes one hierarchical label per signal, named `<port>_<signal>`
(`host_tx_p`, `host_tx_n`).

## From earlier design rounds (spec 0.1–0.3)

**Q11. Three-terminal parts in chains** (`q: Npn(BC847)[c, e]`): the ugliest
part of the spec; not implemented.

**Q12. `pins` vs `pin`** keywords for unnamed and named pins are a v0
convenience from the importer; the spec's `pins NAME : Type;` form for chips
differs. Unify when chips (die/package) are implemented.
