//! Manufacturing data: the project's BOM file (`bom.weft`) in, a BOM table
//! (`.bom.csv`) out.
//!
//! ```text
//! use kicad::Device::{R, C};
//!
//! bom {
//!   R         { footprint = "Resistor_SMD:R_0402_1005Metric"; }
//!   C(100nF)  { footprint = "Capacitor_SMD:C_0402_1005Metric"; LCSC = "C1525"; }
//!   C(10uF)   { footprint = "Capacitor_SMD:C_0805_2012Metric"; LCSC = "C15850"; }
//! }
//! ```
//!
//! The source states what a component must be; an entry describes a part
//! you can buy: its own fields, plus those of the less specific entries that
//! cover it, unless its part's definition sets them (`C(100nF) { LCSC }`
//! under `C { footprint = 0402 }` is a 0402; `C0805(10uF) { LCSC }` is not,
//! since `C0805` sets its footprint). An entry **applies** to a component when:
//! - its part is in the component's composition chain (an entry for `C`
//!   covers `C0805 = C { ... }`),
//! - its value, if it has one, is the component's (`4k7` = `4.7k`,
//!   `10u` = `10uF`: see `value_key`),
//! - none of its fields (inherited ones included) contradicts a field the
//!   source sets.
//!
//! Of the entries that apply, the most specific one goes first: the most
//! derived part, then with a value, then the one that agrees with more of the
//! source's fields. It fills the fields the component lacks; then the next,
//! while it still agrees with what the component has (so `R { footprint }`
//! is a default under `R(910k) { LCSC }`). Two entries equally specific that
//! both apply are an error: say which one in the source or in the entries.
//!
//! A component missing a field listed in `[bom] required` is a warning, and
//! an error when the BOM is exported (`weft bom`); the message says which
//! entries did not apply, and why. An entry that applies to nothing is a
//! warning. The file is written by hand only: what each entry applies to is
//! shown by the language server.

use crate::elab::{DefId, Defs, Design, Kind, SourceFile};
use crate::parse::{BomEntry, Error, Fix, Item, Loc, show};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

#[derive(Clone)]
pub struct Config {
    /// The BOM file (`bom.weft`); it may not exist.
    pub path: PathBuf,
    /// Fields every component must have (`[bom] required`).
    pub required: Vec<String>,
}

/// A resolved entry.
struct Entry<'a> {
    part: DefId,
    /// The composition chain of its part, root first.
    lineage: Vec<DefId>,
    /// `value_key` of the value, if any.
    value: Option<String>,
    e: &'a BomEntry,
    /// What it describes: its own fields, then those of the less specific
    /// entries that cover it (`C(100nF) { LCSC }` under `C { footprint }`
    /// is a 0402) unless its part's definition sets them (`C0805(10uF)` does
    /// not take the 0402 of `C`), with the entry each comes from (None: its
    /// own).
    fields: Vec<(String, String, Option<usize>)>,
    /// Fields its part's definition sets: not inherited.
    fixed: Vec<String>,
}

impl Entry<'_> {
    fn name(&self) -> String {
        match &self.e.value {
            Some(v) => format!("{}({v})", show(&self.e.part)),
            None => show(&self.e.part),
        }
    }

    /// The first field that disagrees with `fields`.
    fn conflict(&self, fields: &[(String, String)]) -> Option<Rejected> {
        self.fields.iter().find_map(|(k, v, from)| {
            let have = fields.iter().find(|(f, _)| f == k)?;
            (have.1 != *v).then(|| Rejected { entry: 0, field: k.clone(), theirs: v.clone(), ours: have.1.clone(), from: *from })
        })
    }

    /// Specificity of the entry for a part whose chain puts its part at `depth`.
    fn rank(&self, depth: usize) -> (usize, bool) {
        (depth, self.value.is_some())
    }
}

/// A value as compared between the source and the BOM file: a number with an
/// SI prefix and an optional unit becomes its magnitude (`4k7`, `4.7k`,
/// `4700`, `4.7kΩ` are one value; `10u`, `10uF`, `10µF` too; `0R`, `4R7`);
/// anything else (`TPS563200`, `SMF5.0A`) is compared as written.
pub fn value_key(v: &str) -> String {
    let t = v.trim();
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < c.len() && c[*i].is_ascii_digit() {
            *i += 1;
        }
        c[s..*i].iter().collect::<String>()
    };
    let int = digits(&mut i);
    if int.is_empty() {
        return t.to_string();
    }
    let mut frac = String::new();
    if i < c.len() && c[i] == '.' {
        i += 1;
        frac = digits(&mut i);
        if frac.is_empty() {
            return t.to_string();
        }
    }
    let scale = |p: char| match p {
        'p' => Some(-12),
        'n' => Some(-9),
        'u' | 'µ' | 'μ' => Some(-6),
        'm' => Some(-3),
        'R' | 'r' => Some(0),
        'k' | 'K' => Some(3),
        'M' => Some(6),
        'G' => Some(9),
        _ => None,
    };
    let mut exp = 0i32;
    if i < c.len()
        && let Some(e) = scale(c[i])
    {
        // `4k7`: the prefix is the decimal point
        let rest_digits = c[i + 1..].iter().take_while(|x| x.is_ascii_digit()).count();
        if rest_digits > 0 && !frac.is_empty() {
            return t.to_string();
        }
        exp = e;
        i += 1;
        frac.push_str(&digits(&mut i));
    }
    let unit: String = c[i..].iter().collect();
    if !["", "F", "H", "Ω", "R", "ohm", "Ohm", "V", "A", "W", "Hz"].contains(&unit.as_str()) {
        return t.to_string();
    }
    // mantissa digits and a power of ten, without trailing/leading zeros
    let mut m: String = format!("{int}{frac}");
    exp -= frac.len() as i32;
    let lead = m.len() - m.trim_start_matches('0').len();
    m.drain(..lead);
    if m.is_empty() {
        return "0".into();
    }
    while m.ends_with('0') {
        m.pop();
        exp += 1;
    }
    format!("{m}e{exp}")
}

/// The entries of the BOM file `fi`, resolved.
fn entries<'a>(defs: &Defs, files: &'a [SourceFile], fi: usize) -> Result<Vec<Entry<'a>>, Error> {
    let mut out = Vec::new();
    let mut errs = Vec::new();
    for it in &files[fi].items {
        let Item::Bom(b) = it else { continue };
        for e in &b.entries {
            if let Some((k, _)) = e.fields.iter().find(|(k, _)| k.as_str() == "value") {
                errs.push(Error::at(&k.loc, "the value goes in parentheses: `Part(value) { ... }`"));
                continue;
            }
            match defs.resolve_kind(fi, &e.part, Kind::Part, &e.loc) {
                Ok(part) => {
                    let def = defs.part(&part);
                    let lineage = def.map(|p| p.lineage.clone()).unwrap_or_else(|| vec![part.clone()]);
                    let fixed =
                        def.map(|p| p.fields.iter().filter(|(_, v)| !v.is_empty()).map(|(k, _)| k.clone()).collect()).unwrap_or_default();
                    let fields = e.fields.iter().map(|(k, v)| (k.text.clone(), v.clone(), None)).collect();
                    out.push(Entry { part, lineage, value: e.value.as_deref().map(value_key), e, fields, fixed });
                }
                Err(err) => errs.push(err),
            }
        }
    }
    if !errs.is_empty() {
        return Err(Error::many(errs));
    }
    // inherit from the entries that cover each one, most specific first
    for i in 0..out.len() {
        let own = out[i].rank(out[i].lineage.len() - 1);
        let mut covers: Vec<((usize, bool), usize)> = (0..out.len())
            .filter_map(|j| {
                let depth = out[i].lineage.iter().position(|l| *l == out[j].part)?;
                let fits = out[j].value.is_none() || out[j].value == out[i].value;
                let rank = out[j].rank(depth);
                (fits && rank < own).then_some((rank, j))
            })
            .collect();
        covers.sort_by_key(|c| std::cmp::Reverse(c.0));
        for (_, j) in covers {
            let extra: Vec<(String, String, Option<usize>)> =
                out[j].e.fields.iter().map(|(k, v)| (k.text.clone(), v.clone(), Some(j))).collect();
            for f in extra {
                if !out[i].fields.iter().any(|g| g.0 == f.0) && !out[i].fixed.contains(&f.0) {
                    out[i].fields.push(f);
                }
            }
        }
    }
    Ok(out)
}

/// Why an entry did not apply to a component: (entry, field, entry's value,
/// source's value).
struct Rejected {
    entry: usize,
    field: String,
    theirs: String,
    ours: String,
    /// The covering entry the field comes from (None: the entry's own).
    from: Option<usize>,
}

/// Fills the components' fields from the BOM file (`fi`: its index in
/// `files`, if it exists) and collects the warnings and what each entry
/// applies to.
pub fn apply(d: &mut Design, defs: &Defs, files: &[SourceFile], fi: Option<usize>, cfg: &Config) -> Result<(), Error> {
    let entries = match fi {
        Some(fi) => entries(defs, files, fi)?,
        None => Vec::new(),
    };
    let mut hits: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    // components an entry fits but that took a more specific one
    let mut shadowed: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    let mut rejected: Vec<Vec<Rejected>> = (0..d.comps.len()).map(|_| Vec::new()).collect();
    // (entry, entry) -> designators: ambiguities
    let mut ambiguous: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();

    for (ci, c) in d.comps.iter_mut().enumerate() {
        let value = value_key(c.field("value").unwrap_or(""));
        let source = c.fields.clone();
        // candidates with their specificity
        let mut cands: Vec<((usize, bool, usize), usize)> = Vec::new();
        for (ei, e) in entries.iter().enumerate() {
            let Some(depth) = c.lineage.iter().position(|l| *l == e.part) else { continue };
            if e.value.as_ref().is_some_and(|v| *v != value) {
                continue;
            }
            if let Some(r) = e.conflict(&source) {
                rejected[ci].push(Rejected { entry: ei, ..r });
                continue;
            }
            let agree = e.fields.iter().filter(|(k, ..)| source.iter().any(|(f, _)| f == k)).count();
            let (depth, valued) = e.rank(depth);
            cands.push(((depth, valued, agree), ei));
        }
        cands.sort_by_key(|a| std::cmp::Reverse(a.0));
        let mut i = 0;
        while i < cands.len() {
            let level: Vec<usize> = cands[i..].iter().take_while(|x| x.0 == cands[i].0).map(|x| x.1).collect();
            i += level.len();
            // what still agrees with the fields filled so far
            let (fit, shadow): (Vec<usize>, Vec<usize>) = level.into_iter().partition(|&ei| entries[ei].conflict(&c.fields).is_none());
            shadow.into_iter().for_each(|ei| shadowed[ei].push(ci));
            match fit.as_slice() {
                [] => {}
                [ei] => {
                    hits[*ei].push(ci);
                    for (k, v, _) in &entries[*ei].fields {
                        if c.field(k).is_none() {
                            c.set_field(k, v);
                            c.bom_fields.push(k.clone());
                        }
                    }
                }
                [a, b, ..] => {
                    ambiguous.entry((*a, *b)).or_default().push(c.ref_.clone());
                    break;
                }
            }
        }
    }

    if !ambiguous.is_empty() {
        let errs = ambiguous
            .into_iter()
            .map(|((a, b), refs)| {
                let (ea, eb) = (&entries[a], &entries[b]);
                Error::at(
                    &ea.e.loc,
                    format!(
                        "{} match both `{}` here and `{}` at line {}: set a field that tells them apart (footprint, ...) in the source or in the entries",
                        refs.join(" "),
                        ea.name(),
                        eb.name(),
                        eb.e.loc.line
                    ),
                )
            })
            .collect();
        return Err(Error::many(errs));
    }

    let why = |r: &Rejected, refs: &str| {
        let e = &entries[r.entry];
        let from = r.from.map_or(String::new(), |j| format!(" (from `{}` at line {})", entries[j].name(), entries[j].e.loc.line));
        format!(
            "`{}` (line {}) does not apply to {refs}: it sets `{}` = `{}`{from}, the source `{}`",
            e.name(),
            e.e.loc.line,
            r.field,
            r.theirs,
            r.ours
        )
    };
    for (ei, e) in entries.iter().enumerate() {
        if !hits[ei].is_empty() {
            let mut refs: Vec<String> = hits[ei].iter().map(|&i| d.comps[i].ref_.clone()).collect();
            refs.sort_by_key(|r| ref_order(r));
            d.bom_hits.push((e.e.head_end.clone(), refs));
            continue;
        }
        let first = rejected.iter().enumerate().find_map(|(ci, rs)| rs.iter().find(|r| r.entry == ei).map(|r| (ci, r)));
        let msg = match first {
            _ if !shadowed[ei].is_empty() => {
                let mut refs: Vec<String> = shadowed[ei].iter().map(|&i| d.comps[i].ref_.clone()).collect();
                refs.sort_by_key(|r| ref_order(r));
                format!("never applies: {} take a more specific entry", refs.join(" "))
            }
            Some((ci, r)) => why(r, &d.comps[ci].ref_),
            None => match &e.e.value {
                Some(v) => format!("no component is a `{}` with value `{v}`", show(&e.e.part)),
                None => format!("no component is a `{}`", show(&e.e.part)),
            },
        };
        d.warnings.push(Error::at(&e.e.loc, msg));
    }

    // required fields, per group (part, value); an empty value counts as
    // missing (the code action writes `field = "";` for the user to fill)
    let bom_block: Option<Loc> = fi.and_then(|fi| {
        files[fi].items.iter().find_map(|it| match it {
            Item::Bom(b) => Some(b.loc.clone()),
            _ => None,
        })
    });
    let mut groups: BTreeMap<(DefId, String), Vec<usize>> = BTreeMap::new();
    for (i, c) in d.comps.iter().enumerate() {
        groups.entry((c.part_id.clone(), value_key(c.field("value").unwrap_or("")))).or_default().push(i);
    }
    for ((id, _), members) in groups {
        let missing: Vec<&str> = cfg
            .required
            .iter()
            .filter(|r| members.iter().any(|&i| d.comps[i].field(r).is_none_or(str::is_empty)))
            .map(String::as_str)
            .collect();
        if missing.is_empty() {
            continue;
        }
        let lacking: Vec<usize> =
            members.iter().copied().filter(|&i| missing.iter().any(|r| d.comps[i].field(r).is_none_or(str::is_empty))).collect();
        let mut refs: Vec<String> = lacking.iter().map(|&i| d.comps[i].ref_.clone()).collect();
        refs.sort_by_key(|r| ref_order(r));
        let fields: Vec<String> = missing.iter().map(|m| format!("`{m}`")).collect();
        let value = d.comps[members[0]].field("value").unwrap_or("");
        let name = if value.is_empty() { id.1.clone() } else { format!("{}({value})", id.1) };
        let mut msg = format!("`{name}` ({}): no {} (required by [bom] in Weft.toml)", refs.join(" "), fields.join(", "));
        // entries that would have given it, and why they did not
        let mut seen = BTreeSet::new();
        let mut at = None;
        for &i in &lacking {
            for r in &rejected[i] {
                if entries[r.entry].fields.iter().any(|(k, ..)| missing.contains(&k.as_str())) && seen.insert(r.entry) {
                    msg.push_str(&format!("; {}", why(r, &d.comps[i].ref_)));
                    at.get_or_insert_with(|| entries[r.entry].e.loc.clone());
                }
            }
        }
        let at = at.or_else(|| bom_block.clone()).unwrap_or_else(|| d.comps[members[0]].end.clone());
        let fix = Fix::BomEntry {
            part: id.1.clone(),
            file: files[id.0].label.clone(),
            value: (!value.is_empty()).then(|| value.to_string()),
            missing: missing.iter().map(|m| m.to_string()).collect(),
        };
        d.bom_missing.push(Error::at(&at, msg).fixable(fix));
    }
    Ok(())
}

/// The BOM table: one row per (part, value, fields), with quantity and
/// designators. Columns: footprint, the required fields, then every other
/// field that came from the BOM file.
pub fn table(d: &Design, cfg: &Config) -> String {
    let mut columns: Vec<String> = vec!["footprint".into()];
    let mut extra: BTreeSet<&str> = BTreeSet::new();
    for c in &d.comps {
        extra.extend(c.bom_fields.iter().map(String::as_str));
    }
    for c in cfg.required.iter().map(String::as_str).chain(extra) {
        if c != "value" && !columns.iter().any(|x| x == c) {
            columns.push(c.to_string());
        }
    }
    let mut rows: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
    for c in &d.comps {
        let mut key = vec![c.part.clone(), c.field("value").unwrap_or("").to_string()];
        key.extend(columns.iter().map(|k| c.field(k).unwrap_or("").to_string()));
        rows.entry(key).or_default().push(c.ref_.clone());
    }
    let mut out = csv_line(["part", "value", "qty", "refs"].into_iter().chain(columns.iter().map(String::as_str)));
    for (key, mut refs) in rows {
        refs.sort_by_key(|r| ref_order(r));
        let (qty, refs) = (refs.len().to_string(), refs.join(" "));
        let cells = [&key[0], &key[1], &qty, &refs].into_iter().chain(&key[2..]).map(String::as_str);
        out.push_str(&csv_line(cells));
    }
    out
}

/// The BOM in JLCPCB's assembly format: `Comment,Designator,Footprint,LCSC Part #`,
/// one row per (value, footprint, LCSC code) with the designators
/// comma-separated in one cell. Comment is the value (the part's name when it
/// has none), Footprint the footprint name without its library, and the code
/// comes from the `LCSC` field (empty when a component has none).
pub fn table_jlcpcb(d: &Design) -> String {
    let mut groups: BTreeMap<[&str; 3], Vec<&str>> = BTreeMap::new();
    for c in &d.comps {
        let value = c.field("value").filter(|v| !v.is_empty()).unwrap_or(&c.part);
        let footprint = c.field("footprint").unwrap_or("");
        let footprint = footprint.split_once(':').map_or(footprint, |(_, f)| f);
        let lcsc = c.field("LCSC").unwrap_or("");
        groups.entry([value, footprint, lcsc]).or_default().push(&c.ref_);
    }
    let mut rows: Vec<_> = groups.into_iter().collect();
    for (_, refs) in &mut rows {
        refs.sort_by_key(|r| ref_order(r));
    }
    rows.sort_by_key(|(_, refs)| ref_order(refs[0]));
    let mut out = csv_line(["Comment", "Designator", "Footprint", "LCSC Part #"].into_iter());
    for ([value, footprint, lcsc], refs) in rows {
        out.push_str(&csv_line([value, &refs.join(","), footprint, lcsc].into_iter()));
    }
    out
}

/// R2 before R10.
pub(crate) fn ref_order(r: &str) -> (String, usize) {
    let digits = r.len() - r.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (p, n) = r.split_at(r.len() - digits);
    (p.to_string(), n.parse().unwrap_or(0))
}

/// One CSV record (RFC 4180).
fn csv_line<'a>(cells: impl Iterator<Item = &'a str>) -> String {
    let cells: Vec<String> =
        cells
            .map(|c| {
                if c.contains([',', '"', '\n', '\r']) || c != c.trim() { format!("\"{}\"", c.replace('"', "\"\"")) } else { c.to_string() }
            })
            .collect();
    cells.join(",") + "\n"
}

#[cfg(test)]
mod tests {
    use super::value_key;

    #[test]
    fn values() {
        let same = [
            &["4k7", "4.7k", "4700", "4.7kΩ", "4K7", "4700R", "4.70k"][..],
            &["10u", "10uF", "10µF", "10.0uF", "0.01m"],
            &["0R", "0", "0Ω", "0.0"],
            &["4R7", "4.7", "4.7R", "4.7ohm"],
            &["100nF", "0.1uF", "100n", "100000pF"],
            &["1M", "1000k"],
            &["4.7uH", "4u7H", "4.7u"],
        ];
        for g in same {
            for v in g {
                assert_eq!(value_key(v), value_key(g[0]), "{v} vs {}", g[0]);
            }
        }
        let differ = [("1M", "1m"), ("10u", "100u"), ("4k7", "47k"), ("1n", "1u")];
        for (a, b) in differ {
            assert_ne!(value_key(a), value_key(b), "{a} vs {b}");
        }
        // not numbers: as written
        for v in ["TPS563200", "SMF5.0A", "2N7002", "74HC00", "4.7k 1%", "4.7k7", "1.", "HD3SS3220RNHR"] {
            assert_eq!(value_key(v), v);
        }
    }
}
