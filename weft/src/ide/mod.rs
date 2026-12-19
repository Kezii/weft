//! Completion, hover and go to definition, for the language server (`lsp.rs`
//! speaks the protocol, this module knows the language).
//!
//! Layout:
//! - `scan.rs`     — cursor/text scanners (comments, strings, multi-line calls, member chains)
//! - `resolve.rs`  — AST name extraction, local typing, and semantic resolution
//! - `complete.rs` — context-aware completion providers
//! - `hover.rs`    — hover markdown, BOM field lookup, and go-to-definition

mod complete;
mod hover;
mod resolve;
mod scan;

pub use complete::complete;
pub(crate) use hover::module_signature;
pub use hover::{Place, definition, hover};
pub(crate) use resolve::{
    Local, Occ, Role, Target, alias_decl, declaration, file_path, module_locals, module_names, name_at, names, parse, place, resolve,
};
pub(crate) use scan::{file_items, open_call_context};

use crate::compile::{self, Options};
use crate::elab::{self, Defs, Part, SourceFile};
use std::path::{Path, PathBuf};

pub(crate) use crate::lex::is_ident;

pub struct Ctx<'a> {
    /// Canonical path of the file.
    pub path: &'a Path,
    pub text: &'a str,
    /// Cursor: line (0-based) and column in characters.
    pub line: usize,
    pub col: usize,
    /// Project libraries and the editor's buffers.
    pub opts: &'a Options,
    /// The last text of this file that loaded, if any.
    pub last_good: Option<&'a str>,
    /// The project's main source, if any.
    pub main: Option<PathBuf>,
    /// Cached loaded project files from the current LSP generation, if fresh.
    pub loaded: Option<&'a [SourceFile]>,
    /// Cached elaborated designs from the current LSP generation, if fresh.
    pub designs: Option<&'a [elab::Design]>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum CKind {
    Keyword,
    Module,
    Part,
    Interface,
    Namespace,
    Net,
    Field,
    Pin,
    File,
    Footprint,
}

pub struct CItem {
    pub label: String,
    pub kind: CKind,
    pub detail: Option<String>,
    /// Text to insert instead of the label.
    pub insert: Option<String>,
    /// Replace from this column (characters) to the cursor, instead of the
    /// editor's idea of the current word (for `:` in footprints, `["D+"]`).
    pub replace_from: Option<usize>,
    /// Text the editor matches against what was typed in the replaced range.
    pub filter: Option<String>,
}

impl CItem {
    pub(crate) fn new(label: impl Into<String>, kind: CKind) -> Self {
        CItem { label: label.into(), kind, detail: None, insert: None, replace_from: None, filter: None }
    }
    pub(crate) fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }
    pub(crate) fn insert(mut self, t: impl Into<String>) -> Self {
        self.insert = Some(t.into());
        self
    }
    pub(crate) fn replace_from(mut self, c: usize) -> Self {
        self.replace_from = Some(c);
        self
    }
}

pub struct Completion {
    pub items: Vec<CItem>,
    /// The list was cut: the editor should ask again as the user types.
    pub incomplete: bool,
}

/// Footprints ("Lib:Name"), built once by the server.
pub type Footprints = Vec<String>;

/// Loads the file (reusing the cached project snapshot when `reuse_loaded` is
/// true and `ctx.path` is in it; otherwise blanking the cursor line or falling
/// back to `last_good`) and calls `f` with `(defs, files, fi)` where `fi` is
/// the index of `ctx.path`.
pub(crate) fn with_defs_at<R>(ctx: &Ctx, reuse_loaded: bool, f: impl FnOnce(&Defs, &[SourceFile], usize) -> R) -> Option<R> {
    if reuse_loaded
        && let Some(files) = ctx.loaded
        && let Some(fi) = (0..files.len()).find(|&i| file_path(files, i) == ctx.path)
        && let Ok(defs) = elab::collect(files)
    {
        return Some(f(&defs, files, fi));
    }
    let blank: String = ctx.text.lines().enumerate().map(|(i, l)| if i == ctx.line { "" } else { l }).collect::<Vec<_>>().join("\n");
    let mut texts = vec![blank];
    if let Some(g) = ctx.last_good {
        texts.push(g.to_string());
    }
    for t in texts {
        let mut overlay = ctx.opts.overlay.clone();
        overlay.insert(ctx.path.to_path_buf(), t);
        let opts = Options { libs: ctx.opts.libs.clone(), cache: ctx.opts.cache.clone(), overlay, ..Default::default() };
        let Ok(files) = compile::load(ctx.path, &opts) else { continue };
        let Ok(defs) = elab::collect(&files) else { continue };
        return Some(f(&defs, &files, 0));
    }
    None
}

/// Loads the file (cursor line blanked, else the last good text) and calls
/// `f` with the resolved definitions; file 0 is this file.
pub(crate) fn with_defs<R>(ctx: &Ctx, f: impl FnOnce(&Defs, &[SourceFile]) -> R) -> Option<R> {
    with_defs_at(ctx, false, |defs, files, _| f(defs, files))
}

/// Pins grouped by name: (label, numbers, direction).
pub(crate) fn pin_groups(p: &Part) -> Vec<(String, Vec<String>, String)> {
    let mut v: Vec<(String, Vec<String>, String)> = Vec::new();
    for pin in &p.pins {
        let label = pin.name.clone().unwrap_or_else(|| pin.number.clone());
        match v.iter_mut().find(|(l, ..)| *l == label) {
            Some(g) => g.1.push(pin.number.clone()),
            None => v.push((label, vec![pin.number.clone()], pin.dir.clone())),
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::nav;
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn tmp_project(files: &[(&str, &str)]) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!("weft_ide_test_{}_{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (name, body) in files {
            let p = dir.join(name);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).unwrap();
            }
            std::fs::write(&p, body).unwrap();
        }
        dir.canonicalize().unwrap()
    }

    #[test]
    fn as_alias_hover_goto_references_and_rename() {
        let dir = tmp_project(&[
            (
                "lib.weft",
                "part R = kicad \"Device:R\" {\n  pins 1, 2 : Passive;\n}\npart D = kicad \"Device:LED\" {\n  pin A = 2 : Passive;\n  pin K = 1 : Passive;\n  ends = (A, K);\n  polarized = true;\n}\n",
            ),
            ("main.weft", "use lib::R as Res;\nuse lib as L;\nmodule Root(a, b) {\n  a -- Res(10k) -- L::D(\"RED\")[A, K] -- b;\n}\n"),
        ]);
        let main = dir.join("main.weft");
        let text = std::fs::read_to_string(&main).unwrap();
        let mut overlay = HashMap::new();
        overlay.insert(main.clone(), text.clone());
        let opts = Options { overlay, ..Default::default() };
        let loaded = compile::load(&main, &opts).unwrap();
        let mk = |line, col| Ctx {
            path: &main,
            text: &text,
            line,
            col,
            opts: &opts,
            last_good: None,
            main: Some(main.clone()),
            loaded: Some(&loaded),
            designs: None,
        };

        // Hover & goto-definition on `as Res` (line 0, col 15) and `Res(10k)` (line 3, col 8)
        let h_alias = hover(&mk(0, 15)).expect("hover on `as Res`");
        assert!(h_alias.contains("Device:R"), "got: {h_alias}");
        let def_alias = definition(&mk(0, 15)).expect("goto on `as Res`");
        assert_eq!(def_alias.path, dir.join("lib.weft"));
        assert_eq!(def_alias.line, 0);

        // Hover on namespace alias `as L` (line 1, col 11)
        let h_ns = hover(&mk(1, 11)).expect("hover on `as L`");
        assert!(h_ns.contains("namespace `lib`"), "got: {h_ns}");

        // Hover on pin inside call ends `[A, K]` (line 3, col 31 -> `A`)
        let h_end = hover(&mk(3, 31)).expect("hover on call end `A`");
        assert!(h_end.contains("pin 2 of `D`"), "got: {h_end}");

        // References & rename of `Res` stays local to main.weft (both `as Res` and `Res(10k)`)
        let refs = nav::references(&mk(3, 8), true).expect("refs on Res");
        assert_eq!(refs.spans.len(), 2);
        assert!(refs.spans.iter().all(|s| s.path == main));
        let edits = nav::rename(&mk(3, 8), "Resistor").expect("rename alias Res");
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].0, main);

        // References & rename of namespace alias `L`
        let ns_refs = nav::references(&mk(1, 11), true).expect("refs on L");
        assert_eq!(ns_refs.spans.len(), 2);
        let ns_edits = nav::rename(&mk(1, 11), "Parts").expect("rename namespace alias L");
        assert_eq!(ns_edits.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_value_ident_is_not_local_net_and_bad_use_does_not_brick_ide() {
        let dir = tmp_project(&[
            ("lib.weft", "part LED = kicad \"Device:LED\" {\n  pins 1, 2 : Passive;\n}\n"),
            ("main.weft", "use lib::{LED, Typo};\nmodule Root(a, b) {\n  a -- LED(RED) -- b;\n}\n"),
        ]);
        let main = dir.join("main.weft");
        let text = std::fs::read_to_string(&main).unwrap();
        let mut overlay = HashMap::new();
        overlay.insert(main.clone(), text.clone());
        let opts = Options { overlay, ..Default::default() };
        let loaded = compile::load(&main, &opts).unwrap();
        let mk = |line, col| Ctx {
            path: &main,
            text: &text,
            line,
            col,
            opts: &opts,
            last_good: None,
            main: Some(main.clone()),
            loaded: Some(&loaded),
            designs: None,
        };
        // Even with `Typo` in `use lib::{LED, Typo};`, hover on `LED` still works
        assert!(hover(&mk(2, 8)).is_some_and(|h| h.contains("Device:LED")));
        // Bare identifier `RED` inside `LED(RED)` must NOT hover as a net
        assert!(hover(&mk(2, 12)).is_none(), "part value arg must not be treated as a net");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn vectorial_projections_comp_arrays_and_pins_ide() {
        let src = concat!(
            "part R = kicad \"Device:R\" { prefix = \"R\"; pins 1, 2 : Passive; }\n",
            "interface DiffPair { p; n; }\n",
            "interface Lane { dqs[2]: DiffPair; }\n",
            "part Tx = kicad \"Lib:Tx\" {\n",
            "  prefix = \"U\";\n",
            "  pin VCC = 1, 2, 3 : PowerIn;\n",
            "  pins 4, 5, 6, 7 : Io;\n",
            "  iface lane: Lane = (dqs = ((4, 5), (6, 7)));\n",
            "}\n",
            "module Sub(a, b, const r = 10k) { a -- R(r) -- b; }\n",
            "module Root(VCC, A[2], B[2]) {\n",
            "  u = Tx();\n",
            "  u.VCC ~ VCC;\n",
            "  u.VCC.pins -- R(1k) -- VCC;\n",
            "  u.lane.dqs.p -- R(100) -- u.lane.dqs.n;\n",
            "  r_arr[2] = R(33R);\n",
            "  r_arr.1 ~ A;\n",
            "  r_arr.2.join ~ VCC;\n",
            "  Sub(A, B);\n",
            "}\n",
        );
        let dir = tmp_project(&[("main.weft", src)]);
        let main = dir.join("main.weft");
        let text = std::fs::read_to_string(&main).unwrap();
        let mut overlay = HashMap::new();
        overlay.insert(main.clone(), text.clone());
        let opts = Options { overlay, ..Default::default() };
        let loaded = compile::load(&main, &opts).unwrap();
        let mk = |line, col| Ctx {
            path: &main,
            text: &text,
            line,
            col,
            opts: &opts,
            last_good: None,
            main: Some(main.clone()),
            loaded: Some(&loaded),
            designs: None,
        };

        // Hover on `const r = 10k` (line 9, col 23) and on `.pins` (line 13, col 9)
        let h_const = hover(&mk(9, 23)).expect("hover on const r");
        assert!(h_const.contains("`const` parameter (default `10k`)"), "got: {h_const}");
        let h_pins = hover(&mk(13, 9)).expect("hover on .pins");
        assert!(h_pins.contains("3 physical pad(s)"), "got: {h_pins}");

        // Hover on projected `u.lane.dqs.p` (line 14, col 13) -> signal of DiffPair
        let h_proj = hover(&mk(14, 13)).expect("hover on projected u.lane.dqs.p");
        assert!(h_proj.contains("signal of DiffPair"), "got: {h_proj}");

        // Hover on component array `r_arr` (line 16, col 3) and `.join` (line 17, col 11)
        let h_carr = hover(&mk(16, 3)).expect("hover on r_arr");
        assert!(h_carr.contains("array of 2×"), "got: {h_carr}");
        let h_join = hover(&mk(17, 11)).expect("hover on .join");
        assert!(h_join.contains("ties all wires"), "got: {h_join}");

        // References & rename of component array `r_arr` (3 occurrences: decl + 2 uses)
        let refs = nav::references(&mk(16, 3), true).expect("refs on r_arr");
        assert_eq!(refs.spans.len(), 3, "got: {:?}", refs.spans);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alias_completion_hover_definition_and_rename() {
        let src = concat!(
            "part Base = kicad \"Lib:Base\" {\n",
            "  prefix = \"U\";\n",
            "  pin \"PA5/ADC5\" = 1 : Unspecified;\n",
            "  alias PA5, ADC5 = \"PA5/ADC5\";\n",
            "}\n",
            "part Mcu = Base {\n",
            "  alias vsense = PA5 : In;\n",
            "}\n",
            "module Root(SIG) {\n",
            "  u = Mcu();\n",
            "  u.vsense ~ SIG;\n",
            "}\n",
        );
        let dir = tmp_project(&[("main.weft", src)]);
        let main = dir.join("main.weft");
        let text = std::fs::read_to_string(&main).unwrap();
        let mut overlay = HashMap::new();
        overlay.insert(main.clone(), text.clone());
        let opts = Options { overlay, ..Default::default() };
        let loaded = compile::load(&main, &opts).unwrap();
        let mk = |line, col| Ctx {
            path: &main,
            text: &text,
            line,
            col,
            opts: &opts,
            last_good: None,
            main: Some(main.clone()),
            loaded: Some(&loaded),
            designs: None,
        };

        // Hover on `u.vsense` (line 10, col 5) shows alias target & overridden direction `In`
        let h = hover(&mk(10, 5)).expect("hover on u.vsense");
        assert!(h.contains("alias of `PA5/ADC5`") && h.contains("*In*"), "got: {h}");

        // Go-to-definition on `u.vsense` jumps to `alias vsense = PA5 : In;` (line 6)
        let def_loc = definition(&mk(10, 5)).expect("definition on u.vsense");
        assert_eq!(def_loc.line, 6);

        // Checked rename of user alias `vsense` -> `vbus_adc` updates both declaration and `u.vsense`
        let edits = nav::rename(&mk(10, 5), "vbus_adc").expect("rename vsense");
        let [(p, nav::FileEdit::Spans(spans, _))] = edits.as_slice() else { panic!("unexpected rename edits") };
        assert_eq!((p, spans.len()), (&main, 2));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
