//! The project BOM file (`bom.csv`): manufacturing data kept out of the source.
//!
//! One row per **group** = (weft part, value): thirty `C(100nF)` are one row.
//!
//! ```csv
//! part,value,qty,refs,footprint,LCSC
//! C,100nF,4,C1 C2 C5 C7,Capacitor_SMD:C_0402_1005Metric,C1525
//! C,22uF,2,C3 C4,Capacitor_SMD:C_0805_2012Metric,
//! ```
//!
//! - `part`, `value`: the key. `qty`, `refs`: written by the compiler, for
//!   reading only.
//! - Every other column is a part field (`footprint`, `LCSC`, `MPN`, ...): its
//!   cells are copied onto every component of the group, so they reach the
//!   KiCad schematic.
//! - The source wins over the file. When every component of a group gets the
//!   field from the source (`part R0402 = R { footprint = ...; }`), the cell
//!   is a copy that the compiler rewrites: change it in the source. When only
//!   some do (`C(100nF, footprint = ...)` once), the cell applies to the others.
//! - Every compilation that writes (`weft build`, `weft check`) merges the file:
//!   new groups get a row with empty cells (the holes to fill), rows are sorted,
//!   columns from `[bom] columns` in Weft.toml are added. Cells written by hand
//!   are never lost: a row whose group no longer exists stays, with `qty` 0, as
//!   long as it holds something; an unknown column stays as a field.

use crate::elab::Design;
use crate::parse::Error;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

pub struct Config {
    pub path: PathBuf,
    /// Columns that must exist (`[bom] columns`), after `footprint`.
    pub columns: Vec<String>,
    /// Write the merged file back (build, check) or only read it (test, ir).
    pub write: bool,
}

const KEY: [&str; 2] = ["part", "value"];
const DERIVED: [&str; 2] = ["qty", "refs"];

type Key = (String, String);

struct Row {
    cells: BTreeMap<String, String>,
}

/// Merges the BOM file with the design: fills the components' fields from it
/// and, with `cfg.write`, rewrites it.
pub fn apply(d: &mut Design, cfg: &Config) -> Result<(), Error> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let file = cfg.path.strip_prefix(&cwd).unwrap_or(&cfg.path).display().to_string();
    let err = |line: usize, m: String| Error::bare(format!("{file}:{line}: {m}"));

    // ---- read
    let (header, rows) = if cfg.path.exists() {
        let text = std::fs::read_to_string(&cfg.path).map_err(|e| Error::bare(format!("{file}: {e}")))?;
        read_csv(&text).map_err(|(l, m)| err(l, m))?
    } else {
        (Vec::new(), Vec::new())
    };
    if !header.is_empty() {
        for k in KEY {
            if !header.iter().any(|h| h == k) {
                return Err(err(1, format!("missing column `{k}`")));
            }
        }
        let mut seen = BTreeSet::new();
        for h in &header {
            if h.is_empty() || !seen.insert(h) {
                return Err(err(1, format!("empty or repeated column name `{h}`")));
            }
        }
    }
    let mut old: BTreeMap<Key, Row> = BTreeMap::new();
    for (line, cells) in rows {
        let mut row = Row { cells: BTreeMap::new() };
        for (h, v) in header.iter().zip(cells) {
            row.cells.insert(h.clone(), v.trim().to_string());
        }
        let cell = |k: &str| row.cells.get(k).cloned().unwrap_or_default();
        let key = (cell("part"), cell("value"));
        if key.0.is_empty() {
            return Err(err(line, "empty `part`".into()));
        }
        if old.insert(key.clone(), row).is_some() {
            return Err(err(line, format!("group `{} {}` listed twice", key.0, key.1)));
        }
    }

    // ---- columns: key, derived, footprint, [bom] columns, then the file's own
    let mut columns: Vec<String> = KEY.iter().chain(&DERIVED).map(|s| s.to_string()).collect();
    for c in std::iter::once(&"footprint".to_string()).chain(&cfg.columns).chain(&header) {
        if !columns.contains(c) {
            columns.push(c.clone());
        }
    }
    let editable: Vec<String> = columns[KEY.len() + DERIVED.len()..].to_vec();

    // ---- groups
    let mut groups: BTreeMap<Key, Vec<usize>> = BTreeMap::new();
    for (i, c) in d.comps.iter().enumerate() {
        let key = (c.part.clone(), c.field("value").unwrap_or("").to_string());
        groups.entry(key).or_default().push(i);
    }
    let mut new: BTreeMap<Key, Row> = BTreeMap::new();
    let mut holes: BTreeMap<&str, usize> = BTreeMap::new();
    for (key, members) in &groups {
        let mut refs: Vec<String> = members.iter().map(|&i| d.comps[i].ref_.clone()).collect();
        refs.sort_by_key(|r| ref_order(r));
        let mut row = Row { cells: BTreeMap::new() };
        row.cells.insert("part".into(), key.0.clone());
        row.cells.insert("value".into(), key.1.clone());
        row.cells.insert("qty".into(), members.len().to_string());
        row.cells.insert("refs".into(), refs.join(" "));
        for col in &editable {
            // Source first, then the cell. The cell is a copy of the source when
            // every component of the group sets the field to the same value.
            let fixed: BTreeSet<&str> = members.iter().filter_map(|&i| d.comps[i].field(col)).collect();
            let all_fixed = members.iter().all(|&i| d.comps[i].field(col).is_some());
            let cell = if all_fixed && fixed.len() == 1 {
                fixed.into_iter().next().unwrap().to_string()
            } else {
                old.get(key).and_then(|r| r.cells.get(col)).cloned().unwrap_or_default()
            };
            if cell.is_empty() && !all_fixed {
                *holes.entry(col.as_str()).or_default() += 1;
            }
            for &i in members {
                if !cell.is_empty() && d.comps[i].field(col).is_none() {
                    d.comps[i].set_field(col, &cell);
                }
            }
            row.cells.insert(col.clone(), cell);
        }
        new.insert(key.clone(), row);
    }
    if !holes.is_empty() {
        let list: Vec<String> = holes.iter().map(|(c, n)| format!("{c} {n}")).collect();
        eprintln!("warning: {file}: groups with empty cells: {} (of {} groups)", list.join(", "), groups.len());
    }
    if !cfg.write {
        return Ok(());
    }

    // ---- rows of groups that are gone: kept while they hold something
    let mut stale: Vec<Row> = Vec::new();
    for (key, mut row) in old {
        if new.contains_key(&key) || editable.iter().all(|c| row.cells.get(c).is_none_or(|v| v.is_empty())) {
            continue;
        }
        row.cells.insert("qty".into(), "0".into());
        row.cells.insert("refs".into(), String::new());
        stale.push(row);
    }

    // ---- write
    let mut out = csv_line(columns.iter().map(String::as_str));
    for row in new.values().chain(&stale) {
        out.push_str(&csv_line(columns.iter().map(|c| row.cells.get(c).map_or("", String::as_str))));
    }
    let current = std::fs::read_to_string(&cfg.path).unwrap_or_default();
    if current != out {
        std::fs::write(&cfg.path, &out).map_err(|e| Error::bare(format!("{file}: {e}")))?;
        eprintln!("   updated {file}");
    }
    Ok(())
}

/// The cells of the row (part, value), for the language server's hover.
pub fn row(path: &std::path::Path, part: &str, value: &str) -> Option<Vec<(String, String)>> {
    let text = std::fs::read_to_string(path).ok()?;
    let (header, rows) = read_csv(&text).ok()?;
    let col = |name: &str| header.iter().position(|h| h == name);
    let (p, v) = (col("part")?, col("value")?);
    let cells = rows.into_iter().map(|(_, r)| r).find(|r| {
        r.get(p).map(|s| s.trim()) == Some(part) && r.get(v).map(|s| s.trim()) == Some(value)
    })?;
    Some(header.into_iter().zip(cells).map(|(h, c)| (h, c.trim().to_string())).collect())
}

/// The file with parts renamed (old name -> new name) in the `part` column,
/// for the language server's rename. None if nothing changes or the file does
/// not read.
pub fn rename_parts(text: &str, map: &BTreeMap<String, String>) -> Option<String> {
    let (header, rows) = read_csv(text).ok()?;
    let p = header.iter().position(|h| h == "part")?;
    let mut out = csv_line(header.iter().map(String::as_str));
    let mut changed = false;
    for (_, mut r) in rows {
        if let Some(new) = r.get(p).and_then(|c| map.get(c.trim())) {
            r[p] = new.clone();
            changed = true;
        }
        r.resize(header.len(), String::new());
        out.push_str(&csv_line(r.iter().map(|c| c.trim())));
    }
    changed.then_some(out)
}

/// R2 before R10.
pub(crate) fn ref_order(r: &str) -> (String, usize) {
    let digits = r.len() - r.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let (p, n) = r.split_at(r.len() - digits);
    (p.to_string(), n.parse().unwrap_or(0))
}

// ---------------------------------------------------------------- CSV (RFC 4180)

fn csv_line<'a>(cells: impl Iterator<Item = &'a str>) -> String {
    let cells: Vec<String> = cells
        .map(|c| {
            if c.contains([',', '"', '\n', '\r']) || c != c.trim() {
                format!("\"{}\"", c.replace('"', "\"\""))
            } else {
                c.to_string()
            }
        })
        .collect();
    cells.join(",") + "\n"
}

/// Header and rows (with their line numbers). The separator is the one of the
/// header (`,`, `;` or tab), since spreadsheets save with the locale's one.
#[allow(clippy::type_complexity)]
fn read_csv(text: &str) -> Result<(Vec<String>, Vec<(usize, Vec<String>)>), (usize, String)> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let first = text.lines().next().unwrap_or("");
    let sep = [',', ';', '\t'].into_iter().find(|&c| first.contains(c)).unwrap_or(',');
    let mut records: Vec<(usize, Vec<String>)> = Vec::new();
    let (mut line, mut start) = (1, 1);
    let mut rec: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if cell.is_empty() => quoted = true,
            '\n' if quoted => {
                line += 1;
                cell.push('\n');
            }
            '\r' if !quoted => {}
            '\n' => {
                rec.push(std::mem::take(&mut cell));
                records.push((start, std::mem::take(&mut rec)));
                line += 1;
                start = line;
            }
            c if c == sep && !quoted => rec.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    if quoted {
        return Err((start, "unterminated quoted cell".into()));
    }
    if !cell.is_empty() || !rec.is_empty() {
        rec.push(cell);
        records.push((start, rec));
    }
    records.retain(|(_, r)| r.iter().any(|c| !c.trim().is_empty()));
    let mut it = records.into_iter();
    let header: Vec<String> = it.next().map(|(_, h)| h.into_iter().map(|c| c.trim().to_string()).collect()).unwrap_or_default();
    let mut rows = Vec::new();
    for (l, r) in it {
        if r.len() > header.len() {
            return Err((l, format!("{} cells, but the header has {} columns", r.len(), header.len())));
        }
        rows.push((l, r));
    }
    Ok((header, rows))
}
