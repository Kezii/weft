# weft v0 — language reference

Verified against `weft/src/parse.rs` (the grammar) and `weft/src/elab.rs`
(semantics), plus runs of the compiler. When this disagrees with
`design/spec.md`, this file describes what compiles today.

## Grammar

```text
file    := item*
item    := use | part | interface | module | bom
use     := "use" seg ("::" seg)* ("::" "*" | "::" "{" name ("," name)* "}")? ("as" IDENT)? ";"
           // name := seg ("as" IDENT)?     seg := IDENT | STRING
part    := "part" IDENT "=" ("kicad" STRING | path) "{" pbody* "}"
pbody   := "pin" PTOK "=" PTOK ("," PTOK)* ":" Dir ";"     // PTOK: ident, number or string
         | "pins" PTOK ("," PTOK)* ":" Dir ";"
         | "alias" PTOK ("," PTOK)* "=" PTOK (":" Dir)? ";"
         | "dir" PTOK ("," PTOK)* ":" Dir ";"
         | "iface" IDENT ("[" expr "]")? (":" path)? "=" igroup ";"
         | "ends" "=" "(" PTOK "," PTOK ")" ";"              // forward direction
         | ("polarized" | "fitted" | "bom") "=" ("true" | "false") ";"
         | IDENT "=" value ";"                              // a field
igroup  := "(" ((PTOK | igroup) ,* | starget "=" (PTOK | igroup) ,*) ")"
starget := IDENT ("." IDENT | "[" expr "]")*
interface := "interface" IDENT "{" (IDENT ("[" expr "]")? (":" (Dir | path))? ";")* "}"
module  := "module" IDENT "(" (port ",")* ")" "{" stmt* "}"
port    := "const" IDENT ("=" scalar)?
         | IDENT ("[" expr "]")? (":" path ("[" expr "]")?)?
stmt    := "net" (IDENT ("[" expr "]")? STRING?) ,+ (":" path ("[" expr "]")?)? ";"
         | "nc" node ("," node)* ";"
         | IDENT ("[" expr "]")? "=" call ";"               // instance or component/module array
         | chain ";"
chain   := elem (("--" | "~") elem)*
elem    := atom "*" elem | "[" chain "]" | "(" node ("," node)+ ")"
         | IDENT ":" call ends? | call ends? | node
ends    := "[" PTOK "," PTOK "]"                   // the two ends, the left one first
call    := path "(" (value | IDENT "=" value) ,* ")"
value   := STRING | NUMBER | "[" value ,+ "]" | expr | node | "(" node ("," node)+ ")"
node    := IDENT ("." "chunks" "(" expr ")" | "." (IDENT | INT) | "[" STRING "]" | "[" ("..," )? slice ("," slice)* "]")*
slice   := expr ((".." | "..=") expr)?
expr    := expr ("+" | "-" | "*" | "/" | "%") expr | "-" expr | atom
atom    := INT | IDENT | "(" expr ")"
```

`bom { Part(value)? { field = value; ...; fitted = true|false; bom = true|false; } ... }` is accepted
both in the dedicated BOM file (`bom.weft`, which holds only `use` and `bom`) and inside `.weft`
source files (scoped to components instantiated by modules in that file and its callees; outer
`bom.weft` > caller `.weft` > callee `.weft` overrides field by field).
Fields are text; `fitted` (`fitted = false`: DNP, `dnp yes` + `in_bom no`) and `bom` (`bom = false`:
bare PCB copper features, `dnp no` + `in_bom no`, omitted from BOM exports) are booleans; both
exempt from `[bom] required` except `footprint`.
A standalone call used as a statement (`Sub(a, b);`) is a chain of one element.

## Items

### use / namespaces
Every file is a namespace. `kicad::<Lib>` (converted KiCad library, project-local or stock),
`std::iface` (embedded), `a::b` → `a/b.weft` next to the main file.
Lookup: own definitions, then names imported by name, then globs. Two globs providing
the same name are an error only when that name is used (qualify or import explicitly).
`Ns::X` needs `Ns` imported; paths longer than `Ns::X` are not allowed in expressions.

### part
- `part X = kicad "Lib:Sym" { ... }` — normally generated into the library files
  (prefix, value, pins with types). Hand-written only for tests/small fakes
  (see `tests/unconnected.weft`).
- `part Y = X { field = v; alias ...; dir ...; iface ...; }` — refinement of **one** base. May
  set/add fields, declare `alias` names (with optional `: Dir`), override existing pin directions
  with `dir P1, P2 : Dir;`, set `fitted`/`bom` defaults, and add `iface` groupings.
  (`kicad2weft` automatically unpacks unambiguous `/`-separated multifunction pin names into
  `alias` lines in converted libraries, documenting collisions in comments.) **Cannot add physical
  pins** ("a composition cannot add pins") and **`A + B` is not implemented**.
- Fields are free-form text (`prefix`, `value`, `footprint`, `datasheet`, any name).
  A refinement may introduce a new field; instances can then set it by name.
- `ends = (A, K)`: the two ends of a two-terminal, in its **forward direction**
  (a diode: anode to cathode). Default: the order the pins are declared in. The
  converter writes it for the symbols whose two pins are `A` and `K`.
- `polarized = true`: this two-terminal may not go in a chain without naming its
  ends there (no guessing at a polarity). Needs `ends`.
- Dir (pin type): `In Out Io Od Oe Tri Passive PowerIn PowerOut Nc Free Unspecified`.
- `iface name[N]? (: Iface)? = (...)`: untyped wire array (`iface a[4] = (2, 1, 4, 3);`),
  flat or nested interface (`iface tx : DiffPair = ("TX+", "TX-");`), or array of interfaces
  (`iface ck[2] : DiffPair = ((p = J1, n = J2), (p = J15, n = P12));`). Named targets may
  index or dot into sub-signals (`dqs[0].p = A1`, `dq = (1, 2, 3, 4)`).
  Use as `u.name`, `u.name.signal`, `u.name[i]`, `u.name[a..b]`, `u.name[a..=b]`, or gather `u.name[0, 1, 4, 5]`.
- `u.PIN.pins`: exposes all physical pads of `u.PIN` (even when `pin VCC = 1, 2, 3 : PowerIn;` joins
  them under `u.VCC`) as a wire array `net[N]`, for per-pad decoupling (`u.VCC.pins -- C(100nF) -- gnd;`
  or `(u.VDD33.pins, u.VDDIO.pins) -- C(100nF) -- gnd;`).
- `.join` on a wire array (`led.VDD.join`, `u.dm.join`) unions all wires of the array onto a single net
  so it can connect directly to a scalar rail (`v3v3 ~ led.VDD.join;`).
- `.chunks(K)` reshapes a length-`N` array (`N % K == 0`) into a 2D array `[N/K][K]`; `[.., ...]` slices
  the inner dimension across every outer element (`fpga_dq.chunks(8)[.., 0, 1, 4, 5]`).
- Field projection across interface/component arrays: `u.ck.p -- R(100) -- u.ck.n;` projects `.p` and
  `.n` across `DiffPair[N]` to `net[N]`.

### interface
A named ordered group of signals, signal arrays, and nested sub-interfaces:
`interface Lane { dq[8]: Io; dqs[2]: DiffPair; }`. Circular nesting is rejected.
Directions are documentation only (not checked). `std::iface` provides `DiffPair, I2c(scl,sda),
Uart(tx,rx), Spi(sck,mosi,miso,cs), Swd(swdio,swclk), Usb2(dp,dm)`.

### module
`module M(a, bus[8], ck[2]: DiffPair, u: Part, const r_top, const r_bot = 10k) { ... }`.
Untyped port = net (`port[N]` = wire array, where `N` may depend on `const` parameters of the same
module, e.g. `module Pull(lines[n], vcc, const n)`). `u: Part` = a component.
`x: Iface` or `x[N]: Iface` (also `x: Iface[N]`) = bundle / array of bundles.
`const name (= default)?` = compile-time scalar/integer value parameter (usable as a part/module
value argument or in integer arithmetic `+ - * / %`).
The top module is the one called `Root`, in the source file only (`Root` cannot require `const`
parameters without defaults): its ports become hierarchical labels (`<port>_<signal>`, e.g.
`dq_0`, `ck_0_p`). A module no entry point reaches is dead code: warned, with the line of its definition.

Instantiation: `M(a, b)` or `inst = M(port = a, ...)`; positional or by port name, every port
must be connected exactly once. A module instantiated several times is fine; its components
are reported once in diagnostics. Modules cannot appear inside a chain.

## Statements and chains

| form | meaning |
|---|---|
| `net a, b "+B";` | declare nets (optional string sets the emitted KiCad net label) |
| `net x : Iface;` | local bundle (one net per signal; reach one as `x.sig`) |
| `nc u.P, j.tx1, u.cb[0..4];` | mark pins, part interfaces, sub-signals, or slices not connected |
| `u = Part(args);` | named instance |
| `a ~ b ~ c;` | nodes on the same net |
| `a -- R(1k) -- b;` | parts in series; consecutive parts get an anonymous net (`_N1`) |
| `a -- [C(1pF) -- GND] -- b;` | branch from the current node |
| `a -- 23 * [C(100nF) -- GND];` | repeat shunt branch `N` times (`0 <= N <= 4096`) |
| `a -- 2 * L(10nH) -- b;` | repeat two-terminal part `N` times in series (`1 <= N <= 4096`) |
| `4 * Sub(a, b);` | repeat standalone module call `N` times (`0 <= N <= 4096`) |
| `Sub(ck_arr, [v0, v1, v2]);` | vectorized module call: rank `+1` args broadcast `Sub` across `N` instances |
| `led[3] = Ws2816a();` | component/module array (`led.DI`, `led.VDD.join`, `led[0..2].DO`, `nc led[2].DO`) |
| `a -- x: R(1k) -- b;` | named part inside a chain (`x.1` etc. usable afterwards) |
| `a -- LED("Y")[A, K] -- b;` | a two-terminal with its ends named: `A` on the left, `K` on the right |
| `(u1.tx, u1.rx) ~ (u2.rx, u2.tx);` | tuple of nets / sub-bundles splatted in leaf order (e.g. UART TX/RX crossover) |

- Elements of `~`/`--` are nodes: net, port, `u.PIN`, `u.3`, `u["D+"]`, single signal
  `u.i2c.scl`, bundle `u.i2c`.
- The ends of a two-terminal in a chain: `[p, q]` names them (pin names or numbers, like
  `u.A` and `u.1`); without it the part's `ends` decide, else the pin order — and a
  `polarized` part (every `A`/`K` diode, `Device:LED` included) is an error there:
  "`LED` is polarised: name its ends, `LED[A, K]`".
- `--`/`~` legality: `--` needs a part on one side (branches count as either); `~` rejects parts.
  Chains cannot end on a part. Parts in a chain must be 2-pin (`Q_NPN` → "has 3 pins: a chain needs a
  two-terminal part"): instantiate others by name and wire pins with `~`.
- Bundles: a chain containing bundles runs once per signal; parts are instantiated per copy,
  single nets are shared. Mixed interfaces or widths in one chain = error. A single net directly
  joined to a bundle = error.
- Net naming: a declared net / port name (prefixed by instance path in submodules), else a pin of
  a named component (`j.CC1`, `j.tx1_p`), else `_N<k>`.

## Part arguments

`Part(positional?, name = value, ...)`: the positional is the **value** (second positional is an
error). `name` must be a field of the part, or one of `value, footprint, datasheet, ref, fitted,
bom, tol, voltage, current, power` (`fitted` and `bom` take booleans `true`/`false`).
`ref = "R5"` forces a designator. Values are not typed or unit-checked: `R(4.7k)`, `C(100nF)`,
`Crystal(25MHz)`, `LED("GREEN")`, `C0805(1uF)` all just store text (compared by
magnitude only when matching BOM entries).

## Checks (all in `weft check`/`build`)

Errors:
- unknown name / pin / signal / field; ambiguous glob import; unknown direction;
- net with one connection (implicit nets only); chain ending on a part; bad `--`/`~` use;
- component-port type mismatch; interface type or width mismatch; single net joined to a bundle;
- module port connected twice or missing; module port declared twice;
- **unconnected pin** (must be connected or `nc`; `Nc`/`Free` pins exempt; same-name pins once);
- pin-direction rules per net: two push-pull outputs (`Out`, `PowerOut`), or one against an
  open-drain/emitter (`Od`, `Oe`); a pin typed `Nc` that is connected; a net with only inputs
  (`In`, `PowerIn`) that does not reach a port of the top module. `Unspecified`/`Free` unchecked.
- bom.weft: unknown name, not a part, `value` as a field, two equally specific entries.

Warnings: component missing a `[bom] required` field (an unfitted one, `fitted = false`, only
needs `footprint`); BOM entry applying to nothing; `weft.lock`
additions/removals (designator changes).

If a check is wrong for a real design, do not hack the netlist: fix the symbol's pin type via a
local library, or report it (the language is meant to evolve: `.agents/skills/weft-dev/SKILL.md`,
"The language design is always open").

## Designators

`weft.lock` maps `<designator> <identity>`; identity = what the component connects inside its
module (not source position), so reordering source keeps designators. Rewiring, renaming a touched
net/port, or renaming a module instance changes it (each reported as a warning). Delete the file
to renumber. `[package] ref_base` offsets numbering. `[sheets]` mode: unannotated, KiCad numbers.

## Weft.toml

```toml
[package]
name = "board"
source = "board.weft"                    # default main.weft (the top module is `Root`)
out = "../x.kicad_sch"                   # default under $WEFT_HOME/target
ref_base = 300
[libs]                                   # project-local KiCad symbol libraries
easyeda2kicad = "lib/easyeda2kicad.kicad_sym"
[sheets]                                 # weft inside a KiCad project
Buck = "../board/dcdc.kicad_sch"
[bom]
file = "bom.weft"
required = ["footprint", "LCSC"]
out = "x.bom.csv"
[[test]]                                 # `weft test`
name = "matches-reference"
reference = "ref.kicad_sch"
```
(Unknown keys are rejected.)

## CLI

```
weft new NAME | build [FILE -o OUT [-s SYM]... [--top M]] | check [FILE] | ir [FILE]
weft bom [-o OUT.csv] [--format generic|jlcpcb]      # error if a required field is missing
weft test | diff A B [--names] [--strict-pins] [--strict-lib] [--no-footprint]
weft import SCH.kicad_sch | LIB:SYM... [-s LIB.kicad_sym] [-o FILE.weft]
weft lib sync [LIB...] | lib path | lsp
```
`$WEFT_HOME` (default `/tmp/weft`, provisional) holds converted libraries (`kicad/`), extracted
scripts and build outputs (`target/<name>-<fingerprint>/`).

## Not implemented (in the draft spec only)

`A + B` composition, field types / `?` optional / ranges / tolerances, `||` parallel,
modules or 3+-pin parts in chains, `for`/`if` control flow (use vectorial combinators and module broadcasting instead), `pub`, `net N "name" : power(..)`, `die/package`,
`periph` / pinmux / `@` maps, `~?` and `.bonded`, interface roles/topologies/`require`,
voltage and rating checks, `board { }`, `weft!` Rust macro, per-instance DNP (variants). If a design needs one
of these, say so and propose the language change instead of working around it.
