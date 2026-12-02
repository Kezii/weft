# Open questions

Language questions raised by real use cases. Each one needs a decision with
the user before it is implemented (see "The language design is always open"
in ARCHITECTURE.md). Resolved questions are removed: the decision goes in the
spec, the discussion stays in the git history.

## From the stock library conversion (223 libraries, 22 808 symbols)

**Q1. Symbol names that are not identifiers.** 1 047 KiCad symbols start with
a digit (`74HC00`, `4011`). Today `kicad2weft` writes them as `_74HC00`, which
is ugly and surprising. Options:
- keep `_` (works, zero design cost);
- allow a string callee: `"74HC00"()`;
- namespaced access: `kicad::"74xx"::"74HC00"()`.

Exact string names would also remove the 31 symbols renamed with a trailing
`_` inside a library (`LM317_TO-220` vs `LM317_TO_220`).

## From examples/usb_c (USB-C + HD3SS3220)

See `design/examples/usb_c_ideal.weft` for the target syntax; numbers refer to it.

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

## From earlier design rounds (spec 0.1–0.3)

**Q11. Three-terminal parts in chains** (`q: Npn(BC847)[c, e]`): the ugliest
part of the spec; not implemented.

**Q12. `pins` vs `pin`** keywords for unnamed and named pins are a v0
convenience from the importer; the spec's `pins NAME : Type;` form for chips
differs. Unify when chips (die/package) are implemented.
