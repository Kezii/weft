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

use crate::parse::Error;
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
    pub test: Vec<Test>,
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
        let mut h: u64 = 0xcbf29ce484222325;
        for b in abs.to_string_lossy().bytes() {
            h = (h ^ b as u64).wrapping_mul(0x100000001b3);
        }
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

    /// Local libraries: project sym-lib-table, then [libs] (which wins).
    pub fn libs(&self) -> Result<BTreeMap<String, PathBuf>, Error> {
        let mut libs = BTreeMap::new();
        let table = self.root.join("sym-lib-table");
        if table.exists() {
            let text = std::fs::read_to_string(&table).map_err(|e| Error::bare(format!("{}: {e}", table.display())))?;
            for (name, uri) in parse_sym_lib_table(&text) {
                let uri = uri.replace("${KIPRJMOD}", &self.root.display().to_string());
                libs.insert(name, PathBuf::from(uri));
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
        parse_sym_lib_table(&text)
            .into_iter()
            .map(|(n, uri)| (n, PathBuf::from(uri.replace("${KIPRJMOD}", &self.root.display().to_string()))))
            .collect()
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

/// Minimal reader for KiCad's sym-lib-table and fp-lib-table: (lib (name "X") ... (uri "Y") ...).
fn parse_sym_lib_table(text: &str) -> Vec<(String, String)> {
    fn field(chunk: &str, key: &str) -> Option<String> {
        let start = chunk.find(&format!("({key} \""))? + key.len() + 3;
        let end = chunk[start..].find('"')? + start;
        Some(chunk[start..end].to_string())
    }
    text.split("(lib ").skip(1).filter(|c| !c.contains("(disabled)")).filter_map(|c| Some((field(c, "name")?, field(c, "uri")?))).collect()
}
