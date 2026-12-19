//! Weft.toml
//!
//! ```toml
//! [package]
//! name     = "usb_c"
//! source   = "usb_c.weft"            # default: main.weft
//! symbols  = ["../usb_c.kicad_sch"]  # extra symbol sources (.kicad_sym / .kicad_sch)
//! out      = "../board/usb_c.kicad_sch"  # default: <target>/<name>.kicad_sch (target is under $WEFT_HOME)
//! ref_base = 300                     # designators start at R301, C301, ...
//!
//! [sheets]                           # weft inside a KiCad project: modules written as sheets
//! Buck = "../board/buck.kicad_sch"   # for KiCad to place and annotate (no top built, see below)
//!
//! [libs]                             # project-local KiCad libraries: `use kicad::easyeda2kicad;`
//! easyeda2kicad = "lib/easyeda2kicad.kicad_sym"
//!
//! [bom]                              # manufacturing data; see bom.rs
//! file     = "bom.weft"              # default
//! required = ["footprint", "LCSC"]   # default ["footprint"]; `weft bom` fails without them
//! out      = "usb_c.bom.csv"         # `weft bom` output; default <target>/<name>.bom.csv
//!
//! [[test]]
//! name        = "matches-reference"
//! reference   = "../usb_c.kicad_sch" # .kicad_sch or .net
//! names       = false                # also compare net names
//! strict_pins = false                # R.1/R.2 are not interchangeable
//! footprints  = true
//! ```
//!
//! A KiCad project `sym-lib-table` next to Weft.toml is read too; `[libs]`
//! entries win over it.
//!
//! Two ways to use weft. Without `[sheets]`, weft is the schematic: `weft
//! build` writes the top module to `out`, for pcbnew, with designators kept in
//! weft.lock. With `[sheets]`, KiCad owns the project: each listed module is
//! written, flattened, to its file, with provisional designators, and KiCad
//! annotates it where it is placed. The top is then built only if `out` is set.
//!
//! The top module is the one called `Root`, in the source file: there is no
//! other way to pick it (`weft build --top MODULE` for a file built on its
//! own). A source file without `Root` does not compile.

use crate::diag::Error;
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub package: Package,
    #[serde(default)]
    pub libs: BTreeMap<String, String>,
    #[serde(default)]
    pub sheets: BTreeMap<String, String>,
    #[serde(default)]
    pub bom: Bom,
    #[serde(default)]
    pub erc: Erc,
    #[serde(default)]
    pub test: Vec<Test>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum HintLevel {
    Off,
    #[default]
    Warn,
    Error,
}

#[derive(Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub struct Erc {
    #[serde(default = "default_voltage_derating")]
    pub voltage_derating: f64,
    #[serde(default)]
    pub layout_hints: HintLevel,
}

impl Default for Erc {
    fn default() -> Self {
        Erc { voltage_derating: default_voltage_derating(), layout_hints: HintLevel::Warn }
    }
}

fn default_voltage_derating() -> f64 {
    1.0
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bom {
    #[serde(default = "default_bom")]
    pub file: String,
    #[serde(default = "default_required")]
    pub required: Vec<String>,
    pub out: Option<String>,
}

impl Default for Bom {
    fn default() -> Self {
        Bom { file: default_bom(), required: default_required(), out: None }
    }
}

fn default_bom() -> String {
    "bom.weft".into()
}

fn default_required() -> Vec<String> {
    vec!["footprint".into()]
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    #[serde(default = "default_source")]
    pub source: String,
    #[serde(default)]
    pub symbols: Vec<String>,
    pub out: Option<String>,
    #[serde(default)]
    pub ref_base: usize,
}

fn default_source() -> String {
    "main.weft".into()
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Test {
    pub name: String,
    pub reference: String,
    pub source: Option<String>,
    #[serde(default)]
    pub names: bool,
    #[serde(default)]
    pub strict_pins: bool,
    #[serde(default)]
    pub strict_lib: bool,
    #[serde(default = "yes")]
    pub footprints: bool,
}

pub struct Project {
    pub root: PathBuf,
    pub m: Manifest,
}

impl Project {
    /// Looks for Weft.toml in the current directory and its parents.
    pub fn find() -> Result<Project, Error> {
        Project::find_from(std::env::current_dir().map_err(|e| Error::bare(e.to_string()))?)
    }

    /// Looks for Weft.toml in `d` and its parents.
    pub fn find_from(mut d: PathBuf) -> Result<Project, Error> {
        let path = loop {
            if d.join("Weft.toml").exists() {
                break d.join("Weft.toml");
            }
            if !d.pop() {
                return Err(Error::bare("Weft.toml not found (here or in any parent directory)"));
            }
        };
        let text = std::fs::read_to_string(&path).map_err(|e| Error::bare(format!("{}: {e}", path.display())))?;
        let m: Manifest = toml::from_str(&text).map_err(|e| Error::bare(format!("{}: {e}", path.display())))?;
        if !(0.0 < m.erc.voltage_derating && m.erc.voltage_derating <= 1.0) {
            return Err(Error::bare(format!(
                "{}: `[erc] voltage_derating` must be in (0.0, 1.0], got {}",
                path.display(),
                m.erc.voltage_derating
            )));
        }
        let root = path.parent().map(Path::to_path_buf).unwrap_or_default();
        Ok(Project { root, m })
    }

    pub fn path(&self, p: &str) -> PathBuf {
        self.root.join(p)
    }

    /// Build outputs (IR, netlists, test schematics) live outside the project,
    /// in $WEFT_HOME/target/<name>-<fingerprint of the project path>.
    pub fn target(&self) -> PathBuf {
        let abs = self.root.canonicalize().unwrap_or_else(|_| self.root.clone());
        let h = crate::home::fnv(abs.to_string_lossy().bytes());
        crate::home::home().join("target").join(format!("{}-{:08x}", self.m.package.name, h as u32))
    }

    pub fn out(&self) -> PathBuf {
        match &self.m.package.out {
            Some(o) => self.path(o),
            None => self.target().join(format!("{}.kicad_sch", self.m.package.name)),
        }
    }

    /// `[sheets]`: (module, file).
    pub fn sheets(&self) -> Vec<(String, PathBuf)> {
        self.m.sheets.iter().map(|(m, f)| (m.clone(), self.path(f))).collect()
    }

    /// Whether `weft build` writes the top module: always without `[sheets]`,
    /// with them only if `out` asks for it.
    pub fn builds_top(&self) -> bool {
        self.m.sheets.is_empty() || self.m.package.out.is_some()
    }

    pub fn bom(&self) -> crate::bom::Config {
        crate::bom::Config { path: self.path(&self.m.bom.file), required: self.m.bom.required.clone() }
    }

    /// Where `weft bom` writes the table.
    pub fn bom_out(&self) -> PathBuf {
        match &self.m.bom.out {
            Some(o) => self.path(o),
            None => self.target().join(format!("{}.bom.csv", self.m.package.name)),
        }
    }

    fn resolve_table_uri(&self, uri: &str) -> PathBuf {
        let expanded = uri.replace("${KIPRJMOD}", &self.root.display().to_string());
        let p = PathBuf::from(expanded);
        if p.is_relative() { self.root.join(p) } else { p }
    }

    /// Local libraries: project sym-lib-table, then [libs] (which wins).
    pub fn libs(&self) -> Result<BTreeMap<String, PathBuf>, Error> {
        let mut libs = BTreeMap::new();
        let table = self.root.join("sym-lib-table");
        if table.exists() {
            let text = std::fs::read_to_string(&table).map_err(|e| Error::bare(format!("{}: {e}", table.display())))?;
            for (name, uri) in parse_sym_lib_table(&text) {
                libs.insert(name, self.resolve_table_uri(&uri));
            }
        }
        for (k, v) in &self.m.libs {
            libs.insert(k.clone(), self.path(v));
        }
        Ok(libs)
    }

    /// Footprint libraries of the project's fp-lib-table: (nickname, .pretty).
    pub fn fp_libs(&self) -> Vec<(String, PathBuf)> {
        let table = self.root.join("fp-lib-table");
        let Ok(text) = std::fs::read_to_string(&table) else { return Vec::new() };
        parse_sym_lib_table(&text).into_iter().map(|(n, uri)| (n, self.resolve_table_uri(&uri))).collect()
    }

    /// Symbol sources for schematic generation: [package].symbols plus local libraries.
    pub fn symbol_sources(&self) -> Result<Vec<String>, Error> {
        let mut v: Vec<String> = self.m.package.symbols.iter().map(|s| self.path(s).display().to_string()).collect();
        for (nick, path) in self.libs()? {
            v.push(format!("{nick}={}", path.display()));
        }
        Ok(v)
    }
}

enum Sexpr {
    Atom(String),
    List(Vec<Sexpr>),
}

impl Sexpr {
    fn as_atom(&self) -> Option<&str> {
        match self {
            Sexpr::Atom(s) => Some(s),
            Sexpr::List(_) => None,
        }
    }

    fn as_list(&self) -> Option<&[Sexpr]> {
        match self {
            Sexpr::List(v) => Some(v),
            Sexpr::Atom(_) => None,
        }
    }
}

/// Minimal S-expression parser for KiCad's `sym-lib-table` and `fp-lib-table`.
fn parse_sexpr(text: &str) -> Vec<Sexpr> {
    let mut stack: Vec<Vec<Sexpr>> = Vec::new();
    let mut cur: Vec<Sexpr> = Vec::new();
    let mut chars = text.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
        } else if ch == '(' {
            chars.next();
            stack.push(cur);
            cur = Vec::new();
        } else if ch == ')' {
            chars.next();
            if let Some(mut parent) = stack.pop() {
                parent.push(Sexpr::List(cur));
                cur = parent;
            }
        } else if ch == '"' {
            chars.next();
            let mut s = String::new();
            while let Some(c) = chars.next() {
                if c == '"' {
                    break;
                }
                if c == '\\'
                    && let Some(esc) = chars.next()
                {
                    match esc {
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        other => s.push(other),
                    }
                    continue;
                }
                s.push(c);
            }
            cur.push(Sexpr::Atom(s));
        } else {
            let mut s = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c == '(' || c == ')' || c == '"' {
                    break;
                }
                s.push(c);
                chars.next();
            }
            cur.push(Sexpr::Atom(s));
        }
    }
    while let Some(mut parent) = stack.pop() {
        parent.push(Sexpr::List(cur));
        cur = parent;
    }
    cur
}

/// Minimal reader for KiCad's sym-lib-table and fp-lib-table: (lib (name "X") ... (uri "Y") ...).
fn parse_sym_lib_table(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for top in parse_sexpr(text) {
        let Some(items) = top.as_list() else { continue };
        for child in items {
            let Some(lib) = child.as_list() else { continue };
            if lib.first().and_then(Sexpr::as_atom) != Some("lib") {
                continue;
            }
            let disabled = lib.iter().skip(1).any(|c| c.as_list().and_then(|l| l.first()).and_then(Sexpr::as_atom) == Some("disabled"));
            if disabled {
                continue;
            }
            let field = |key: &str| {
                lib.iter().skip(1).find_map(|c| {
                    let l = c.as_list()?;
                    (l.first()?.as_atom()? == key).then(|| l.get(1)?.as_atom().map(str::to_string))?
                })
            };
            if let (Some(name), Some(uri)) = (field("name"), field("uri")) {
                out.push((name, uri));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sym_lib_table_multiline_unquoted_and_disabled() {
        let table = r#"
(sym_lib_table
  (version 7)
  (lib (name "my_lib")(type "KiCad")(uri "${KIPRJMOD}/lib/my_lib.kicad_sym")(options "")(descr "contains (disabled) in descr"))
  (lib
    (name UnquotedLib)
    (type KiCad)
    (uri "lib/unquoted.kicad_sym")
  )
  (lib (name "off")(type "KiCad")(uri "lib/off.kicad_sym")(disabled))
)
"#;
        let got = parse_sym_lib_table(table);
        assert_eq!(
            got,
            vec![
                ("my_lib".to_string(), "${KIPRJMOD}/lib/my_lib.kicad_sym".to_string()),
                ("UnquotedLib".to_string(), "lib/unquoted.kicad_sym".to_string()),
            ]
        );
    }
}
