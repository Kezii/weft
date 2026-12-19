//! Cursor and text scanners used while a buffer is being edited and may not
//! yet parse: comment/string-aware enclosing block detection, multi-line open
//! calls, member chains, and quick top-level item scans.

use super::Ctx;
use std::path::Path;

pub(crate) fn line_of(text: &str, line: usize) -> &str {
    text.lines().nth(line).unwrap_or("")
}

pub(crate) fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The text before the cursor on its line.
pub(crate) fn prefix(ctx: &Ctx) -> String {
    line_of(ctx.text, ctx.line).chars().take(ctx.col).collect()
}

/// Strips `//` line comments and nested `/* ... */` block comments from text
/// up to the cursor, preserving string literals (as empty `""`) and replacing
/// comments with spaces so line/brace/paren structure stays intact.
fn strip_comments_to_cursor(ctx: &Ctx) -> String {
    let mut out = String::new();
    let mut block_depth = 0usize;
    for (li, line) in ctx.text.lines().enumerate().take(ctx.line + 1) {
        if li > 0 {
            out.push('\n');
        }
        // Weft string literals never span lines, so an unclosed `"` on an
        // earlier line must not swallow comments on subsequent lines.
        let mut in_str = false;
        let chars: Vec<char> = line.chars().collect();
        let end = if li == ctx.line { ctx.col.min(chars.len()) } else { chars.len() };
        let mut i = 0;
        while i < end {
            let c = chars[i];
            if block_depth > 0 {
                if c == '/' && i + 1 < end && chars[i + 1] == '*' {
                    block_depth += 1;
                    out.push_str("  ");
                    i += 2;
                } else if c == '*' && i + 1 < end && chars[i + 1] == '/' {
                    block_depth -= 1;
                    out.push_str("  ");
                    i += 2;
                } else {
                    out.push(' ');
                    i += 1;
                }
            } else if in_str {
                out.push(c);
                if c == '\\' && i + 1 < end {
                    out.push(chars[i + 1]);
                    i += 2;
                } else {
                    if c == '"' {
                        in_str = false;
                    }
                    i += 1;
                }
            } else if c == '"' {
                in_str = true;
                out.push(c);
                i += 1;
            } else if c == '/' && i + 1 < end && chars[i + 1] == '/' {
                break;
            } else if c == '/' && i + 1 < end && chars[i + 1] == '*' {
                block_depth += 1;
                out.push_str("  ");
                i += 2;
            } else {
                out.push(c);
                i += 1;
            }
        }
    }
    out
}

/// Brace depth at the cursor and the top-level item it is in: (keyword, name).
/// Handles line comments, nested `/* ... */` block comments, and strings.
pub(crate) fn enclosing(ctx: &Ctx) -> (usize, Option<(String, String)>) {
    let clean = strip_comments_to_cursor(ctx);
    let mut depth = 0usize;
    let mut item: Option<(String, String)> = None;
    for l in clean.lines() {
        if depth == 0 {
            let t = l.trim_start();
            for kw in ["module", "part", "interface", "netclass", "bom"] {
                if let Some(rest) = t.strip_prefix(kw).filter(|r| r.starts_with(char::is_whitespace) || r.starts_with('{')) {
                    let name: String = rest.trim_start().chars().take_while(|c| is_word(*c)).collect();
                    item = Some((kw.to_string(), name));
                }
            }
        }
        let chars: Vec<char> = l.chars().collect();
        let mut i = 0;
        let mut in_str = false;
        while i < chars.len() {
            let c = chars[i];
            if in_str {
                if c == '\\' {
                    i += 1;
                } else if c == '"' {
                    in_str = false;
                }
            } else if c == '"' {
                in_str = true;
            } else if c == '{' {
                depth += 1;
            } else if c == '}' {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    item = None;
                }
            }
            i += 1;
        }
    }
    (depth, item)
}

/// If the cursor is inside a `module Foo(..., a: |)` port type annotation
/// (single- or multi-line, including `Ns::` paths), returns the typed prefix
/// after the single `:`.
pub(crate) fn module_port_type_prefix(ctx: &Ctx) -> Option<String> {
    let clean = strip_comments_to_cursor(ctx);
    // Walk back from cursor to find an unclosed `(` in a `module Name(` header.
    let open = clean.rfind('(')?;
    let inside = &clean[open + 1..];
    if inside.contains(')') || inside.contains('{') || inside.contains(';') {
        return None;
    }
    let before = clean[..open].trim_end();
    let name_start = before.rfind(|c: char| !is_word(c)).map_or(0, |i| i + 1);
    let mod_kw = before[..name_start].trim_end();
    if !mod_kw.ends_with("module")
        || mod_kw.len() > "module".len() && is_word(mod_kw[..mod_kw.len() - "module".len()].chars().next_back().unwrap_or(' '))
    {
        return None;
    }
    let param = inside.rsplit(',').next().unwrap_or(inside);
    // Find the first single `:` (not `::`) in the current parameter.
    let bytes = param.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b':' {
            if i + 1 < bytes.len() && bytes[i + 1] == b':' {
                i += 2;
                continue;
            }
            return Some(param[i + 1..].trim_start().to_string());
        }
        i += 1;
    }
    None
}

/// If the cursor is inside an unclosed call `Callee(...` (single-line or
/// multi-line within the current statement), returns `(callee, args_before_cursor)`.
pub(crate) fn open_call_context(ctx: &Ctx) -> Option<(String, String)> {
    let clean = strip_comments_to_cursor(ctx);
    let c: Vec<char> = clean.chars().collect();
    // Pre-mark which positions are inside string literals (forward pass).
    let mut in_str = vec![false; c.len()];
    let mut q = false;
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\n' {
            q = false;
            i += 1;
            continue;
        }
        if q {
            in_str[i] = true;
            if c[i] == '\\' && i + 1 < c.len() {
                in_str[i + 1] = true;
                i += 2;
                continue;
            }
            if c[i] == '"' {
                q = false;
            }
        } else if c[i] == '"' {
            q = true;
            in_str[i] = true;
        }
        i += 1;
    }
    let mut depth = 0i32;
    for idx in (0..c.len()).rev() {
        if in_str[idx] {
            continue;
        }
        match c[idx] {
            ';' | '{' | '}' => return None,
            ')' => depth += 1,
            '(' if depth > 0 => depth -= 1,
            '(' => {
                // Skip optional whitespace between callee and `(`
                let mut pos = idx;
                while pos > 0 && c[pos - 1].is_whitespace() {
                    pos -= 1;
                }
                // Scan path segments (`Ident` or `"quoted"`) joined by `::`,
                // stopping at a single `:` (e.g. tight `r1:R(...)`).
                let mut segs_rev: Vec<String> = Vec::new();
                loop {
                    if pos >= 2 && c[pos - 1] == '"' {
                        let mut j = pos - 1;
                        while j > 0 && c[j - 1] != '"' {
                            j -= 1;
                        }
                        if j == 0 {
                            break;
                        }
                        segs_rev.push(c[j..pos - 1].iter().collect());
                        pos = j - 1;
                    } else {
                        let end = pos;
                        while pos > 0 && is_word(c[pos - 1]) {
                            pos -= 1;
                        }
                        if pos == end {
                            break;
                        }
                        segs_rev.push(c[pos..end].iter().collect());
                    }
                    if pos >= 2 && c[pos - 1] == ':' && c[pos - 2] == ':' {
                        pos -= 2;
                        continue;
                    }
                    break;
                }
                if segs_rev.is_empty() {
                    return None;
                }
                segs_rev.reverse();
                let callee = segs_rev.join("::");
                let args: String = c[idx + 1..].iter().collect();
                return Some((callee, args));
            }
            _ => {}
        }
    }
    None
}

/// A member access before the cursor: `u.` -> `(["u"], "", dot)`,
/// `u.i2c.s` -> `(["u", "i2c"], "s", dot)`, `u["D+"].` -> `(["u", "D+"], "", dot)`.
pub(crate) fn member_chain(prefix: &str) -> Option<(Vec<String>, String, usize)> {
    let c: Vec<char> = prefix.chars().collect();
    let mut i = c.len();
    while i > 0 && is_word(c[i - 1]) {
        i -= 1;
    }
    let partial: String = c[i..].iter().collect();
    if i == 0 || c[i - 1] != '.' {
        return None;
    }
    let dot = i - 1;
    i -= 1;
    let mut segs: Vec<String> = Vec::new();
    loop {
        if i >= 2 && c[i - 1] == ']' && c[i - 2] == '"' {
            let mut j = i - 2;
            while j > 0 && c[j - 1] != '"' {
                j -= 1;
            }
            if j < 2 || c[j - 2] != '[' {
                return None;
            }
            segs.push(c[j..i - 2].iter().collect());
            i = j - 2;
            continue; // a bracket follows a word or another bracket directly
        }
        if i >= 2 && c[i - 1] == ']' {
            let mut depth = 1i32;
            let mut j = i - 1;
            while j > 0 && depth > 0 {
                j -= 1;
                match c[j] {
                    ']' => depth += 1,
                    '[' => depth -= 1,
                    _ => {}
                }
            }
            if depth != 0 {
                return None;
            }
            let inner: String = c[j + 1..i - 1].iter().collect();
            let inner_t = inner.trim();
            let tag = if inner_t.starts_with("..") {
                "[..,]"
            } else if inner_t.contains(',') || inner_t.contains("..") {
                "[..]"
            } else {
                "[]"
            };
            segs.push(tag.into());
            i = j;
            continue;
        }
        if i >= 2 && c[i - 1] == ')' {
            let mut depth = 1i32;
            let mut j = i - 1;
            while j > 0 && depth > 0 {
                j -= 1;
                match c[j] {
                    ')' => depth += 1,
                    '(' => depth -= 1,
                    _ => {}
                }
            }
            if depth != 0 {
                return None;
            }
            let end = j;
            while j > 0 && is_word(c[j - 1]) {
                j -= 1;
            }
            let fn_name: String = c[j..end].iter().collect();
            if fn_name != "chunks" || j == 0 || c[j - 1] != '.' {
                return None;
            }
            segs.push("chunks()".into());
            i = j - 1;
            continue;
        }
        let end = i;
        while i > 0 && is_word(c[i - 1]) {
            i -= 1;
        }
        if i == end {
            return None;
        }
        segs.push(c[i..end].iter().collect());
        if i > 0 && c[i - 1] == '.' {
            i -= 1;
            continue;
        }
        break;
    }
    segs.reverse();
    if !segs[0].starts_with(|ch: char| ch.is_alphabetic() || ch == '_') {
        return None;
    }
    Some((segs, partial, dot))
}

/// Inside a string literal that starts after `key = "` (or `key "`)?
/// Returns (typed text, column where it starts).
pub(crate) fn string_after(prefix: &str, key: &str) -> Option<(String, usize)> {
    let c: Vec<char> = prefix.chars().collect();
    let quotes = c.iter().filter(|&&x| x == '"').count();
    if quotes % 2 == 0 {
        return None;
    }
    let q = c.iter().rposition(|&x| x == '"')?;
    let before: String = c[..q].iter().collect();
    let before = before.trim_end();
    let before = before.strip_suffix('=').unwrap_or(before).trim_end();
    let word: String = before.chars().rev().take_while(|x| is_word(*x)).collect::<Vec<_>>().into_iter().rev().collect();
    (word == key).then(|| (c[q + 1..].iter().collect(), q + 1))
}

/// Top-level definitions in a `.weft` file, skipping line/block comments and
/// string literals: returns `(keyword, name)`.
pub(crate) fn file_items(path: &Path) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else { return Vec::new() };
    let mut v = Vec::new();
    let mut block_depth = 0usize;
    for l in text.lines() {
        let mut active = String::new();
        let chars: Vec<char> = l.chars().collect();
        let mut in_str = false;
        let mut i = 0;
        while i < chars.len() {
            if block_depth > 0 {
                if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                    block_depth += 1;
                    i += 2;
                } else if chars[i] == '*' && i + 1 < chars.len() && chars[i + 1] == '/' {
                    block_depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            } else if in_str {
                active.push(chars[i]);
                if chars[i] == '\\' && i + 1 < chars.len() {
                    active.push(chars[i + 1]);
                    i += 2;
                } else {
                    if chars[i] == '"' {
                        in_str = false;
                    }
                    i += 1;
                }
            } else if chars[i] == '"' {
                in_str = true;
                active.push(chars[i]);
                i += 1;
            } else if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
                break;
            } else if chars[i] == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
                block_depth += 1;
                i += 2;
            } else {
                active.push(chars[i]);
                i += 1;
            }
        }
        let trimmed = active.trim_start();
        for kw in ["part", "interface", "module", "netclass"] {
            if let Some(r) = trimmed.strip_prefix(kw).filter(|r| r.starts_with(char::is_whitespace)) {
                let n: String = r.trim_start().chars().take_while(|c| is_word(*c)).collect();
                if !n.is_empty() {
                    v.push((kw.to_string(), n));
                }
            }
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::Options;

    fn ctx<'a>(text: &'a str, line: usize, col: usize, opts: &'a Options) -> Ctx<'a> {
        Ctx { path: Path::new("t.weft"), text, line, col, opts, last_good: None, main: None, loaded: None, designs: None }
    }

    #[test]
    fn enclosing_ignores_nested_block_comments_and_strings() {
        let opts = Options::default();
        let src = "/* outer /* { module Fake { */ still comment */\nmodule Real(a) {\n  /* } */\n  a\n}\n";
        let (depth, item) = enclosing(&ctx(src, 3, 3, &opts));
        assert_eq!(depth, 1);
        assert_eq!(item, Some(("module".into(), "Real".into())));
    }

    #[test]
    fn open_call_context_handles_multiline_calls_and_strings() {
        let opts = Options::default();
        let src = "module Root() {\n  Foo(\n    \"a(b\",\n    x,\n  )\n}\n";
        let (callee, args) = open_call_context(&ctx(src, 3, 6, &opts)).expect("multiline call");
        assert_eq!(callee, "Foo");
        assert!(args.contains("x,"));

        // Tight named chain call `r1:R(` must not include `r1:` in callee
        let tight = "module Root() {\n  a -- r1:R(10k, \n}\n";
        let (callee2, _) = open_call_context(&ctx(tight, 1, 17, &opts)).expect("tight named call");
        assert_eq!(callee2, "R");

        // Quoted path segment `kicad::"74xx"::HC00(`
        let quoted = "module Root() {\n  kicad::\"74xx\"::HC00(\n}\n";
        let (callee3, _) = open_call_context(&ctx(quoted, 1, 22, &opts)).expect("quoted path call");
        assert_eq!(callee3, "kicad::74xx::HC00");
    }

    #[test]
    fn module_port_type_prefix_handles_ns_and_multiline() {
        let opts = Options::default();
        assert_eq!(module_port_type_prefix(&ctx("module Foo(a: ", 0, 14, &opts)), Some(String::new()));
        assert_eq!(module_port_type_prefix(&ctx("module Foo(a: Ns::", 0, 18, &opts)), Some("Ns::".into()));
        assert_eq!(module_port_type_prefix(&ctx("module Foo(a: Ns::I", 0, 19, &opts)), Some("Ns::I".into()));
        let multi = "module Foo(\n  x,\n  a: Ns::\n) {}\n";
        assert_eq!(module_port_type_prefix(&ctx(multi, 2, 10, &opts)), Some("Ns::".into()));
    }

    #[test]
    fn file_items_ignores_block_comment_marker_inside_strings() {
        let p = std::env::temp_dir().join(format!("weft_scan_test_{}.weft", std::process::id()));
        std::fs::write(
            &p,
            "part A = kicad \"X:A\" { desc = \"a/*b\"; }\n/* part Hidden = kicad \"X:H\" {} */\n  part\tB = kicad \"X:B\" {}\n",
        )
        .unwrap();
        let items = file_items(&p);
        let _ = std::fs::remove_file(&p);
        assert_eq!(items, vec![("part".into(), "A".into()), ("part".into(), "B".into())]);
    }
}
