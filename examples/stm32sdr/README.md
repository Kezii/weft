# stm32sdr

A complete board in weft: USB-C 3.x device port (HD3SS3220 mux, ESD),
CH32H417 MCU, STM32WL33 sub-GHz radio, 3.3 V LDO from VBUS.

```
Weft.toml        libraries, BOM settings
stm32sdr.weft    Board: power, MCU <-> radio wiring
usb_c.weft       UsbCPort: receptacle, ESD, mux, straps
mcu.weft         McuCore: supplies, crystal, unused pins
rf.weft          RadioCore: supplies, clock, RF ports, SWD
bom.weft         footprints and LCSC codes
weft.lock        designators
lib/             project-local symbols: easyeda2kicad, and the CDFER
                 JLCPCB symbols the board uses (trimmed copies)
```

```sh
weft build                  # the schematic, for pcbnew
weft bom --format jlcpcb    # JLCPCB assembly BOM
```

The chips are not drawn as blocks with one port per pin: `Board` creates the
MCU and the radio and hands each to its block (`McuCore(mcu, ...)`), then
wires the signals between them by pin name. Unused pins are listed with `nc`:
weft rejects a pin that is neither connected nor marked.

Not fitted: the SMA (RX path), the Tag-Connect pads (radio SWD), the two
test points (NRST) and the solder jumper (HD3SS3220 address strap). They are
marked `fitted = false` in `bom.weft`: DNP and excluded from the BOM in the
schematic, left out of the JLCPCB assembly BOM, and exempt from `LCSC` in
`[bom] required` (a footprint is still required: the pads are on the board).
