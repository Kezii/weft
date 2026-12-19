//! Elaborated design and IR (version 0) JSON serialization.

use crate::ast::VRange;
use crate::diag::{Error, Loc};
use crate::elab::resolve::DefId;
use serde::Serialize;
use serde::ser::SerializeMap;
use std::collections::BTreeMap;

/// The elaborated circuit, before serialization: the BOM step fills in
/// fields here before the IR is written.
pub struct Design {
    pub top: String,
    pub ports: Vec<String>,
    pub comps: Vec<OutComp>,
    pub nets: Vec<(String, Vec<(String, String)>)>,
    /// Resolved rail operating voltages by final net name (for post-BOM rating ERC & hover).
    pub net_voltages: BTreeMap<String, VRange>,
    /// Physical, EM, timing, placement, and autorouter swap constraints.
    pub layout: crate::elab::layout::LayoutIr,
    /// The new weft.lock: (designator, identity).
    pub lock: Vec<(String, String)>,
    /// Designators added or removed with respect to the old lock.
    pub lock_notes: Vec<String>,
    /// Problems that do not stop the build (BOM).
    pub warnings: Vec<Error>,
    /// Components without a field `[bom] required` asks for: warnings, errors
    /// when the BOM is exported.
    pub bom_missing: Vec<Error>,
    /// What each BOM entry matches: (the end of its head, designators).
    pub bom_hits: Vec<(Loc, Vec<String>)>,
}

pub struct OutComp {
    pub ref_: String,
    /// Reference designator prefix (`"R"`, `"C"`, `"U"`, ...).
    pub prefix: String,
    pub path: String,
    /// The weft part name (`R0402`, `R`).
    pub part: String,
    /// The part's definition.
    pub part_id: DefId,
    /// Its composition chain, root first (`Device::C`, `dcdc::C0805`): a BOM
    /// entry for any of them can apply.
    pub lineage: Vec<DefId>,
    /// Fields filled in from the BOM file.
    pub bom_fields: Vec<String>,
    /// `fitted = false` in source or BOM: not assembled (DNP), exempt from
    /// `[bom] required` except `footprint`, kept out of the JLCPCB BOM.
    pub fitted: bool,
    /// `bom = false` in source or BOM: excluded from BOM tables and exempt
    /// from `[bom] required` except `footprint` (bare PCB copper features).
    pub in_bom: bool,
    /// Explicit `fitted` set on the part definition or part call in `.weft`.
    pub source_fitted: Option<bool>,
    /// Explicit `bom` set on the part definition or part call in `.weft`.
    pub source_in_bom: Option<bool>,
    /// Explicitly exempted from missing-`near` warnings (`near = false`).
    pub near_exempt: bool,
    /// Instantiated adjacent to a `.pins` physical pad expansion.
    pub from_pins: bool,
    /// Outer-to-inner `.weft` source file indices along the module call stack
    /// that instantiated this component (for hierarchical `bom { ... }` blocks).
    pub file_chain: Vec<usize>,
    pub lib_id: String,
    /// Non-empty fields set in the source, `value` and `footprint` included;
    /// then the BOM file's.
    pub fields: Vec<(String, String)>,
    /// (number, name, direction)
    pub symbol_pins: Vec<(String, String, String)>,
    /// (pin number, net name), connected pins only.
    pub pins: Vec<(String, String)>,
    pub nc: Vec<String>,
    /// Start location of the call that created this component.
    pub loc: Loc,
    /// The closing `)` of the call that created it (not in the IR): for the
    /// language server.
    pub end: Loc,
}

impl OutComp {
    pub fn field(&self, k: &str) -> Option<&str> {
        self.fields.iter().find(|(f, _)| f == k).map(|(_, v)| v.as_str())
    }

    pub fn set_field(&mut self, k: &str, v: &str) {
        match self.fields.iter_mut().find(|(f, _)| f == k) {
            Some(slot) => slot.1 = v.to_string(),
            None => self.fields.push((k.to_string(), v.to_string())),
        }
    }
}

struct Pairs<'a>(&'a [(String, String)]);

impl Serialize for Pairs<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (k, v) in self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

struct ExtraFields<'a>(&'a [(String, String)]);

impl Serialize for ExtraFields<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let count = self.0.iter().filter(|(k, _)| k != "value" && k != "footprint").count();
        let mut map = serializer.serialize_map(Some(count))?;
        for (k, v) in self.0 {
            if k != "value" && k != "footprint" {
                map.serialize_entry(k, v)?;
            }
        }
        map.end()
    }
}

#[derive(Serialize)]
struct IrDesign<'a> {
    version: u32,
    top: &'a str,
    ports: &'a [String],
    components: Vec<IrComp<'a>>,
    nets: Vec<IrNet<'a>>,
    #[serde(skip_serializing_if = "crate::elab::layout::LayoutIr::is_empty")]
    layout: &'a crate::elab::layout::LayoutIr,
}

#[derive(Serialize)]
struct IrComp<'a> {
    #[serde(rename = "ref")]
    ref_: &'a str,
    prefix: &'a str,
    path: &'a str,
    part: &'a str,
    lib_id: &'a str,
    value: &'a str,
    footprint: &'a str,
    fitted: bool,
    in_bom: bool,
    fields: ExtraFields<'a>,
    symbol_pins: &'a [(String, String, String)],
    pins: Pairs<'a>,
    nc: &'a [String],
}

#[derive(Serialize)]
struct IrNet<'a> {
    name: &'a str,
    nodes: &'a [(String, String)],
}

impl Design {
    /// IR version 0 (see `.agents/skills/weft-dev/SKILL.md`).
    pub fn to_json(&self) -> String {
        let ir = IrDesign {
            version: 0,
            top: &self.top,
            ports: &self.ports,
            components: self
                .comps
                .iter()
                .map(|c| IrComp {
                    ref_: &c.ref_,
                    prefix: &c.prefix,
                    path: &c.path,
                    part: &c.part,
                    lib_id: &c.lib_id,
                    value: c.field("value").unwrap_or(""),
                    footprint: c.field("footprint").unwrap_or(""),
                    fitted: c.fitted,
                    in_bom: c.fitted && c.in_bom,
                    fields: ExtraFields(&c.fields),
                    symbol_pins: &c.symbol_pins,
                    pins: Pairs(&c.pins),
                    nc: &c.nc,
                })
                .collect(),
            nets: self.nets.iter().map(|(name, nodes)| IrNet { name, nodes }).collect(),
            layout: &self.layout,
        };
        let mut s = serde_json::to_string_pretty(&ir).expect("IR JSON serialization cannot fail");
        s.push('\n');
        s
    }
}

/// "R12" -> ("R", 12)
pub fn split_ref(r: &str) -> (&str, usize) {
    let digits = r.len() - r.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (p, n) = r.split_at(r.len() - digits);
    (p, n.parse().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ir_json_matches_schema_v0() {
        let d = Design {
            top: "Root".into(),
            ports: vec!["GND".into()],
            comps: vec![OutComp {
                ref_: "R1".into(),
                prefix: "R".into(),
                path: "R(A,GND)".into(),
                part: "R".into(),
                part_id: (0, "R".into()),
                lineage: vec![(0, "R".into())],
                bom_fields: vec![],
                fitted: false,
                in_bom: true,
                source_fitted: None,
                source_in_bom: None,
                near_exempt: false,
                from_pins: false,
                file_chain: vec![0],
                lib_id: "Device:R".into(),
                fields: vec![("value".into(), "10k".into()), ("footprint".into(), "R_0402".into()), ("LCSC".into(), "C25744".into())],
                symbol_pins: vec![("1".into(), "".into(), "Passive".into()), ("2".into(), "".into(), "Passive".into())],
                pins: vec![("1".into(), "A".into()), ("2".into(), "GND".into())],
                nc: vec![],
                loc: Loc::point("t.weft", 1, 1),
                end: Loc::point("t.weft", 1, 1),
            }],
            nets: vec![("GND".into(), vec![("R1".into(), "2".into())])],
            net_voltages: BTreeMap::new(),
            layout: Default::default(),
            lock: vec![],
            lock_notes: vec![],
            warnings: vec![],
            bom_missing: vec![],
            bom_hits: vec![],
        };
        let v: serde_json::Value = serde_json::from_str(&d.to_json()).unwrap();
        assert_eq!(v["version"], 0);
        assert_eq!(v["top"], "Root");
        assert_eq!(v["components"][0]["ref"], "R1");
        assert_eq!(v["components"][0]["prefix"], "R");
        assert_eq!(v["components"][0]["value"], "10k");
        assert_eq!(v["components"][0]["footprint"], "R_0402");
        assert_eq!(v["components"][0]["fitted"], false);
        assert_eq!(v["components"][0]["in_bom"], false);
        assert_eq!(v["components"][0]["fields"]["LCSC"], "C25744");
        assert!(v["components"][0]["fields"].get("value").is_none());
        assert_eq!(v["components"][0]["pins"]["2"], "GND");
        assert_eq!(v["nets"][0]["name"], "GND");
    }
}
