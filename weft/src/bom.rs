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
//!
//! An entry may say `fitted = false` (a boolean, inherited like the fields):
//! the part is not assembled (DNP). Such a component is exempt from
//! `[bom] required` except `footprint` (the pads are on the board), the
//! JLCPCB assembly BOM leaves it out, and the schematic marks it DNP and
//! excluded from KiCad's BOM.

use crate::diag::{Error, Fix, Loc};
use crate::elab::{DefId, Defs, Design, Kind, SourceFile};
use crate::parse::{BomEntry, Item, show};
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
    file: usize,
    part: DefId,
    /// The composition chain of its part, root first.
    lineage: Vec<DefId>,
    /// `value_key` of the value, if any.
    value: Option<String>,
    /// Required source-field preconditions `(field, value_key(val))` from `Part(..., field = val)`.
    selectors: Vec<(String, String)>,
    e: &'a BomEntry,
    /// What it describes: its own fields, then those of the less specific
    /// entries that cover it (`C(100nF) { LCSC }` under `C { footprint }`
    /// is a 0402) unless its part's definition sets them (`C0805(10uF)` does
    /// not take the 0402 of `C`), with the entry each comes from (None: its
    /// own).
    fields: Vec<(String, String, Option<usize>)>,
    /// Fields its part's definition sets: not inherited.
    fixed: Vec<String>,
    /// `fitted = false`, its own or that of a covering entry: the components
    /// it applies to are not assembled (DNP).
    fitted: Option<bool>,
    /// `bom = false`, its own or that of a covering entry: excluded from BOM
    /// exports and non-footprint required fields.
    in_bom: Option<bool>,
}

impl Entry<'_> {
    fn name(&self) -> String {
        let mut args = Vec::new();
        if let Some(v) = &self.e.value {
            args.push(v.clone());
        }
        for (k, v) in &self.e.selectors {
            args.push(format!("{k} = {v}"));
        }
        if args.is_empty() { show(&self.e.part) } else { format!("{}({})", show(&self.e.part), args.join(", ")) }
    }

    /// The first field that disagrees with `fields`.
    fn conflict(&self, fields: &[(String, String)]) -> Option<Rejected> {
        self.fields.iter().find_map(|(k, v, from)| {
            let have = fields.iter().find(|(f, _)| f == k)?;
            (have.1 != *v).then(|| Rejected { entry: 0, field: k.clone(), theirs: v.clone(), ours: have.1.clone(), from: *from })
        })
    }

    /// Specificity of the entry for a part whose chain puts its part at `depth`.
    fn rank(&self, depth: usize) -> (usize, bool, usize) {
        (depth, self.value.is_some(), self.selectors.len())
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
    let mut had_r_prefix = false;
    if i < c.len()
        && let Some(e) = scale(c[i])
    {
        // `4k7`: the prefix is the decimal point
        let rest_digits = c[i + 1..].iter().take_while(|x| x.is_ascii_digit()).count();
        if rest_digits > 0 && !frac.is_empty() {
            return t.to_string();
        }
        had_r_prefix = matches!(c[i], 'R' | 'r');
        exp = e;
        i += 1;
        frac.push_str(&digits(&mut i));
    }
    let unit: String = c[i..].iter().collect();
    if (had_r_prefix && unit == "R")
        || !["", "F", "H", "Ω", "\u{2126}", "R", "ohm", "Ohm", "OHM", "V", "A", "W", "Hz"].contains(&unit.as_str())
    {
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

/// Resolves all `bom { ... }` entries across `files`, computing intra-file
/// inheritance independently per file and returning `(entries, per_file_indices)`.
fn all_entries<'a>(defs: &Defs, files: &'a [SourceFile]) -> Result<(Vec<Entry<'a>>, Vec<Vec<usize>>), Error> {
    let mut out: Vec<Entry<'a>> = Vec::new();
    let mut by_file: Vec<Vec<usize>> = vec![Vec::new(); files.len()];
    let mut errs = Vec::new();
    for (fi, f) in files.iter().enumerate() {
        let base = out.len();
        for it in f.items.iter() {
            let Item::Bom(b) = it else { continue };
            for e in &b.entries {
                if let Some((k, _)) = e.fields.iter().find(|(k, _)| k.as_str() == "value") {
                    errs.push(Error::at(&k.loc, "the value goes in parentheses: `Part(value) { ... }`"));
                    continue;
                }
                match defs.resolve_kind(fi, &e.part, Kind::Part, &e.loc) {
                    Ok(part) => {
                        let def = defs.part(&part);
                        let lineage = def.as_ref().map(|p| p.lineage.clone()).unwrap_or_else(|| vec![part.clone()]);
                        let fixed_pairs: Vec<(String, String)> =
                            def.as_ref().map(|p| p.fields.iter().filter(|(_, v)| !v.is_empty()).cloned().collect()).unwrap_or_default();
                        let fixed: Vec<String> = fixed_pairs.iter().map(|(k, _)| k.clone()).collect();
                        let selectors: Vec<(String, String)> = e.selectors.iter().map(|(k, v)| (k.text.clone(), value_key(v))).collect();
                        let mut fields: Vec<(String, String, Option<usize>)> =
                            e.fields.iter().map(|(k, v)| (k.text.clone(), v.clone(), None)).collect();
                        for (k, v) in &e.selectors {
                            if !fields.iter().any(|(fk, ..)| fk == &k.text) && !fixed.contains(&k.text) {
                                fields.push((k.text.clone(), v.clone(), None));
                            }
                        }
                        out.push(Entry {
                            file: fi,
                            part,
                            lineage,
                            value: e.value.as_deref().map(value_key),
                            selectors,
                            e,
                            fields,
                            fixed,
                            fitted: e.fitted,
                            in_bom: e.in_bom,
                        });
                    }
                    Err(err) => errs.push(err),
                }
            }
        }
        let end = out.len();
        by_file[fi] = (base..end).collect();
        // inherit from the entries in the SAME file that cover each one, most specific first
        for i in base..end {
            let own = out[i].rank(out[i].lineage.len() - 1);
            let mut covers: Vec<((usize, bool, usize), usize)> = (base..end)
                .filter_map(|j| {
                    let depth = out[i].lineage.iter().position(|l| *l == out[j].part)?;
                    let fits_val = out[j].value.is_none() || out[j].value == out[i].value;
                    let fits_sel = out[j].selectors.iter().all(|(sk, sv)| out[i].selectors.iter().any(|(ik, iv)| ik == sk && iv == sv));
                    let no_body_conflict = !out[j]
                        .e
                        .fields
                        .iter()
                        .any(|(jk, jv)| out[i].selectors.iter().any(|(ik, iv)| ik == &jk.text && value_key(jv) != *iv));
                    let rank = out[j].rank(depth);
                    (fits_val && fits_sel && no_body_conflict && rank < own).then_some((rank, j))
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
                if out[i].fitted.is_none() {
                    out[i].fitted = out[j].e.fitted;
                }
                if out[i].in_bom.is_none() {
                    out[i].in_bom = out[j].e.in_bom;
                }
            }
        }
    }
    if !errs.is_empty() {
        return Err(Error::many(errs));
    }
    Ok((out, by_file))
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

/// Fills the components' fields from hierarchical `bom` blocks (project
/// `bom.weft` at `fi` first, then outer-to-inner `.weft` files along each
/// component's module call stack) and collects warnings and hit lists.
pub fn apply(d: &mut Design, defs: &Defs, files: &[SourceFile], fi: Option<usize>, cfg: &Config) -> Result<(), Error> {
    let (entries, by_file) = all_entries(defs, files)?;
    let mut hits: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    // components an entry fits but that took a more specific one
    let mut shadowed: Vec<Vec<usize>> = vec![Vec::new(); entries.len()];
    let mut rejected: Vec<Vec<Rejected>> = (0..d.comps.len()).map(|_| Vec::new()).collect();
    // (entry, entry) -> designators: ambiguities
    let mut ambiguous: BTreeMap<(usize, usize), Vec<String>> = BTreeMap::new();

    for (ci, c) in d.comps.iter_mut().enumerate() {
        let value = value_key(c.field("value").unwrap_or(""));
        let source = c.fields.clone();
        let mut fitted: Option<bool> = c.source_fitted;
        let mut in_bom: Option<bool> = c.source_in_bom;

        let mut tiers: Vec<usize> = Vec::new();
        if let Some(bf) = fi
            && !by_file[bf].is_empty()
        {
            tiers.push(bf);
        }
        for &f in &c.file_chain {
            if Some(f) != fi && !by_file[f].is_empty() && !tiers.contains(&f) {
                tiers.push(f);
            }
        }

        for tier_fi in tiers {
            let mut tier_constraints = source.clone();
            if let Some(fp) = c.field("footprint")
                && !tier_constraints.iter().any(|(k, _)| k == "footprint")
            {
                tier_constraints.push(("footprint".into(), fp.to_string()));
            }
            // candidates in this file with their specificity
            let mut cands: Vec<((usize, bool, usize, usize), usize)> = Vec::new();
            for &ei in &by_file[tier_fi] {
                let e = &entries[ei];
                let Some(depth) = c.lineage.iter().position(|l| *l == e.part) else { continue };
                if e.value.as_ref().is_some_and(|v| *v != value) {
                    continue;
                }
                let mut sel_ok = true;
                for (sk, sv) in &e.selectors {
                    match source.iter().find(|(fk, _)| fk == sk) {
                        None => {
                            sel_ok = false;
                            break;
                        }
                        Some((_, have)) if value_key(have) != *sv => {
                            let raw_theirs =
                                e.e.selectors.iter().find(|(k, _)| k.text == *sk).map_or(sv.as_str(), |(_, v)| v.as_str()).to_string();
                            rejected[ci].push(Rejected {
                                entry: ei,
                                field: sk.clone(),
                                theirs: raw_theirs,
                                ours: have.clone(),
                                from: None,
                            });
                            sel_ok = false;
                            break;
                        }
                        Some(_) => {}
                    }
                }
                if !sel_ok {
                    continue;
                }
                if let Some(r) = e.conflict(&source) {
                    rejected[ci].push(Rejected { entry: ei, ..r });
                    continue;
                }
                if e.conflict(&tier_constraints).is_some() {
                    shadowed[ei].push(ci);
                    continue;
                }
                let agree = e.fields.iter().filter(|(k, ..)| source.iter().any(|(f, _)| f == k)).count();
                let (depth, valued, nsel) = e.rank(depth);
                cands.push(((depth, valued, nsel, agree), ei));
            }
            cands.sort_by_key(|a| std::cmp::Reverse(a.0));
            let mut tier_fields = tier_constraints;
            let mut i = 0;
            while i < cands.len() {
                let level: Vec<usize> = cands[i..].iter().take_while(|x| x.0 == cands[i].0).map(|x| x.1).collect();
                i += level.len();
                // what still agrees with the fields filled so far within this tier
                let (fit, shadow): (Vec<usize>, Vec<usize>) =
                    level.into_iter().partition(|&ei| entries[ei].conflict(&tier_fields).is_none());
                shadow.into_iter().for_each(|ei| shadowed[ei].push(ci));
                match fit.as_slice() {
                    [] => {}
                    [ei] => {
                        hits[*ei].push(ci);
                        if fitted.is_none() {
                            fitted = entries[*ei].fitted;
                        }
                        if in_bom.is_none() {
                            in_bom = entries[*ei].in_bom;
                        }
                        for (k, v, _) in &entries[*ei].fields {
                            if !tier_fields.iter().any(|(fk, _)| fk == k) {
                                tier_fields.push((k.clone(), v.clone()));
                            }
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
        c.fitted = fitted.unwrap_or(true);
        c.in_bom = in_bom.unwrap_or(true);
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
        // Only warn on unused BOM entries in the project's BOM file or main file:
        // an imported library `.weft` may ship BOM entries for uninstantiated modules.
        if Some(e.file) != fi && e.file != 0 {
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
            None => {
                if e.e.value.is_none() && e.e.selectors.is_empty() {
                    format!("no component is a `{}`", show(&e.e.part))
                } else if let (Some(v), true) = (&e.e.value, e.e.selectors.is_empty()) {
                    format!("no component is a `{}` with value `{v}`", show(&e.e.part))
                } else {
                    format!("no component matches `{}`", e.name())
                }
            }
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
        // Unfitted (DNP) and `bom = false` parts are exempt except `footprint`:
        // their copper pads exist on the PCB, so `footprint` is still needed.
        let lacks = |i: usize, r: &str| {
            ((d.comps[i].fitted && d.comps[i].in_bom) || r == "footprint") && d.comps[i].field(r).is_none_or(str::is_empty)
        };
        let missing: Vec<&str> = cfg.required.iter().filter(|r| members.iter().any(|&i| lacks(i, r))).map(String::as_str).collect();
        if missing.is_empty() {
            continue;
        }
        let lacking: Vec<usize> = members.iter().copied().filter(|&i| missing.iter().any(|r| lacks(i, r))).collect();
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
/// field that came from the BOM file; a `fitted` column (yes/no) appears
/// when some component is not fitted (DNP), so such rows stay visible
/// without being ordered.
pub fn table(d: &Design, cfg: &Config) -> String {
    let mut columns: Vec<String> = vec!["footprint".into()];
    let mut extra: BTreeSet<&str> = BTreeSet::new();
    for c in d.comps.iter().filter(|c| c.in_bom) {
        extra.extend(c.bom_fields.iter().map(String::as_str));
    }
    for c in cfg.required.iter().map(String::as_str).chain(extra) {
        if c != "value" && !columns.iter().any(|x| x == c) {
            columns.push(c.to_string());
        }
    }
    if d.comps.iter().any(|c| c.in_bom && !c.fitted) && !columns.iter().any(|x| x == "fitted") {
        columns.push("fitted".into());
    }
    // Group by (part definition, normalized value, column values) so `4k7` and
    // `4.7k` merge into one BOM row while distinct parts with the same short
    // name stay separate.
    type RowKey = (crate::elab::DefId, String, Vec<String>);
    type RowVal = (String, String, Vec<String>);
    let mut rows: BTreeMap<RowKey, RowVal> = BTreeMap::new();
    for c in d.comps.iter().filter(|c| c.in_bom) {
        let raw_val = c.field("value").unwrap_or("");
        let cols: Vec<String> = columns
            .iter()
            .map(|k| match k.as_str() {
                "fitted" => (if c.fitted { "yes" } else { "no" }).to_string(),
                _ => c.field(k).unwrap_or("").to_string(),
            })
            .collect();
        let key = (c.part_id.clone(), value_key(raw_val), cols);
        let entry = rows.entry(key).or_insert_with(|| (c.part.clone(), raw_val.to_string(), Vec::new()));
        entry.2.push(c.ref_.clone());
    }
    let mut ordered: Vec<(Vec<String>, Vec<String>)> = rows
        .into_iter()
        .map(|((_, _, cols), (part, val, mut refs))| {
            refs.sort_by_key(|r| ref_order(r));
            let mut key = vec![part, val];
            key.extend(cols);
            (key, refs)
        })
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = csv_line(["part", "value", "qty", "refs"].into_iter().chain(columns.iter().map(String::as_str)));
    for (key, refs) in ordered {
        let (qty, refs) = (refs.len().to_string(), refs.join(" "));
        let cells = [&key[0], &key[1], &qty, &refs].into_iter().chain(&key[2..]).map(String::as_str);
        out.push_str(&csv_line(cells));
    }
    out
}

/// The BOM in JLCPCB's assembly format: `Comment,Designator,Footprint,LCSC Part #`,
/// one row per (normalized value, footprint, LCSC code) with the designators
/// comma-separated in one cell. Comment is the value (the part's name when it
/// has none), Footprint the footprint name without its library, and the code
/// comes from the `LCSC` field (empty when a component has none). Components
/// that are not fitted (DNP) are left out: they are not assembled.
pub fn table_jlcpcb(d: &Design) -> String {
    let mut groups: BTreeMap<(String, &str, &str), (&str, Vec<&str>)> = BTreeMap::new();
    for c in &d.comps {
        if !c.fitted || !c.in_bom {
            continue;
        }
        let value = c.field("value").filter(|v| !v.is_empty()).unwrap_or(&c.part);
        let footprint = c.field("footprint").unwrap_or("");
        let footprint = footprint.split_once(':').map_or(footprint, |(_, f)| f);
        let lcsc = c.field("LCSC").unwrap_or("");
        let entry = groups.entry((value_key(value), footprint, lcsc)).or_insert_with(|| (value, Vec::new()));
        entry.1.push(&c.ref_);
    }
    let mut rows: Vec<_> = groups.into_iter().collect();
    for (_, (_, refs)) in &mut rows {
        refs.sort_by_key(|r| ref_order(r));
    }
    rows.sort_by_key(|(_, (_, refs))| ref_order(refs[0]));
    let mut out = csv_line(["Comment", "Designator", "Footprint", "LCSC Part #"].into_iter());
    for ((_, footprint, lcsc), (value, refs)) in rows {
        out.push_str(&csv_line([value, &refs.join(","), footprint, lcsc].into_iter()));
    }
    out
}

/// R2 before R10.
pub(crate) fn ref_order(r: &str) -> (String, usize) {
    let (p, n) = crate::elab::split_ref(r);
    (p.to_string(), n)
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
    use super::*;
    use crate::compile::{self, Options};
    use crate::parse::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Parts without a KiCad installation: a symbol is only a name here.
    const PARTS: &str = r#"part R = kicad "Device:R" { prefix = "R"; pins 1, 2 : Passive; }
part C = kicad "Device:C" { prefix = "C"; pins 1, 2 : Passive; }
part C0805 = C { footprint = "F0805"; }
part C0805X = C0805 { }
"#;

    /// Compiles a scratch project: `body` goes in the top module, `bom` is
    /// bom.weft, `required` is `[bom] required`.
    fn compile_in(body: &str, bom: &str, required: &[&str]) -> Result<Design, Error> {
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("weft-bom-test-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let src = format!("{PARTS}module Top() {{\n  net A, B;\n{body}\n}}\n");
        std::fs::write(dir.join("t.weft"), src).unwrap();
        std::fs::write(dir.join("bom.weft"), bom).unwrap();
        let cfg = Config { path: dir.join("bom.weft"), required: required.iter().map(|s| s.to_string()).collect() };
        let opts = Options { bom: Some(cfg), ..Default::default() };
        let r = compile::design(&dir.join("t.weft"), Some("Top"), &opts);
        std::fs::remove_dir_all(&dir).ok();
        r
    }

    fn design(body: &str, bom: &str) -> Design {
        match compile_in(body, bom, &[]) {
            Ok(d) => d,
            Err(e) => panic!("{e}"),
        }
    }

    fn error(body: &str, bom: &str) -> String {
        match compile_in(body, bom, &[]) {
            Ok(_) => panic!("expected an error"),
            Err(e) => e.to_string(),
        }
    }

    /// A field of the component whose value is `value` (unique in a test).
    fn get(d: &Design, value: &str, field: &str) -> Option<String> {
        let c = d.comps.iter().find(|c| c.field("value") == Some(value)).unwrap_or_else(|| panic!("no component with value {value}"));
        c.field(field).map(str::to_string)
    }

    /// Warnings as `line:col: message` lines.
    fn warnings(d: &Design) -> String {
        let at = |w: &Error| w.loc.as_ref().map_or((0, 0), |l| (l.line, l.col));
        d.warnings.iter().chain(&d.bom_missing).map(|w| format!("{}:{}: {}", at(w).0, at(w).1, w.msg)).collect::<Vec<_>>().join("\n")
    }

    fn lone_entry(value: Option<&str>) -> BomEntry {
        let loc = Loc::point("bom.weft", 1, 1);
        BomEntry {
            part: Path { segs: vec!["R".into()], names: Vec::new() },
            value: value.map(str::to_string),
            selectors: Vec::new(),
            fields: Vec::new(),
            fitted: None,
            in_bom: None,
            loc: loc.clone(),
            head_end: loc.clone(),
            end: loc,
        }
    }

    fn entry_of(e: &BomEntry, fields: Vec<(String, String, Option<usize>)>) -> Entry<'_> {
        let id: DefId = (0, "R".into());
        Entry {
            file: 0,
            part: id.clone(),
            lineage: vec![id],
            value: e.value.as_deref().map(value_key),
            selectors: Vec::new(),
            e,
            fields,
            fixed: Vec::new(),
            fitted: None,
            in_bom: None,
        }
    }

    #[test]
    fn entry_conflict_and_rank() {
        let valued = lone_entry(Some("1k"));
        let plain = lone_entry(None);
        let fields = vec![("footprint".to_string(), "F1".to_string(), None), ("LCSC".to_string(), "C1".to_string(), Some(3))];
        let entry = entry_of(&valued, fields.clone());
        assert_eq!(entry.name(), "R(1k)");
        assert_eq!(entry_of(&plain, fields).name(), "R");
        // nothing to compare, or the same: no conflict
        assert!(entry.conflict(&[]).is_none());
        assert!(entry.conflict(&[("footprint".into(), "F1".into()), ("MPN".into(), "x".into())]).is_none());
        // a different value: the field is named, with where it comes from
        let r = entry.conflict(&[("LCSC".into(), "C2".into())]).unwrap();
        assert_eq!((r.field.as_str(), r.theirs.as_str(), r.ours.as_str(), r.from), ("LCSC", "C1", "C2", Some(3)));
        let r = entry.conflict(&[("footprint".into(), "F2".into())]).unwrap();
        assert_eq!((r.field.as_str(), r.from), ("footprint", None));
        // more derived first, then with a value
        assert!(entry.rank(1) > entry.rank(0));
        assert!(entry.rank(0) > entry_of(&plain, Vec::new()).rank(0));
        assert!(entry_of(&plain, Vec::new()).rank(1) > entry.rank(0));
    }

    #[test]
    fn designator_order() {
        assert!(ref_order("R2") < ref_order("R10"));
        assert!(ref_order("C99") < ref_order("R1"));
        assert_eq!(ref_order("R"), ("R".to_string(), 0));
        let mut v = vec!["R10", "R2", "C1", "R1"];
        v.sort_by_key(|r| ref_order(r));
        assert_eq!(v, ["C1", "R1", "R2", "R10"]);
    }

    #[test]
    fn csv_quoting() {
        let line = |cells: &[&str]| csv_line(cells.iter().copied());
        assert_eq!(line(&["a", "b"]), "a,b\n");
        assert_eq!(line(&["a,b", "c"]), "\"a,b\",c\n");
        assert_eq!(line(&["say \"hi\""]), "\"say \"\"hi\"\"\"\n");
        assert_eq!(line(&[" padded"]), "\" padded\"\n");
        assert_eq!(line(&["two\nlines"]), "\"two\nlines\"\n");
        assert_eq!(line(&["", "x"]), ",x\n");
    }

    #[test]
    fn values_more() {
        // SI prefixes are case-sensitive where SI is (m milli, M mega); k and K are one
        assert_ne!(value_key("1m"), value_key("1M"));
        assert_eq!(value_key("1k"), value_key("1K"));
        // an upper-case `U` is not a prefix: as written
        assert_eq!(value_key("10U"), "10U");
        assert_ne!(value_key("10U"), value_key("10u"));
        // units are ignored; unknown ones make it not a number
        assert_eq!(value_key("5V"), value_key("5"));
        assert_eq!(value_key("10 uF"), "10 uF");
        assert_eq!(value_key("10uFarad"), "10uFarad");
        // surrounding space is not part of the value
        assert_eq!(value_key("  4k7 "), value_key("4.7k"));
        // magnitude, not spelling
        assert_eq!(value_key("0.0100"), value_key("0.01"));
        assert_eq!(value_key("000"), "0");
        assert_eq!(value_key("0k"), "0");
        assert_eq!(value_key("1000000"), value_key("1M"));
        // Unicode OHM SIGN (U+2126) and uppercase OHM match Ω; double-R is rejected
        assert_eq!(value_key("4.7k\u{2126}"), value_key("4k7"));
        assert_eq!(value_key("10OHM"), value_key("10"));
        assert_eq!(value_key("10RR"), "10RR");
        // empty and prefix-only values stay as they are
        assert_eq!(value_key(""), "");
        assert_eq!(value_key("k"), "k");
        assert_eq!(value_key("Ω"), "Ω");
    }

    #[test]
    fn table_merges_equivalent_value_spellings() {
        let d = design(
            "  A -- R(4k7) -- B;  A -- R(4.7k) -- B;",
            "use t::R;\nbom { R { footprint = \"F0402\"; } R(4700) { LCSC = \"C25900\"; } }\n",
        );
        let cfg = Config { path: PathBuf::new(), required: vec!["footprint".into()] };
        let t = table(&d, &cfg);
        assert_eq!(t.lines().count(), 2, "expected header + 1 merged row:\n{t}");
        assert!(t.contains(",2,R1 R2,"), "{t}");
        let j = table_jlcpcb(&d);
        assert_eq!(j.lines().count(), 2, "expected header + 1 merged JLCPCB row:\n{j}");
        assert!(j.contains("\"R1,R2\""), "{j}");
    }

    #[test]
    fn normalization_applies() {
        let d = design(
            "  A -- R(4k7) -- B;  A -- C(0.1u) -- B;  A -- R(2.2k) -- B;  A -- C(10u) -- B;",
            r#"use t::{R, C};
bom {
  R(4.7kΩ) { footprint = "FA"; }
  C(100nF) { footprint = "FB"; }
  R(2200)  { footprint = "FC"; }
  C(10µF)  { footprint = "FD"; }
}
"#,
        );
        assert_eq!(get(&d, "4k7", "footprint").as_deref(), Some("FA"));
        assert_eq!(get(&d, "0.1u", "footprint").as_deref(), Some("FB"));
        assert_eq!(get(&d, "2.2k", "footprint").as_deref(), Some("FC"));
        assert_eq!(get(&d, "10u", "footprint").as_deref(), Some("FD"));
        assert_eq!(warnings(&d), "");
    }

    #[test]
    fn normalization_does_not_apply() {
        let d = design(
            "  A -- R(1M) -- B;  A -- C(10U) -- B;  A -- R(4k7) -- B;",
            r#"use t::{R, C};
bom {
  R(1m)   { footprint = "milli"; }
  C(10u)  { footprint = "lower"; }
  R(47k)  { footprint = "47k"; }
  R(4k)   { footprint = "4k"; }
  R(TPS)  { footprint = "text"; }
}
"#,
        );
        for v in ["1M", "10U", "4k7"] {
            assert_eq!(get(&d, v, "footprint"), None, "{v}");
        }
        let w = warnings(&d);
        for (line, v) in [(3, "1m"), (4, "10u"), (5, "47k"), (6, "4k"), (7, "TPS")] {
            assert!(w.contains(&format!("{line}:3: no component is a")) && w.contains(&format!("with value `{v}`")), "{v}: {w}");
        }
    }

    #[test]
    fn lineage() {
        // an entry for a base part applies to the derived parts, one for a derived part not to the base
        let d = design(
            "  A -- C(1u) -- B;  A -- C0805(2u) -- B;  A -- C0805X(3u) -- B;",
            r#"use t::{C, C0805};
bom {
  C       { MPN = "base"; }
  C0805   { LCSC = "mid"; }
}
"#,
        );
        assert_eq!(get(&d, "1u", "MPN").as_deref(), Some("base"));
        assert_eq!(get(&d, "1u", "LCSC"), None);
        assert_eq!(get(&d, "2u", "MPN").as_deref(), Some("base"));
        assert_eq!(get(&d, "2u", "LCSC").as_deref(), Some("mid"));
        // two levels down, with no entry of its own: both apply
        assert_eq!(get(&d, "3u", "MPN").as_deref(), Some("base"));
        assert_eq!(get(&d, "3u", "LCSC").as_deref(), Some("mid"));
        assert_eq!(warnings(&d), "");
    }

    #[test]
    fn derived_entry_alone_leaves_base() {
        let d = design("  A -- C(1u) -- B;", "use t::{C, C0805};\nbom {\n  C0805 { LCSC = \"x\"; }\n}\n");
        assert_eq!(get(&d, "1u", "LCSC"), None);
        assert_eq!(warnings(&d), "3:3: no component is a `C0805`");
    }

    #[test]
    fn specificity_order() {
        // the most derived part wins over a value, a value over none, and what is not set falls through
        let d = design(
            "  A -- C0805(10u) -- B;  A -- C(10u) -- B;  A -- C(22u) -- B;",
            r#"use t::{C, C0805};
bom {
  C(10u)   { LCSC = "val"; }
  C        { LCSC = "any"; MPN = "m-any"; }
  C0805    { LCSC = "d0805"; }
}
"#,
        );
        // the 0805 one: its own entry first, then what does not contradict it
        let c0805 = d.comps.iter().find(|c| c.part == "C0805").unwrap();
        assert_eq!(c0805.field("LCSC"), Some("d0805"));
        assert_eq!(c0805.field("MPN"), Some("m-any"));
        let c = d.comps.iter().find(|c| c.part == "C" && c.field("value") == Some("10u")).unwrap();
        assert_eq!(c.field("LCSC"), Some("val"));
        assert_eq!(c.field("MPN"), Some("m-any"));
        assert_eq!(get(&d, "22u", "LCSC").as_deref(), Some("any"));
    }

    #[test]
    fn ambiguity_names_both_entries() {
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R(1k)    { LCSC = \"a\"; }\n  R(1000)  { MPN = \"b\"; }\n}\n");
        assert!(e.contains("bom.weft:3:3: error: R1 match both `R(1k)` here and `R(1000)` at line 4"), "{e}");
        // a field the source sets tells them apart
        let d = design(
            "  A -- R(1k, footprint = \"F1\") -- B;",
            "use t::R;\nbom {\n  R(1k)  { footprint = \"F1\"; LCSC = \"a\"; }\n  R(1k)  { footprint = \"F2\"; MPN = \"b\"; }\n}\n",
        );
        assert_eq!(get(&d, "1k", "LCSC").as_deref(), Some("a"));
        assert_eq!(get(&d, "1k", "MPN"), None);
    }

    #[test]
    fn ambiguity_every_group_reported() {
        let e = error(
            "  A -- R(1k) -- B;  A -- C(1u) -- B;",
            "use t::{R, C};\nbom {\n  R { LCSC = \"a\"; }\n  R { MPN = \"b\"; }\n  C { LCSC = \"a\"; }\n  C { MPN = \"b\"; }\n}\n",
        );
        assert!(e.contains("R1 match both `R` here and `R` at line 4"), "{e}");
        assert!(e.contains("C1 match both `C` here and `C` at line 6"), "{e}");
    }

    #[test]
    fn contradiction_names_the_field() {
        // the entry contradicts the source: it does not apply, and the warning says which field
        let d = design("  A -- C0805(22u) -- B;", "use t::{C, C0805};\nbom {\n  C(22u)  { footprint = \"F0402\"; LCSC = \"x\"; }\n}\n");
        assert_eq!(get(&d, "22u", "LCSC"), None);
        assert_eq!(warnings(&d), "3:3: `C(22u)` (line 3) does not apply to C1: it sets `footprint` = `F0402`, the source `F0805`");
    }

    #[test]
    fn contradiction_from_a_covering_entry_and_instance() {
        let d = design(
            "  A -- C0805(22u) -- B;",
            "use t::{C, C0805};\nbom {\n  C       { footprint = \"F0402\"; }\n  C(22u)  { LCSC = \"x\"; }\n}\n",
        );
        assert_eq!(get(&d, "22u", "LCSC"), None);
        assert!(
            warnings(&d)
                .contains("`C(22u)` (line 4) does not apply to C1: it sets `footprint` = `F0402` (from `C` at line 3), the source `F0805`"),
            "{}",
            warnings(&d)
        );
        // a field written on the instance counts like one of the definition
        let d = design("  A -- R(1k, footprint = \"FX\") -- B;", "use t::R;\nbom {\n  R(1k)  { footprint = \"F1\"; LCSC = \"x\"; }\n}\n");
        assert_eq!(get(&d, "1k", "footprint").as_deref(), Some("FX"));
        assert_eq!(get(&d, "1k", "LCSC"), None);
        assert!(warnings(&d).contains("it sets `footprint` = `F1`, the source `FX`"), "{}", warnings(&d));
    }

    #[test]
    fn contradiction_is_by_equality() {
        // the same text is no contradiction, a different spelling is
        let d = design("  A -- R(1k, footprint = \"Fa\") -- B;", "use t::R;\nbom {\n  R { footprint = \"Fa\"; LCSC = \"x\"; }\n}\n");
        assert_eq!(get(&d, "1k", "LCSC").as_deref(), Some("x"));
        let d = design("  A -- R(1k, footprint = \"Fa\") -- B;", "use t::R;\nbom {\n  R { footprint = \"fa\"; LCSC = \"x\"; }\n}\n");
        assert_eq!(get(&d, "1k", "LCSC"), None);
        // the source's own value is never overridden
        assert_eq!(get(&d, "1k", "footprint").as_deref(), Some("Fa"));
    }

    #[test]
    fn inheritance_fills_and_stops_at_the_definition() {
        let d = design(
            "  A -- C(100n) -- B;  A -- C0805(10u) -- B;",
            r#"use t::{C, C0805};
bom {
  C           { footprint = "F0402"; MPN = "base"; }
  C(100n)     { LCSC = "c100n"; }
  C0805(10u)  { LCSC = "c10u"; }
}
"#,
        );
        // C(100n) is a 0402 with the MPN of C
        assert_eq!(get(&d, "100n", "footprint").as_deref(), Some("F0402"));
        assert_eq!(get(&d, "100n", "MPN").as_deref(), Some("base"));
        assert_eq!(get(&d, "100n", "LCSC").as_deref(), Some("c100n"));
        // C0805 sets its footprint: it is not the 0402 of C, but takes the rest
        assert_eq!(get(&d, "10u", "footprint").as_deref(), Some("F0805"));
        assert_eq!(get(&d, "10u", "MPN").as_deref(), Some("base"));
        assert_eq!(get(&d, "10u", "LCSC").as_deref(), Some("c10u"));
        assert_eq!(warnings(&d), "");
    }

    #[test]
    fn inheritance_own_field_beats_covering_entry() {
        let d = design(
            "  A -- R(1k) -- B;  A -- R(2k) -- B;",
            "use t::R;\nbom {\n  R      { footprint = \"F1\"; LCSC = \"base\"; }\n  R(1k)  { LCSC = \"own\"; }\n}\n",
        );
        assert_eq!(get(&d, "1k", "LCSC").as_deref(), Some("own"));
        assert_eq!(get(&d, "1k", "footprint").as_deref(), Some("F1"));
        assert_eq!(get(&d, "2k", "LCSC").as_deref(), Some("base"));
    }

    #[test]
    fn inheritance_conflict_between_entries() {
        // R(1k) sets footprint F2, R sets F1: the covered entry wins, the covering one never applies
        let d = design(
            "  A -- R(1k) -- B;",
            "use t::R;\nbom {\n  R      { footprint = \"F1\"; LCSC = \"a\"; }\n  R(1k)  { footprint = \"F2\"; MPN = \"m\"; }\n}\n",
        );
        assert_eq!(get(&d, "1k", "footprint").as_deref(), Some("F2"));
        assert_eq!(get(&d, "1k", "MPN").as_deref(), Some("m"));
        // what R(1k) says nothing about it takes from R
        assert_eq!(get(&d, "1k", "LCSC").as_deref(), Some("a"));
        assert_eq!(warnings(&d), "3:3: never applies: R1 take a more specific entry");
    }

    #[test]
    fn inheritance_not_from_other_values() {
        // R(2k) does not cover R(1k)
        let d = design(
            "  A -- R(1k) -- B;",
            "use t::R;\nbom {\n  R(2k)  { footprint = \"F2\"; LCSC = \"x\"; }\n  R(1k)  { MPN = \"m\"; }\n}\n",
        );
        assert_eq!(get(&d, "1k", "footprint"), None);
        assert_eq!(get(&d, "1k", "LCSC"), None);
        assert_eq!(get(&d, "1k", "MPN").as_deref(), Some("m"));
        assert_eq!(warnings(&d), "3:3: no component is a `R` with value `2k`");
    }

    #[test]
    fn unmatched_entries_warn() {
        let d = design(
            "  A -- R(1k) -- B;",
            "use t::{R, C};\nbom {\n  C       { footprint = \"F\"; }\n  R(2k)   { footprint = \"F\"; }\n  R(1k)   { footprint = \"F\"; }\n}\n",
        );
        assert_eq!(warnings(&d), "3:3: no component is a `C`\n4:3: no component is a `R` with value `2k`");
        // the ones that match say what they match: designators, at the end of the head
        assert_eq!(d.bom_hits.len(), 1);
        assert_eq!((d.bom_hits[0].0.line, d.bom_hits[0].0.col), (5, 7));
        assert_eq!(d.bom_hits[0].1, ["R1"]);
    }

    #[test]
    fn hits_list_designators_in_order() {
        let mut body = String::new();
        for _ in 0..11 {
            body.push_str("  A -- R(1k) -- B;");
        }
        let d = design(&body, "use t::R;\nbom {\n  R(1k) { footprint = \"F\"; }\n}\n");
        let refs: Vec<String> = (1..=11).map(|i| format!("R{i}")).collect();
        assert_eq!(d.bom_hits[0].1, refs);
    }

    #[test]
    fn empty_bom_file() {
        // an empty BOM file: no warnings of its own, `[bom] required` still counts
        let d = compile_in("  A -- R(1k) -- B;", "", &["footprint"]).unwrap();
        assert!(d.warnings.is_empty());
        assert_eq!(d.bom_missing.len(), 1);
        assert!(d.bom_hits.is_empty());
    }

    #[test]
    fn required_lists_the_groups() {
        let d = compile_in(
            "  A -- R(1k) -- B;  A -- R(1k) -- B;  A -- R(2k) -- B;  A -- C(1u) -- B;  A -- C0805(1u) -- B;",
            "use t::{R, C};\nbom {\n  R(2k)  { footprint = \"F\"; LCSC = \"x\"; }\n  R      { LCSC = \"y\"; }\n}\n",
            &["footprint", "LCSC"],
        )
        .unwrap();
        let w: Vec<&str> = d.bom_missing.iter().map(|e| e.msg.as_str()).collect();
        assert_eq!(
            w,
            [
                "`C(1u)` (C1): no `footprint`, `LCSC` (required by [bom] in Weft.toml)",
                "`C0805(1u)` (C2): no `LCSC` (required by [bom] in Weft.toml)",
                "`R(1k)` (R1 R2): no `footprint` (required by [bom] in Weft.toml)",
            ]
        );
    }

    #[test]
    fn required_filled_by_inheritance() {
        let d = compile_in(
            "  A -- R(1k) -- B;  A -- R(2k) -- B;",
            "use t::R;\nbom {\n  R      { footprint = \"F\"; }\n  R(1k)  { LCSC = \"x\"; }\n  R(2k)  { LCSC = \"y\"; }\n}\n",
            &["footprint", "LCSC"],
        )
        .unwrap();
        assert!(d.bom_missing.is_empty(), "{}", warnings(&d));
        assert_eq!(get(&d, "2k", "footprint").as_deref(), Some("F"));
    }

    #[test]
    fn required_explains_the_rejected_entry() {
        let d =
            compile_in("  A -- C0805(22u) -- B;", "use t::C;\nbom {\n  C(22u)  { footprint = \"F0402\"; LCSC = \"x\"; }\n}\n", &["LCSC"])
                .unwrap();
        assert_eq!(d.bom_missing.len(), 1);
        let m = &d.bom_missing[0];
        assert!(m.msg.starts_with("`C0805(22u)` (C1): no `LCSC`"), "{}", m.msg);
        assert!(m.msg.contains("`C(22u)` (line 3) does not apply to C1: it sets `footprint` = `F0402`, the source `F0805`"), "{}", m.msg);
        // placed on the entry that would have given it
        assert_eq!(m.loc.as_ref().map(|l| (l.line, l.col)), Some((3, 3)));
    }

    #[test]
    fn required_none_and_value_field() {
        // `value` is the source's, never a required BOM field
        let d = compile_in("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { footprint = \"F\"; }\n}\n", &[]).unwrap();
        assert!(d.bom_missing.is_empty());
        let t = table(&d, &Config { path: PathBuf::new(), required: vec!["value".into(), "footprint".into()] });
        assert_eq!(t.lines().next(), Some("part,value,qty,refs,footprint"));
    }

    #[test]
    fn table_rows_and_columns() {
        let d = compile_in(
            "  A -- R(1k) -- B;  A -- R(1k) -- B;  A -- R(2k, footprint = \"F,x\") -- B;",
            "use t::R;\nbom {\n  R  { footprint = \"F\"; LCSC = \"C1\"; Manufacturer = \"M \\\"q\\\"\"; }\n}\n",
            &["footprint", "MPN"],
        )
        .unwrap();
        let t = table(&d, &Config { path: PathBuf::new(), required: vec!["footprint".into(), "MPN".into()] });
        let mut lines = t.lines();
        assert_eq!(lines.next(), Some("part,value,qty,refs,footprint,MPN,LCSC,Manufacturer"));
        assert_eq!(lines.next(), Some("R,1k,2,R1 R2,F,,C1,\"M \"\"q\"\"\""));
        // the instance's footprint contradicts the entry: no fields from it
        assert_eq!(lines.next(), Some("R,2k,1,R3,\"F,x\",,,"));
        assert_eq!(lines.next(), None);
    }

    #[test]
    fn parse_errors_have_positions() {
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { footprint = \"F\" }\n  R(1k { LCSC = \"m\"; }\n}\n");
        // all of them, each with file:line:col of the bom file
        assert!(e.contains("bom.weft:3:23: error: expected `;`, found the end of the block"), "{e}");
        assert!(e.contains("bom.weft:4:4: error: unclosed `(`"), "{e}");
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { footprint = \"F; }\n}\n");
        assert!(e.contains("bom.weft:3:19: error: unterminated string"), "{e}");
        let e = error(
            "  A -- R(1k) -- B;",
            "use t::R;\nbom {\n  R() { LCSC = \"a\"; }\n  R(1k) { LCSC = \"a\"; LCSC = \"b\"; }\n  R(1k, 2) { }\n}\n",
        );
        assert!(e.contains("bom.weft:3:5: error: expected a value: `R { ... }` applies to every value"), "{e}");
        assert!(e.contains("bom.weft:4:23: error: field `LCSC` set twice"), "{e}");
        assert!(e.contains("bom.weft:5:7: error: a BOM entry takes a single value"), "{e}");
    }

    #[test]
    fn resolution_errors() {
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  Rx { LCSC = \"a\"; }\n}\n");
        assert!(e.contains("bom.weft:3:3: error"), "{e}");
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { value = \"1\"; }\n}\n");
        assert!(e.contains("bom.weft:3:7: error: the value goes in parentheses"), "{e}");
        let e = error("  A -- R(1k) -- B;", "use t::{R, Top};\nbom {\n  Top { LCSC = \"a\"; }\n}\n");
        assert!(e.contains("bom.weft:3:3: error"), "{e}");
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom { R { LCSC = \"a\"; } }\npart X = R { }\n");
        assert!(e.contains("bom.weft:3:1: error: the BOM file holds only `use` and `bom`"), "{e}");
    }

    #[test]
    fn fitted_false_marks_the_component() {
        // `fitted = false` (DNP): the component keeps the entry's fields but is not assembled
        let d = design(
            "  A -- R(1k) -- B;  A -- R(2k) -- B;",
            "use t::R;\nbom {\n  R      { footprint = \"F\"; }\n  R(1k)  { LCSC = \"x\"; fitted = false; }\n}\n",
        );
        let by_value = |v: &str| d.comps.iter().find(|c| c.field("value") == Some(v)).unwrap();
        assert!(!by_value("1k").fitted);
        assert!(by_value("2k").fitted);
        assert_eq!(get(&d, "1k", "LCSC").as_deref(), Some("x"));
        assert_eq!(warnings(&d), "");
    }

    #[test]
    fn fitted_inherits_along_the_entries() {
        // like the fields: what a covering entry says, unless the entry says it itself
        let d = design(
            "  A -- R(1k) -- B;  A -- R(2k) -- B;",
            "use t::R;\nbom {\n  R      { footprint = \"F\"; fitted = false; }\n  R(2k)  { LCSC = \"y\"; fitted = true; }\n}\n",
        );
        let by_value = |v: &str| d.comps.iter().find(|c| c.field("value") == Some(v)).unwrap();
        assert!(!by_value("1k").fitted);
        assert!(by_value("2k").fitted);
        assert_eq!(warnings(&d), "");
    }

    #[test]
    fn fitted_required_except_footprint() {
        // an unfitted component needs no `LCSC`, but still a `footprint` (the pads are on the board)
        let d = compile_in(
            "  A -- R(1k) -- B;  A -- R(2k) -- B;  A -- C(1u) -- B;",
            "use t::{R, C};\nbom {\n  R      { fitted = false; footprint = \"F\"; }\n  C(1u)  { footprint = \"F\"; }\n}\n",
            &["footprint", "LCSC"],
        )
        .unwrap();
        assert_eq!(d.bom_missing.len(), 1);
        assert!(d.bom_missing[0].msg.starts_with("`C(1u)` (C1): no `LCSC`"), "{}", d.bom_missing[0].msg);
        // without a footprint it is still a warning
        let d = compile_in("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { fitted = false; }\n}\n", &["footprint", "LCSC"]).unwrap();
        assert_eq!(d.bom_missing.len(), 1);
        assert_eq!(d.bom_missing[0].msg, "`R(1k)` (R1): no `footprint` (required by [bom] in Weft.toml)");
    }

    #[test]
    fn fitted_in_the_tables() {
        let d = compile_in(
            "  A -- R(1k) -- B;  A -- R(2k) -- B;",
            "use t::R;\nbom {\n  R      { footprint = \"F\"; fitted = false; }\n  R(2k)  { fitted = true; }\n}\n",
            &["footprint"],
        )
        .unwrap();
        // the table keeps the unfitted ones, marked by a `fitted` column
        let t = table(&d, &Config { path: PathBuf::new(), required: vec!["footprint".into()] });
        let mut lines = t.lines();
        assert_eq!(lines.next(), Some("part,value,qty,refs,footprint,fitted"));
        assert_eq!(lines.next(), Some("R,1k,1,R1,F,no"));
        assert_eq!(lines.next(), Some("R,2k,1,R2,F,yes"));
        assert_eq!(lines.next(), None);
        // the JLCPCB assembly BOM leaves them out
        let j = table_jlcpcb(&d);
        let mut lines = j.lines();
        assert_eq!(lines.next(), Some("Comment,Designator,Footprint,LCSC Part #"));
        assert_eq!(lines.next(), Some("2k,R2,F,"));
        assert_eq!(lines.next(), None);
        // no unfitted component: no `fitted` column
        let d = compile_in("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { footprint = \"F\"; }\n}\n", &["footprint"]).unwrap();
        assert_eq!(
            table(&d, &Config { path: PathBuf::new(), required: vec!["footprint".into()] }).lines().next(),
            Some("part,value,qty,refs,footprint")
        );
    }

    #[test]
    fn fitted_takes_a_boolean() {
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { fitted = \"false\"; }\n}\n");
        assert!(e.contains("bom.weft:3:16: error: field `fitted` takes `true` or `false`"), "{e}");
        let e = error("  A -- R(1k) -- B;", "use t::R;\nbom {\n  R { fitted = false; fitted = true; }\n}\n");
        assert!(e.contains("bom.weft:3:23: error: field `fitted` set twice"), "{e}");
    }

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

    #[test]
    fn hierarchical_bom_scoping_overrides_and_bom_false() {
        static HSEQ: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("weft_hier_bom_{}_{}", std::process::id(), HSEQ.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        std::fs::write(
            dir.join("parts.weft"),
            concat!(
                "part R = kicad \"Device:R\" { prefix = \"R\"; pins 1, 2 : Passive; }\n",
                "part Hole = kicad \"Mechanical:MountingHole_Pad\" { prefix = \"H\"; pin 1 = 1 : Passive; }\n",
            ),
        )
        .unwrap();
        // Reusable dcdc subcircuit with its own default 0402 footprint and LCSC code
        std::fs::write(
            dir.join("dcdc.weft"),
            concat!(
                "use parts::R;\n",
                "module Buck(a, b) { a -- R(33k) -- b; }\n",
                "bom {\n",
                "  R      { footprint = \"F0402\"; }\n",
                "  R(33k) { LCSC = \"C25779\"; }\n",
                "}\n",
            ),
        )
        .unwrap();
        // Sibling module with 0805 resistors: must NOT leak into Buck or Root
        std::fs::write(
            dir.join("pa.weft"),
            concat!(
                "use parts::R;\n",
                "module PowerAmp(a, b) { a -- R(10R) -- b; }\n",
                "bom {\n",
                "  R { footprint = \"F0805\"; LCSC = \"C_PA\"; }\n",
                "}\n",
            ),
        )
        .unwrap();
        std::fs::write(
            dir.join("main.weft"),
            concat!(
                "use dcdc::Buck;\n",
                "use pa::PowerAmp;\n",
                "use parts::{Hole, R};\n",
                "module Root(A, B) {\n",
                "  Buck(A, B);\n",
                "  PowerAmp(A, B);\n",
                "  A -- R(1k, fitted = false) -- B;\n",
                "  h = Hole(); h.1 ~ B;\n",
                "}\n",
            ),
        )
        .unwrap();

        // 1) Require PCBWAY at root: Buck's R(33k) has footprint+LCSC from dcdc.weft, but lacks PCBWAY -> missing
        std::fs::write(
            dir.join("bom.weft"),
            concat!(
                "use parts::{Hole, R};\n",
                "bom {\n",
                "  R(1k) { footprint = \"F0603\"; }\n",
                "  Hole  { footprint = \"F_HOLE\"; bom = false; }\n",
                "}\n",
            ),
        )
        .unwrap();
        let cfg_pw = Config { path: dir.join("bom.weft"), required: vec!["footprint".into(), "PCBWAY".into()] };
        let opts_pw = Options { bom: Some(cfg_pw.clone()), ..Default::default() };
        let d_pw = compile::compile(&dir.join("main.weft"), None, &opts_pw).unwrap();
        // R(1k, fitted = false) and Hole (bom = false) are exempt from PCBWAY; R(33k) and R(10R) lack PCBWAY
        assert_eq!(d_pw.bom_missing.len(), 2, "missing: {:?}", warnings(&d_pw));

        // 2) Override/extend in root bom.weft: add PCBWAY and override Buck's LCSC while keeping Buck's F0402
        std::fs::write(
            dir.join("bom.weft"),
            concat!(
                "use parts::{Hole, R};\n",
                "bom {\n",
                "  R(1k)  { footprint = \"F0603\"; }\n",
                "  R(33k) { LCSC = \"C_HOUSE\"; PCBWAY = \"PW33K\"; }\n",
                "  R(10R) { PCBWAY = \"PW10R\"; }\n",
                "  Hole   { footprint = \"F_HOLE\"; bom = false; }\n",
                "}\n",
            ),
        )
        .unwrap();
        let d_ok = compile::compile(&dir.join("main.weft"), None, &opts_pw).unwrap();
        assert!(d_ok.bom_missing.is_empty(), "unexpected missing: {}", warnings(&d_ok));
        assert_eq!(get(&d_ok, "33k", "footprint").as_deref(), Some("F0402"));
        assert_eq!(get(&d_ok, "33k", "LCSC").as_deref(), Some("C_HOUSE"));
        assert_eq!(get(&d_ok, "33k", "PCBWAY").as_deref(), Some("PW33K"));
        assert_eq!(get(&d_ok, "10R", "footprint").as_deref(), Some("F0805"));
        assert_eq!(get(&d_ok, "10R", "LCSC").as_deref(), Some("C_PA"));
        let r1k = d_ok.comps.iter().find(|c| c.field("value") == Some("1k")).unwrap();
        assert!(!r1k.fitted && r1k.in_bom);
        let hole = d_ok.comps.iter().find(|c| c.part == "Hole").unwrap();
        assert!(hole.fitted && !hole.in_bom);

        // `bom = false` omits Hole from both generic and JLCPCB BOM tables; `fitted = false` marks R(1k) `no` in generic and omits from JLCPCB
        let generic = table(&d_ok, &cfg_pw);
        assert!(!generic.contains("Hole"), "Hole must be omitted: {generic}");
        assert!(generic.contains("R,1k,1,"), "DNP R(1k) stays in generic table: {generic}");
        let jlc = table_jlcpcb(&d_ok);
        assert!(!jlc.contains("Hole") && !jlc.contains("F0603"), "Hole and DNP R(1k) omitted from JLCPCB: {jlc}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn head_selectors_disambiguate_voltage_and_tolerance() {
        let d = compile_in(
            concat!(
                "  A -- C(100nF) -- B;\n",
                "  A -- C(100nF, voltage = 50V) -- B;\n",
                "  A -- R(100R) -- B;\n",
                "  A -- R(100R, tol = \"0.1%\") -- B;\n",
            ),
            concat!(
                "use t::{C, R};\n",
                "bom {\n",
                "  C                         { footprint = \"C_0402\"; }\n",
                "  C(100nF)                  { LCSC = \"C1525\"; }\n",
                "  C(100nF, voltage = 50V)   { LCSC = \"C307331\"; }\n",
                "  R                         { footprint = \"R_0402\"; }\n",
                "  R(100R)                   { LCSC = \"C_1PCT\"; }\n",
                "  R(100R, tol = \"0.1%\")     { LCSC = \"C705627\"; }\n",
                "}\n",
            ),
            &["footprint", "LCSC"],
        )
        .unwrap();
        assert!(d.warnings.is_empty() && d.bom_missing.is_empty(), "warnings: {}", warnings(&d));
        let lcscs: BTreeSet<&str> = d.comps.iter().filter_map(|c| c.field("LCSC")).collect();
        assert_eq!(lcscs, BTreeSet::from(["C1525", "C307331", "C_1PCT", "C705627"]));
        // Covering inheritance: C(100nF, voltage = 50V) inherited `C_0402` from `C`
        assert!(d.comps.iter().filter(|c| c.part == "C").all(|c| c.field("footprint") == Some("C_0402")));
    }

    #[test]
    fn post_bom_passive_voltage_rating_and_derating_erc() {
        let bom_src = concat!(
            "use t::C;\n",
            "bom {\n",
            "  C                         { footprint = \"C_0402\"; }\n",
            "  C(100nF)                  { voltage = 16V; LCSC = \"C1525\"; }\n",
            "  C(100nF, voltage = 50V)   { LCSC = \"C307331\"; }\n",
            "}\n",
        );

        // 16V BOM capacitor placed across 5V..20V PD rail and 0V GND fails!
        let bad = match compile_in(
            "  net vsys @ 5V..20V, gnd @ 0V;\n  vsys -- C(100nF) -- gnd;\n  A -- C(100nF, voltage = 50V) -- B;\n",
            bom_src,
            &["footprint", "LCSC"],
        ) {
            Err(e) => e.to_string(),
            Ok(_) => panic!("expected passive voltage rating failure"),
        };
        assert!(bad.contains("up to `20V` across pins") && bad.contains("exceeds rated `voltage = 16V`"), "got: {bad}");

        // 50V capacitor and unfitted 16V capacitor on 20V rail both pass!
        let ok_d = compile_in(
            "  net vsys @ 5V..20V, gnd @ 0V;\n  vsys -- C(100nF, voltage = 50V, near = false) -- gnd;\n  vsys -- C(100nF, fitted = false) -- gnd;\n  A -- C(100nF) -- B;\n",
            bom_src,
            &["footprint", "LCSC"],
        )
        .unwrap();
        assert!(ok_d.warnings.is_empty(), "warnings: {}", warnings(&ok_d));

        // Derating warning when `voltage_derating = 0.8` (15V across 16V cap > 12.8V limit)
        static DERATE_N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("weft-bom-derate-{}-{}", std::process::id(), DERATE_N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("t.weft");
        let bom_path = dir.join("bom.weft");
        std::fs::write(
            &main,
            format!("{PARTS}module Root() {{\n  net v15 @ 15V, gnd @ 0V;\n  v15 -- C(100nF) -- gnd;\n  v15 -- C(100nF, voltage = 50V) -- gnd;\n}}\n"),
        )
        .unwrap();
        std::fs::write(&bom_path, bom_src).unwrap();
        let opts = Options {
            bom: Some(Config { path: bom_path, required: vec!["footprint".into(), "LCSC".into()] }),
            voltage_derating: 0.8,
            ..Default::default()
        };
        let d_derate = compile::compile(&main, None, &opts).unwrap();
        let w = warnings(&d_derate);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(w.contains("exceeds 80% derating of `voltage = 16V` (limit `12.8V`)"), "got: {w}");
    }
}
