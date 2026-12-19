---
name: weft-dev
description: Work on the weft repository itself — the crate layout, the Rust/Python/kicad-cli boundary, the IR JSON, weft.lock, Weft.toml, the global $WEFT_HOME directory, and the build and test workflow (cargo build, tests/run.sh, adding an example from a real schematic, grammar changes across parse.rs, the tree-sitter grammar and the spec). Use when changing the weft compiler, its embedded scripts, tests, examples or docs. Writing a schematic in the language instead is the `weft` skill.
---

# weft — the repository

weft: electrical schematics written as code (`.weft`), compiled to KiCad.
This page explains how the repository is organised and how to work in it.
Keep it up to date with every structural change.

All repository content (docs, comments, error messages, examples) is in English.

Writing a `.weft` schematic — the language, parts and pins, `weft check`
errors, `bom.weft` usage — is the `weft` skill, whose `references/language.md`
is the verified v0 reference. This page stops at the compiler and the repo.

## Idea

The source is the code. The generated KiCad schematic exists only to talk to
KiCad (ERC, PCB, use as a sheet inside a hand-drawn schematic): it is correct
but not meant to be read. Symbols on a grid, no wires, one label on every pin.

```
 .weft ──weft (Rust)──► IR JSON ──ir2sch.py──► .kicad_sch ──kicad-cli──► .net
   ▲                                                                       │
   │ use kicad::Lib / weft import (kicad2weft.py)                          ▼
 KiCad symbols (.kicad_sym, sym-lib-table, .kicad_sch)      netdiff.py (weft diff / weft test)
```

Two ways to use it:

- **weft is the schematic.** No Eeschema: `weft build` writes a standalone
  `.kicad_sch` for pcbnew, and weft owns the designators (`weft.lock`, keyed
  by what each component connects, so a change in the source does not
  shuffle the PCB).
- **weft inside a KiCad project** (`[sheets]` in Weft.toml). KiCad owns the
  project and its numbering; weft supplies blocks, like a package manager:
  each listed module is written, flattened, to its own file (ports as
  hierarchical labels, i.e. sheet pins), unannotated (`R?`), for KiCad to
  place and annotate. Symbol UUIDs follow the component's identity, so the
  PCB stays linked across builds; re-annotate after a change. `weft check`
  checks every sheet module, `[bom] required` included. See
  `examples/kicad_project_integration/`.

## Layout

| path | what |
|------|------|
| `weft/` | Rust crate (`lib.rs` + `main.rs`): the `weft` library and CLI binary |
| `weft/src/main.rs` | CLI: `new`, `build`, `check`, `bom`, `layout`, `ir`, `test`, `diff`, `import`, `lib`, `lsp` |
| `weft/src/diag.rs` | diagnostics: `Span`, `LineIndex`, `Loc`, `Error`, `Fix`, `Result` |
| `weft/src/ast.rs` | AST nodes (`Name`, `Path`, `Item`, `ModuleDef`, ...) and shared AST walkers (`Chain::walk`, `ModuleDef::for_each_call`, `for_each_node`) |
| `weft/src/lex.rs` | lexer: Rust's token rules (`rustc_lexer`) → token trees with exact byte spans, `is_ident`; never gives up, reports every error |
| `weft/src/parse.rs` | parser → `ast` with error recovery (`parse_partial` for a file being edited) |
| `weft/src/elab/` | elaboration split into `resolve.rs` (symbol table, composition, netclasses, part `swappable`), `nets.rs` (union-find + EM specs), `mod.rs` (module/chain flattening, pad-exact `near`), `layout.rs` (first-class layout directives, XNet discovery, `LayoutIr`), `identity.rs` (lock identities, designators), `erc.rs` (pin/voltage/domain/`swappable`/missing-hint checks), `ir.rs` (`serde` IR JSON) |
| `weft/src/compile.rs` | file loading, `use` resolution (incl. `use kicad::Lib`), top module choice |
| `weft/src/manifest.rs` | `Weft.toml`, project sym-lib-table |
| `weft/src/lock.rs` | `weft.lock`: designators kept stable across builds |
| `weft/src/bom.rs` | `bom.weft` (manufacturing data per part or (part, value), applied after elaboration) and the exported BOM table |
| `weft/src/home.rs` | global directory, embedded Python scripts, library conversion, `kicad-cli` |
| `weft/py/` | all KiCad I/O, in Python (standard library only), embedded in the binary with `include_str!` |
| `weft/py/sexpr.py` | KiCad S-expression parser/printer |
| `weft/py/symlib.py` | symbol resolution (`Lib:Sym`), `extends` flattening, pins |
| `weft/py/kicad2weft.py` | KiCad symbols → `part` definitions; writes `polarized`/`ends` for the symbols whose two pins are `A` and `K` |
| `weft/py/ir2sch.py` | IR → `.kicad_sch` (labels, hierarchical labels; `--sheet`: unannotated, UUIDs by identity); never overwrites a schematic weft did not generate |
| `weft/py/ir2layout.py` | IR `"layout"` → KiCad Custom DRC Rules (`.kicad_dru`) and `KiCadRoutingTools` floorplan/routing JSON (`--format dru\|krt`) |
| `weft/py/netlist.py` | reads a `kicadsexpr` netlist |
| `weft/py/netdiff.py` | netlist comparison up to designators and net names |
| `weft/src/lsp.rs` | `weft lsp`: language server protocol (diagnostics on unsaved buffers, requests) |
| `weft/src/ide/` | IDE intelligence split into `mod.rs` (types, snapshot lookup), `scan.rs` (comment/string/multi-line scanners), `resolve.rs` (AST name extraction & semantic resolution), `complete.rs` (completions), `hover.rs` (hover & go-to-definition) |
| `weft/src/nav.rs` | project-wide LSP features on `ide`'s names: references, checked rename (with weft.lock), signature help, symbols, inlay hints (designators, pin types, what each BOM entry matches) |
| `weft/src/fixes.rs` | LSP code actions: the text edits behind quick fixes (a `use` for an undefined name, `bom.weft` entries for groups lacking a required field), from `diag::Fix` data that the errors carry |
| `editors/` | editor support: tree-sitter grammar, Zed extension (see `editors/README.md`) |
| `examples/` | example projects; `examples/*/tests/` holds real KiCad schematics used as test references |
| `tests/run.sh` | integration tests, mutations, and `tests/test_py.py` Python unit tests (see below) |
| `design/` | full language design (draft: v0 implements a subset), notes |
| `.agents/skills/` | this skill, and the `weft` language skill |
| `tools/` | dev utilities: `rustlex.sh` (rustc token check), `tree-sitter.sh` (pinned CLI), `dump_pins.py` |

## Boundaries

- **Rust** (`weft/src`): everything about the language. It never reads or
  writes KiCad files.
- **Python** (`weft/py`): all KiCad I/O. It talks to Rust only through the IR
  JSON and command-line arguments. No third-party dependencies.
- **kicad-cli**: the only way we get a netlist from a schematic. We never
  write netlists ourselves, so tests really go through KiCad.

The binary embeds the Python scripts and writes them to
`$WEFT_HOME/py/<fingerprint>/` on first use. Changing a script requires
rebuilding `weft`.

## IR (version 0)

```json
{
  "version": 0, "top": "Root",
  "ports": ["V3V3", "GND"],
  "components": [
    {"ref": "R1", "path": "Hd3ss3220Config/R(gnd,u.ADDR)", "part": "R", "lib_id": "Device:R",
     "value": "4.7k", "footprint": "...", "fitted": true, "fields": {"datasheet": "..."},
     "symbol_pins": [["1", "", "Passive"], ["2", "", "Passive"]],
     "pins": {"1": "V1V8", "2": "_N4"}, "nc": []}
  ],
  "nets": [{"name": "V1V8", "nodes": [["R1", "1"], ["R2", "1"]]}]
}
```

- `pins`: connected pins only; `nc`: pins marked `nc`.
- `fitted` / `in_bom`: `fitted = false` (DNP) sets KiCad's `dnp yes` and `in_bom no`;
  `bom = false` (bare PCB copper features) sets `dnp no` and `in_bom no`.
- `ports`: nets that are ports of the top module → hierarchical labels.
- `path` is the component's identity (spec §10), the key of `weft.lock`;
  KiCad UUIDs are a hash of `ref` (same source and lock → byte-identical
  schematic, and the PCB link follows the locked designator); for a sheet
  (`[sheets]`, unannotated) a hash of `path`.
- `symbol_pins`: the pins the weft part declares; `ir2sch` checks them against
  the KiCad symbol and fails if they differ (stale conversion).

## Global directory

`$WEFT_HOME` (default `/tmp/weft`, provisional):

- `py/<fingerprint>/`: Python scripts extracted from the binary;
- `kicad/<Lib>.weft`: converted stock KiCad libraries. `use kicad::Device;`
  converts on first use; `weft lib sync` converts all of them (223 libraries,
  22 808 symbols, ~2 minutes, all load);
- `kicad/local/<content fingerprint>/<Lib>.weft`: project-local libraries
  (`[libs]` in Weft.toml or the project's `sym-lib-table`), keyed by the
  `.kicad_sym` content (an edit gets a new conversion, copies share one). This
  is how easyeda2kicad output works out of the box.
- converted libraries and `std/` files are read-only (go to definition opens
  them); `<Lib>.weft.stamp` holds the converter's fingerprint, and a library
  converted by another version of the converter is converted again on use.

## Weft.toml

See the doc comment in `weft/src/manifest.rs`. Keys: `[package]` name,
source, symbols, out, ref_base; `[sheets]` module = file; `[libs]`; `[bom]` file, required, out;
`[erc]` voltage_derating, layout_hints; `[[test]]` name, reference, source, names, strict_pins, footprints.

## weft.lock

Designators keyed by identity (spec §10, `weft/src/lock.rs`, identities in
`Elab::identities`): what a component connects inside its module, not where
it is written. `weft build` and `weft check` append new components and drop
removed ones, with a warning for each; `weft test` and `weft ir` only read it.
Commit it; delete it to renumber.

## bom.weft

Manufacturing data stays out of the circuit (spec §5, `weft/src/bom.rs`), in
a weft file the compiler loads after the main source (`compile.rs`,
`Loader::load_bom`) and never writes: `use` declarations and `bom { Part(value)
{ field = ...; } }` entries, resolved like any name, so the language server
works on it. After elaboration each component takes the entries that apply
to it (part in its composition chain, same value by magnitude, no field
contradicting the source; an entry inherits the fields of the entries that
cover it), most specific first; equally specific ones are an error. A component without a field
of `[bom] required` is a warning (`Design::bom_missing`), and an error for
`weft bom`, which writes the table (`--format jlcpcb`: JLCPCB columns).

## Language implemented (v0)

A subset of `design/spec.md`:

- namespaces (spec §0.1): every file is a namespace; `use kicad::Device;`
  (`Device::R`), `use kicad::Device as dev;`, `use kicad::Device::{R, C as Cap};`,
  `use kicad::Device::*;`, `use std::iface::DiffPair;`, `use a::b;` for
  `a/b.weft`; segments that are not identifiers are strings (`kicad::"74xx"`).
  Glob clashes are errors only when the clashing name is used.
- `part X = kicad "Lib:Sym" { pin NAME = NUM, ... : Dir; pins NUM, ... : Dir; alias A, B = "A/B";
  ends = (A, K); polarized = true; field = value; }` (`kicad2weft.py` unpacks unambiguous `/`
  multifunction pin segments into `alias` declarations and documents collisions in comments)
- `part Y = X { field = value; alias vsense = PA5 : In; dir PG : Od; dir VIN @ 2.5V..5.5V;
  domain VCCIO0 : uhsif; fitted = false; bom = false;
  iface tx : DiffPair = ("TX+", "TX-"); iface a[4] = (1, 2, 3, 4); }`
  (composition with a single base; it may add aliases, direction/voltage overrides, supply domains, and flat/array/nested interfaces, not physical pins)
- `interface I { sig; v3v3 "+3.3V" @ 3.3V; sig : Dir; dq[8] : Io; dqs[2] : DiffPair; }`: signal bundles, optional KiCad export net labels, rail operating voltages, arrays, and nested sub-interfaces (spec §6.0); directions are not checked yet
- `module M(port, bus[n], ck[2]: Iface, u: Part, const n, const r = 10k) [ends(a, b)] { ... }`: typed ports take a
  component or a bundle/array; `const` parameters pass compile-time scalar/integer values (with optional
  `= default`, usable in part/module values and integer expressions `+ - * / %`); `ends(a, b)` makes the
  module usable inline as a two-terminal inside `--` chains; interface/array ports of the top module
  become `<port>_<signal>` hierarchical labels
- statements: `net a, v3v3 "+3.3V", b[4];`, `net x[2] : Iface;`, `nc x.P, j.tx1, u.cb[0..4];`,
  `name = Call(...);`, `name[N] = Call(...);` (component/module arrays), `N * Module(...);`,
  vectorized module calls (passing `T[N]` or `[v0, v1, ...]` to a `T` / `const` port broadcasts
  the module across `N` instances), chains
- `bom { ... }` blocks: in `bom.weft` (project scope) and optionally in `.weft` source files
  (call-tree scoped: `bom.weft` > caller `.weft` > callee `.weft`, field-by-field)
- chains: `a -- R(1k) -- b ~ c;`, branches `[ ... ]`, repeat multipliers `23 * [C(100nF) -- gnd]`
  and `2 * L(10nH)`, `name: Part(...)`, tuples `(a, b[0..3])`, ends by name `a -- LED("Y")[A, K] -- b`
  (a polarised two-terminal must name them); a chain with bundles runs once per signal
- pins, projections & combinators: `u.NAME`, `u.3`, `u["D+"]`, `u.NAME.pins` (physical pad array),
  `arr.join` (ties all wires of a wire array onto one net), `u.ck.p` (field projection over interface/component
  arrays), `dq.chunks(8)[.., 0, 1, 4, 5]` (chunking + 2D inner selection), slices `dq[0..4]` / `dq[0..=3]`,
  multi-index gather `dq[0, 1, 4, 5]`; there is no `for` or `if` control flow in `.weft`
- part arguments: one positional (the value) and fields by name
- `bom.weft` and module `bom` blocks (spec §5): value + source-field head selectors (`C(100nF, voltage = 50V)`),
  footprints and other fields, `fitted = false` (DNP) and `bom = false` (PCB copper features);
  `[bom] required` fields, enforced by `weft bom`
- checks: unknown names, pins, signals; ambiguous glob imports; implicit net
  with one connection; chain ending on a component; component port type;
  interface/width mismatches; a single net joined directly to a bundle;
  module port declared twice; pin directions per net (spec §9: fighting
  outputs, `Nc` pins connected, inputs nothing drives)

Not yet: interface signal directions/roles/topologies, pinmux, requirements checked against the BOM,
`+` composition, electrical voltage/rating checks, 3+-pin parts in chains.

The embedded standard library lives in `weft/std/` (`std::iface`), included
with `include_str!` like the Python scripts.

## The language design is always open

`design/spec.md` and the v0 syntax are not frozen. When a real use case is not
covered, or is covered badly, the language is put back on the table instead of
working around it with a hack in the code or in the `.weft` source:

1. describe the concrete case (the circuit, what you wanted to write);
2. propose the language change with alternatives, and discuss it with the user
   before implementing it;
3. update `design/spec.md` and this page together with the code; questions
   still open go to the issue tracker.

Features that came about this way: component ports (`module M(u: Part, ...)`)
from the USB-C bench; `~?` and `.bonded` from STM32 packages without VBAT
(in the spec, §4.3, not implemented yet);
`kicad::"74xx"` from library names starting with a digit; namespaces from
real name clashes between stock libraries; signal bundles from the `_P/_N`
bookkeeping of the USB-C bench; the BOM file from footprint-only parts
(`R0402`, `C0402`) cluttering the DC-DC source.

## Working here

- **Build**: `cd weft && cargo build --release`. The build directory is
  cargo's (`cargo metadata` → `target_directory`).
- **Style**: `cargo fmt` (`weft/rustfmt.toml`) and `cargo clippy` without
  warnings; `tests/run.sh` checks both.
- **Tests**: `tests/run.sh` (add `--libs` after `weft lib sync` to check that
  every stock library loads). It compiles every project under `examples/`
  (`weft check`, or `weft build` for the `[sheets]` one), but only
  `examples/usb_c` has a `[[test]]` entry comparing its netlist with a real
  schematic (`examples/basic` has one commented out, the others none —
  `weft test` then prints "no [[test]]" and exits 0). `tests/run.sh` also
  applies source mutations that must produce a difference or an error. A
  passing test without negative mutations proves nothing: always add them.
- **New example from a real schematic**: put the schematic in
  `examples/<name>/tests/`, write the `.weft` (stock libraries via
  `use kicad::...`, project libraries via `[libs]`), add a `Weft.toml` with a
  `[[test]]` whose `reference` is that schematic, and some mutations in
  `tests/run.sh`.
- **Do not edit** reference schematics under `examples/*/tests/`: they are
  hand-drawn references provided by the user.
- **Build outputs** go to `$WEFT_HOME/target/<name>-<fingerprint>/`, never into
  the repository. Generated files that are committed: the sheets that a KiCad
  project includes (`[sheets]` in Weft.toml, e.g.
  `examples/kicad_project_integration/board/dcdc.kicad_sch`), which the KiCad
  project needs; `weft.lock`, which is project state (`tests/run.sh` checks
  both are up to date). The BOM table (`weft bom`) is an output like the others.
- **Grammar changes** touch three places: `parse.rs` (the reference), the
  tree-sitter grammar in `editors/tree-sitter-weft/` (regenerate with
  `tools/tree-sitter.sh generate`, commit, `editors/zed/update-grammar.sh`;
  see `editors/README.md`; `tests/run.sh` catches each missed step), and the
  spec.
- **Syntax**: every `.weft` file must stay tokenizable by `rustc`
  (`tools/rustlex.sh FILE`). The lexer uses rustc's own crate plus the
  literal checks rustc makes (`tests/lex/cases.txt` keeps them in agreement),
  because the same parser will later serve a
  `weft! { ... }` macro.
