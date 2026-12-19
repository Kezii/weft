//! Code actions: the text edits behind the quick fixes of the language server.
//!
//! The diagnostics carry what to fix as data (`parse::Fix`, set where the
//! error is made); this module turns it into insertions:
//! - a name that is not defined: the modules that define it, and a `use` line
//!   for each (`use_candidates`, `add_use`),
//! - parts that lack a field `[bom] required` asks for: entries for the BOM
//!   file, with the `use` of their parts (`bom_edits`).
//!
//! Everything works on the text and its syntax tree, in the style of the file:
//! a new `use` goes after the last one, or into the `{...}` of a `use` of the
//! same file; entries go before the closing `}` of the last `bom` block.

use crate::compile::Options;
use crate::diag::{Fix, Loc};
use crate::home;
use crate::ide;
use crate::lex::is_ident;
use crate::parse::{Item, UseKind};
use std::path::{Path, PathBuf};

/// An insertion: 0-based line, column in characters.
#[derive(Debug, PartialEq)]
pub struct Ins {
    pub line: usize,
    pub col: usize,
    pub text: String,
}

/// A path segment as written: strings for what is not an identifier.
fn seg(s: &str) -> String {
    if is_ident(s) { s.to_string() } else { format!("\"{s}\"") }
}

fn show(p: &[String]) -> String {
    p.iter().map(|s| seg(s)).collect::<Vec<_>>().join("::")
}

/// The `use` line that brings `item` (or the whole file) of `module` in.
pub fn use_line(module: &[String], item: Option<&str>) -> String {
    match item {
        Some(i) => format!("use {}::{};", show(module), seg(i)),
        None => format!("use {};", show(module)),
    }
}

// ---------------------------------------------------------------- positions

fn offset(chars: &[char], line1: usize, col1: usize) -> usize {
    let mut off = 0;
    for _ in 1..line1 {
        match chars[off..].iter().position(|&c| c == '\n') {
            Some(i) => off += i + 1,
            None => return chars.len(),
        }
    }
    (off + col1.saturating_sub(1)).min(chars.len())
}

fn pos(chars: &[char], off: usize) -> (usize, usize) {
    let before = &chars[..off];
    let line = before.iter().filter(|&&c| c == '\n').count();
    let col = before.iter().rev().take_while(|&&c| c != '\n').count();
    (line, col)
}

/// The `;` that ends the statement starting at `start`, skipping strings and comments.
fn stmt_end(chars: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    while i < chars.len() {
        match chars[i] {
            ';' => return Some(i),
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                let mut depth = 1usize;
                while i < chars.len() && depth > 0 {
                    if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                        depth += 1;
                        i += 2;
                    } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// The `}` that closes the `{` after `start`, skipping strings and comments.
fn block_end(chars: &[char], start: usize) -> Option<usize> {
    let (mut i, mut depth) = (start, 0usize);
    while i < chars.len() {
        match chars[i] {
            '"' => {
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'/') => {
                while i < chars.len() && chars[i] != '\n' {
                    i += 1;
                }
            }
            '/' if chars.get(i + 1) == Some(&'*') => {
                i += 2;
                while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                    i += 1;
                }
                i += 1;
            }
            '{' => depth += 1,
            '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Appends `s` as new lines at the end of the text.
fn append(text: &str, s: &str) -> Ins {
    let chars: Vec<char> = text.chars().collect();
    let (line, col) = pos(&chars, chars.len());
    let lead = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
    Ins { line, col, text: format!("{lead}{s}") }
}

// ---------------------------------------------------------------- use

type Use<'a> = (&'a crate::parse::Path, &'a UseKind, &'a Loc);

fn uses(items: &[Item]) -> Vec<Use<'_>> {
    items
        .iter()
        .filter_map(|i| match i {
            Item::Use { path, kind, loc, .. } => Some((path, kind, loc)),
            _ => None,
        })
        .collect()
}

/// A `use` that brings `item` of `module` in: what to call it here
/// (`R`, an alias, `Device::R`).
fn alias_for(items: &[Item], module: &[String], item: &str) -> Option<String> {
    for (p, kind, _) in uses(items) {
        let hit = match kind {
            UseKind::Names(names) if p.segs == module => names.iter().find(|(n, _)| n.text == item).map(|(_, a)| a.text.clone()),
            UseKind::Name(a) if p.segs.len() == module.len() + 1 && p.segs[..module.len()] == *module && p.segs[module.len()] == item => {
                Some(a.text.clone())
            }
            UseKind::Glob if p.segs == module => Some(item.to_string()),
            UseKind::Name(a) if p.segs == module => Some(format!("{}::{item}", a.text)),
            _ => None,
        };
        if hit.is_some() {
            return hit;
        }
    }
    None
}

/// Insertion into an existing `use module::{...};` list, handling empty `{}` and
/// trailing commas cleanly.
fn insert_into_braces(chars: &[char], start: usize, items_text: &str) -> Option<Ins> {
    let semi = stmt_end(chars, start)?;
    let close = (start..semi).rev().find(|&i| chars[i] == '}')?;
    let mut at = close;
    while at > start && chars[at - 1].is_whitespace() {
        at -= 1;
    }
    let prefix = match at.checked_sub(1).map(|i| chars[i]) {
        Some('{') => "",
        Some(',') => " ",
        _ => ", ",
    };
    let (line, col) = pos(chars, at);
    Some(Ins { line, col, text: format!("{prefix}{items_text}") })
}

/// Insertion of one or more `use` lines after the last existing `use`, or after
/// leading comments when the file has no `use` yet.
fn insert_use_lines(text: &str, chars: &[char], all: &[(&crate::parse::Path, &UseKind, &Loc)], lines_to_add: &[String]) -> Ins {
    let joined = lines_to_add.join("\n");
    let last = all.iter().filter_map(|(_, _, loc)| stmt_end(chars, offset(chars, loc.line, loc.col))).max();
    if let Some(semi) = last {
        let (l, _) = pos(chars, semi);
        if l == chars.iter().filter(|&&c| c == '\n').count() {
            // the last line has no newline
            let (el, ec) = pos(chars, chars.len());
            return Ins { line: el, col: ec, text: format!("\n{joined}") };
        }
        return Ins { line: l + 1, col: 0, text: format!("{joined}\n") };
    }
    // no `use` yet: after the leading comments and blank lines
    let lines: Vec<&str> = text.lines().collect();
    match lines.iter().position(|l| !l.trim().is_empty() && !l.trim_start().starts_with("//")) {
        Some(i) => Ins { line: i, col: 0, text: format!("{joined}\n\n") },
        None => append(text, &format!("{joined}\n")),
    }
}

/// Where and what to insert to bring `item` (or the whole file) of `module`
/// in: into the braces of a `use` of the same file, else a new line after the
/// last `use`, else at the top (after the leading comments).
pub fn add_use(text: &str, path: &Path, module: &[String], item: Option<&str>) -> Ins {
    let items = ide::parse(path, text);
    let chars: Vec<char> = text.chars().collect();
    let all = uses(&items);
    if let Some(it) = item {
        for (p, kind, loc) in &all {
            if p.segs == module
                && matches!(kind, UseKind::Names(_))
                && let Some(ins) = insert_into_braces(&chars, offset(&chars, loc.line, loc.col), &seg(it))
            {
                return ins;
            }
        }
    }
    insert_use_lines(text, &chars, &all, &[use_line(module, item)])
}

// ---------------------------------------------------------------- bom

/// What a field name or a value looks like in an entry.
fn value_text(v: &str) -> String {
    let bare = !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.') && !v.starts_with('.') && !v.ends_with('.');
    if bare { v.to_string() } else { format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")) }
}

/// Finds an existing `BomEntry` in `items` that already matches `(part_name, value)`.
fn find_bom_entry<'a>(items: &'a [Item], part_name: &str, value: Option<&str>) -> Option<&'a crate::parse::BomEntry> {
    let want_val = value.map(crate::bom::value_key);
    for it in items {
        let Item::Bom(b) = it else { continue };
        for e in &b.entries {
            let entry_part = show(&e.part.segs);
            let entry_val = e.value.as_deref().map(crate::bom::value_key);
            if entry_part == part_name && entry_val == want_val {
                return Some(e);
            }
        }
    }
    None
}

/// The edits that add an entry (or missing fields to an existing matching
/// entry) to the BOM file's text for each `BomEntry` fix (other fixes are
/// ignored): their `use`s, then the entries, one per group, with the missing
/// fields empty for the user to fill in.
pub fn bom_edits(text: &str, path: &Path, fixes: &[Fix]) -> Vec<Ins> {
    let items = ide::parse(path, text);
    let chars: Vec<char> = text.chars().collect();
    let mut new_uses: Vec<(Vec<String>, String)> = Vec::new();
    let mut entries: Vec<String> = Vec::new();
    let mut out: Vec<Ins> = Vec::new();
    for f in fixes {
        let Fix::BomEntry { part, file, value, missing } = f else { continue };
        let module: Vec<String> = file.split("::").map(str::to_string).collect();
        let name = alias_for(&items, &module, part).unwrap_or_else(|| {
            if !new_uses.iter().any(|(m, i)| *m == module && i == part) {
                new_uses.push((module.clone(), part.clone()));
            }
            part.clone()
        });
        let name = if name.contains("::") { name } else { seg(&name) };
        // If an entry for this (part, value) already exists in bom.weft, add
        // only the missing fields to it rather than creating a duplicate entry
        // that would fail compilation with an ambiguity error.
        if let Some(existing) = find_bom_entry(&items, &name, value.as_deref()) {
            let need: Vec<String> = missing
                .iter()
                .filter(|m| !existing.fields.iter().any(|(k, _)| k.text == **m))
                .map(|m| format!("{} = \"\";", seg(m)))
                .collect();
            if !need.is_empty()
                && let Some(c) = block_end(&chars, offset(&chars, existing.loc.line, existing.loc.col))
            {
                let (line, col) = pos(&chars, c);
                let alone = chars[c - col..c].iter().all(|ch| ch.is_whitespace());
                if alone {
                    let indent = if col >= 2 { " ".repeat(col + 2) } else { "    ".to_string() };
                    let block: String = need.iter().map(|s| format!("{indent}{s}\n")).collect();
                    out.push(Ins { line, col: 0, text: block });
                } else {
                    let lead = if c > 0 && chars[c - 1].is_whitespace() { "" } else { " " };
                    out.push(Ins { line, col, text: format!("{lead}{} ", need.join(" ")) });
                }
            }
            continue;
        }
        let head = match value {
            Some(v) => format!("{name}({})", value_text(v)),
            None => name,
        };
        let fields: Vec<String> = missing.iter().map(|m| format!("{} = \"\";", seg(m))).collect();
        entries.push(format!("  {head} {{ {} }}", fields.join(" ")));
    }
    if entries.is_empty() && out.is_empty() {
        return Vec::new();
    }
    let block_text = |entries: &[String]| format!("bom {{\n{}\n}}\n", entries.join("\n"));
    if text.trim().is_empty() {
        let mut s: String = new_uses.iter().map(|(m, i)| use_line(m, Some(i)) + "\n").collect();
        if !s.is_empty() {
            s.push('\n');
        }
        s.push_str(&block_text(&entries));
        return vec![Ins { line: 0, col: 0, text: s }];
    }
    // Group new uses by module so multiple additions never emit colliding edits
    // at the same offset.
    let all = uses(&items);
    let mut by_mod: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for (m, it) in new_uses {
        match by_mod.iter_mut().find(|(k, _)| *k == m) {
            Some((_, v)) => v.push(it),
            None => by_mod.push((m, vec![it])),
        }
    }
    let mut standalone_uses: Vec<String> = Vec::new();
    for (m, its) in by_mod {
        let mut merged = false;
        for (p, kind, loc) in &all {
            if p.segs == m && matches!(kind, UseKind::Names(_)) {
                let joined = its.iter().map(|i| seg(i)).collect::<Vec<_>>().join(", ");
                if let Some(ins) = insert_into_braces(&chars, offset(&chars, loc.line, loc.col), &joined) {
                    out.push(ins);
                    merged = true;
                    break;
                }
            }
        }
        if !merged {
            if its.len() == 1 {
                standalone_uses.push(use_line(&m, Some(&its[0])));
            } else {
                let list = its.iter().map(|i| seg(i)).collect::<Vec<_>>().join(", ");
                standalone_uses.push(format!("use {}::{{{list}}};", show(&m)));
            }
        }
    }
    if !standalone_uses.is_empty() {
        out.push(insert_use_lines(text, &chars, &all, &standalone_uses));
    }
    if !entries.is_empty() {
        let close = items.iter().rev().find_map(|it| match it {
            Item::Bom(b) => block_end(&chars, offset(&chars, b.loc.line, b.loc.col)),
            _ => None,
        });
        match close {
            Some(c) => {
                let (line, col) = pos(&chars, c);
                let alone = chars[c - col..c].iter().all(|ch| ch.is_whitespace());
                if alone {
                    out.push(Ins { line, col: 0, text: entries.iter().map(|e| format!("{e}\n")).collect() });
                } else {
                    out.push(Ins { line, col, text: format!("\n{}\n", entries.join("\n")) });
                }
            }
            None => {
                let lead = if text.ends_with("\n\n") { "" } else { "\n" };
                out.push(append(text, &format!("{lead}{}", block_text(&entries))));
            }
        }
    }
    out
}

// ---------------------------------------------------------------- candidates

/// A file a `use` can name: its path, and the file.
type Module = (Vec<String>, PathBuf);

/// Every file a `use` can bring in, other than `except`: the project's
/// (below `root`), the standard library, the project's KiCad libraries, and
/// the KiCad libraries converted so far.
fn modules(root: &Path, except: &[&Path], opts: &Options) -> Vec<Module> {
    fn walk(dir: &Path, rel: &mut Vec<String>, out: &mut Vec<Module>, depth: usize) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                if depth < 4 && !name.starts_with('.') && name != "target" {
                    rel.push(name);
                    walk(&p, rel, out, depth + 1);
                    rel.pop();
                }
            } else if p.extension().is_some_and(|x| x == "weft")
                && let Some(stem) = p.file_stem()
            {
                let mut m = rel.clone();
                m.push(stem.to_string_lossy().into_owned());
                out.push((m, p));
            }
        }
    }
    let mut v = Vec::new();
    walk(root, &mut Vec::new(), &mut v, 0);
    v.retain(|(_, p)| !except.iter().any(|e| p.canonicalize().unwrap_or(p.clone()) == *e));
    for n in home::std_names() {
        if let Ok(f) = home::std_file(n) {
            v.push((vec!["std".into(), n.into()], f));
        }
    }
    for (lib, sym) in &opts.libs {
        if let Ok(f) = home::local_lib(lib, sym) {
            v.push((vec!["kicad".into(), lib.clone()], f));
        }
    }
    if let Ok(rd) = std::fs::read_dir(home::home().join("kicad")) {
        let mut libs: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "weft")).collect();
        libs.sort();
        for p in libs {
            let stem = p.file_stem().unwrap_or_default().to_string_lossy().into_owned();
            if !opts.libs.contains_key(&stem) {
                v.push((vec!["kicad".into(), stem], p));
            }
        }
    }
    v
}

/// The files that define `name` (a part, interface or module): the paths to
/// `use`.
pub fn defining(root: &Path, except: &[&Path], opts: &Options, name: &str) -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> = modules(root, except, opts)
        .into_iter()
        .filter(|(_, f)| ide::file_items(f).iter().any(|(_, n)| n == name))
        .map(|(m, _)| m)
        .collect();
    v.truncate(10);
    v
}

/// The files called `ns` (the last segment of their path): `use` them as a
/// namespace.
pub fn named(root: &Path, except: &[&Path], opts: &Options, ns: &str) -> Vec<Vec<String>> {
    let mut v: Vec<Vec<String>> =
        modules(root, except, opts).into_iter().map(|(m, _)| m).filter(|m| m.last().is_some_and(|l| l == ns)).collect();
    v.truncate(10);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply_ins(src: &str, mut edits: Vec<Ins>) -> String {
        edits.sort_by_key(|e| std::cmp::Reverse((e.line, e.col)));
        let mut lines: Vec<String> = src.split('\n').map(str::to_string).collect();
        for e in edits {
            if let Some(l) = lines.get_mut(e.line) {
                let c: Vec<char> = l.chars().collect();
                let col = e.col.min(c.len());
                *l = format!("{}{}{}", c[..col].iter().collect::<String>(), e.text, c[col..].iter().collect::<String>());
            }
        }
        lines.join("\n")
    }

    #[test]
    fn add_use_handles_empty_braces_and_trailing_comma() {
        let p = Path::new("t.weft");
        let empty = "use kicad::Device::{};\n";
        let got = apply_ins(empty, vec![add_use(empty, p, &["kicad".into(), "Device".into()], Some("R"))]);
        assert_eq!(got, "use kicad::Device::{R};\n");

        let trailing = "use kicad::Device::{C,};\n";
        let got = apply_ins(trailing, vec![add_use(trailing, p, &["kicad".into(), "Device".into()], Some("R"))]);
        assert_eq!(got, "use kicad::Device::{C, R};\n");
    }

    #[test]
    fn bom_edits_merges_into_existing_entry_and_groups_uses() {
        let p = Path::new("bom.weft");
        let src = "use kicad::Device::R;\n\nbom {\n  R(10k) { footprint = \"0402\"; }\n}\n";
        let fixes =
            vec![Fix::BomEntry { part: "R".into(), file: "kicad::Device".into(), value: Some("10k".into()), missing: vec!["LCSC".into()] }];
        let got = apply_ins(src, bom_edits(src, p, &fixes));
        assert_eq!(got.matches("R(10k)").count(), 1, "must not duplicate existing entry:\n{got}");
        assert!(got.contains("LCSC = \"\";"), "{got}");
        assert!(crate::parse::parse_file(&got, "bom.weft").is_ok(), "result must parse:\n{got}");

        // Multiple new uses from the same module into an existing brace list produce one clean edit.
        let src2 = "use kicad::Device::{L};\n\nbom {\n}\n";
        let fixes2 = vec![
            Fix::BomEntry { part: "R".into(), file: "kicad::Device".into(), value: Some("10k".into()), missing: vec!["footprint".into()] },
            Fix::BomEntry { part: "C".into(), file: "kicad::Device".into(), value: Some("1uF".into()), missing: vec!["footprint".into()] },
        ];
        let got2 = apply_ins(src2, bom_edits(src2, p, &fixes2));
        assert!(got2.starts_with("use kicad::Device::{L, R, C};\n"), "{got2}");
        assert!(crate::parse::parse_file(&got2, "bom.weft").is_ok(), "result must parse:\n{got2}");
    }
}
