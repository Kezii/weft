//! Lexer: Rust's own token rules (`rustc_lexer`, the lexer of rustc and
//! rust-analyzer), grouped into token trees like a macro sees them.
//!
//! Unlike `proc_macro2` (used before), it never gives up: an unterminated string, an
//! unbalanced delimiter or an invalid number is reported and lexing goes on,
//! so that a file being edited still yields a tree for the parser (and the
//! language server). A file without lexical errors is exactly what `rustc`
//! accepts as the input of a macro.

use crate::diag::{Error, Loc, Span};
use ra_ap_rustc_lexer::{self as rl, Base, LiteralKind, TokenKind};
use rustc_literal_escaper::{EscapeError, Mode};
use std::fmt;
use std::sync::Arc;

/// Whether `s` is a plain weft identifier (does not need quoting).
pub fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|ch| ch.is_alphabetic() || ch == '_') && c.all(|ch| ch.is_alphanumeric() || ch == '_')
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Delim {
    Paren,
    Brace,
    Bracket,
}

impl Delim {
    pub fn open(self) -> char {
        match self {
            Delim::Paren => '(',
            Delim::Brace => '{',
            Delim::Bracket => '[',
        }
    }
}

/// Joint: immediately followed by another punctuation character (`--`, `::`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Spacing {
    Alone,
    Joint,
}

#[derive(Clone, Debug)]
pub enum TT {
    Ident(String, Loc),
    /// Source text: strings with their quotes, numbers with their suffix.
    Literal(String, Loc),
    Punct(char, Spacing, Loc),
    /// Delimiter, contents, location of the opening and of the closing delimiter.
    Group(Delim, Vec<TT>, Loc, Loc),
}

impl TT {
    pub fn loc(&self) -> &Loc {
        match self {
            TT::Ident(_, l) | TT::Literal(_, l) | TT::Punct(_, _, l) | TT::Group(_, _, l, _) => l,
        }
    }
}

impl Drop for TT {
    fn drop(&mut self) {
        // Iterative drop so deeply nested groups (e.g. tens of thousands of `[`)
        // cannot overflow the stack.
        let TT::Group(_, toks, _, _) = self else { return };
        if toks.is_empty() {
            return;
        }
        let mut stack = vec![std::mem::take(toks)];
        while let Some(v) = stack.pop() {
            for mut t in v {
                if let TT::Group(_, inner, _, _) = &mut t
                    && !inner.is_empty()
                {
                    stack.push(std::mem::take(inner));
                }
            }
        }
    }
}

impl fmt::Display for TT {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            TT::Ident(s, _) | TT::Literal(s, _) => write!(f, "{s}"),
            TT::Punct(c, _, _) => write!(f, "{c}"),
            TT::Group(d, ..) => write!(f, "{}", d.open()),
        }
    }
}

fn punct(k: TokenKind) -> Option<char> {
    use TokenKind::*;
    Some(match k {
        Semi => ';',
        Comma => ',',
        Dot => '.',
        At => '@',
        Pound => '#',
        Tilde => '~',
        Question => '?',
        Colon => ':',
        Dollar => '$',
        Eq => '=',
        Bang => '!',
        Lt => '<',
        Gt => '>',
        Minus => '-',
        And => '&',
        Or => '|',
        Plus => '+',
        Star => '*',
        Slash => '/',
        Caret => '^',
        Percent => '%',
        _ => return None,
    })
}

/// The checks rustc makes on a well-formed literal token: digits valid in
/// their base, escapes, one character in a character literal. `body` is the
/// literal without its suffix.
fn check_literal(kind: LiteralKind, body: &str) -> Option<String> {
    let quoted = |prefix: usize, quote: char| {
        let b = &body[prefix..];
        let hashes = b.len() - b.trim_start_matches('#').len();
        let b = &b[hashes..];
        b.strip_prefix(quote).and_then(|b| b.strip_suffix(&"#".repeat(hashes))).and_then(|b| b.strip_suffix(quote)).unwrap_or("")
    };
    let (mode, src) = match kind {
        LiteralKind::Int { base, .. } => {
            let (radix, name) = match base {
                Base::Binary => (2, "binary"),
                Base::Octal => (8, "octal"),
                _ => return None,
            };
            return body[2..]
                .chars()
                .find(|c| *c != '_' && !c.is_digit(radix))
                .map(|c| format!("invalid digit `{c}` in a {name} number (`0b`/`0o` start binary/octal numbers)"));
        }
        LiteralKind::Float { base, .. } => {
            return (base != Base::Decimal).then(|| "a binary, octal or hex number cannot have a fraction".to_string());
        }
        LiteralKind::Char { .. } => (Mode::Char, quoted(0, '\'')),
        LiteralKind::Byte { .. } => (Mode::Byte, quoted(1, '\'')),
        LiteralKind::Str { .. } => (Mode::Str, quoted(0, '"')),
        LiteralKind::ByteStr { .. } => (Mode::ByteStr, quoted(1, '"')),
        LiteralKind::CStr { .. } => (Mode::CStr, quoted(1, '"')),
        LiteralKind::RawStr { .. } => (Mode::RawStr, quoted(1, '"')),
        LiteralKind::RawByteStr { .. } => (Mode::RawByteStr, quoted(2, '"')),
        LiteralKind::RawCStr { .. } => (Mode::RawCStr, quoted(2, '"')),
    };
    let mut err = None;
    rustc_literal_escaper::check_for_errors(src, mode, |_, e| {
        if err.is_none() && e.is_fatal() {
            err = Some(e);
        }
    });
    err.map(|e| {
        match e {
            EscapeError::MoreThanOneChar => "a character literal holds one character: use \"...\" for text",
            EscapeError::ZeroChars => "empty character literal",
            EscapeError::InvalidEscape => "unknown escape: valid ones are \\n \\r \\t \\\\ \\0 \\' \\\" \\x.. \\u{..}",
            _ => "invalid escape in a literal",
        }
        .to_string()
    })
}

/// A flat token: kind, text, location.
struct Flat<'a> {
    kind: TokenKind,
    text: &'a str,
    loc: Loc,
    /// Directly followed by the next token (no whitespace or comment between).
    adjacent: bool,
}

const INVALID: &str = "invalid token (see the lexical rules in design/spec.md §0)";

pub struct Lexed {
    pub toks: Vec<TT>,
    pub errs: Vec<Error>,
    /// Exact EOF location (with byte offset at `src.len()`).
    pub end: Loc,
    /// Where delimiters left open were closed implicitly: a parse error found
    /// exactly there is a consequence of the lexical error, not a new one.
    pub implicit: Vec<(usize, usize)>,
}

/// Token trees of a whole file, plus every lexical error found.
pub fn lex(src: &str, file: &str) -> Lexed {
    let file: Arc<str> = file.into();
    let mut errs = Vec::new();
    let (mut line, mut col) = (1, 1);
    let mut off = 0;
    let mut flat: Vec<Flat> = Vec::new();
    let mut prev_kept = false;
    // An unterminated string would swallow the rest of the file (up to the
    // next `"`): it is cut at the end of its line and lexing restarts on the
    // next one.
    let mut restart = true;
    while std::mem::take(&mut restart) {
        let base = off;
        for t in rl::tokenize(&src[base..], rl::FrontmatterAllowed::No) {
            let mut len = t.len as usize;
            let mut kind = t.kind;
            // A weft string never spans lines (stricter than Rust): one that
            // does is really unterminated, so it is cut at the end of its line.
            if let TokenKind::Literal { kind: LiteralKind::Str { .. }, .. } = t.kind
                && let Some(nl) = src[off..off + len].find('\n')
            {
                len = nl;
                restart = true;
                kind = TokenKind::Literal { kind: LiteralKind::Str { terminated: false }, suffix_start: nl as u32 };
            }
            let start = off;
            let text = &src[start..start + len];
            off += len;
            let loc = Loc::new(Arc::clone(&file), line, col, Span::new(start, off));
            for ch in text.chars() {
                if ch == '\n' {
                    line += 1;
                    col = 1;
                } else {
                    col += 1;
                }
            }
            let keep = match kind {
                TokenKind::Whitespace | TokenKind::LineComment { .. } => false,
                TokenKind::BlockComment { terminated, .. } => {
                    if !terminated {
                        errs.push(Error::at(&loc, "unterminated block comment"));
                    }
                    false
                }
                TokenKind::Eof => false,
                TokenKind::Ident | TokenKind::RawIdent => true,
                TokenKind::Literal { kind, suffix_start } => {
                    let msg = match kind {
                        LiteralKind::Str { terminated: false }
                        | LiteralKind::ByteStr { terminated: false }
                        | LiteralKind::CStr { terminated: false } => Some("unterminated string: missing `\"`"),
                        LiteralKind::Char { terminated: false } | LiteralKind::Byte { terminated: false } => {
                            Some("unterminated character literal")
                        }
                        LiteralKind::RawStr { n_hashes: None }
                        | LiteralKind::RawByteStr { n_hashes: None }
                        | LiteralKind::RawCStr { n_hashes: None } => Some("invalid raw string"),
                        LiteralKind::Int { empty_int: true, .. } => {
                            Some("invalid number: `0b`, `0o` and `0x` start binary, octal and hex numbers (write `0R`, not `0ohm`)")
                        }
                        LiteralKind::Float { empty_exponent: true, .. } => Some("invalid number: `e` must be followed by an exponent"),
                        _ => None,
                    };
                    match msg {
                        Some(m) => errs.push(Error::at(&loc, m)),
                        None => {
                            if let Some(m) = check_literal(kind, &text[..suffix_start as usize]) {
                                errs.push(Error::at(&loc, m));
                            }
                        }
                    }
                    true
                }
                k if punct(k).is_some() => true,
                TokenKind::OpenParen
                | TokenKind::CloseParen
                | TokenKind::OpenBrace
                | TokenKind::CloseBrace
                | TokenKind::OpenBracket
                | TokenKind::CloseBracket => true,
                TokenKind::UnknownPrefix | TokenKind::GuardedStrPrefix => {
                    errs.push(Error::at(&loc, format!("`{text}` directly before a string or `#` is reserved: add a space")));
                    false
                }
                _ => {
                    errs.push(Error::at(&loc, format!("{INVALID}: `{text}`")));
                    false
                }
            };
            if let Some(last) = flat.last_mut() {
                last.adjacent = prev_kept && keep;
            }
            if keep {
                flat.push(Flat { kind, text, loc, adjacent: false });
            }
            prev_kept = keep;
            if restart {
                break;
            }
        }
    }
    let end = Loc::new(Arc::clone(&file), line, col, Span::new(off, off));

    // ---- trees
    struct Frame {
        delim: Delim,
        open: Loc,
        toks: Vec<TT>,
    }
    let mut stack: Vec<Frame> = Vec::new();
    let mut top: Vec<TT> = Vec::new();
    let mut implicit = Vec::new();
    let close = |stack: &mut Vec<Frame>, top: &mut Vec<TT>, at: Loc| {
        let f = stack.pop().unwrap();
        let g = TT::Group(f.delim, f.toks, f.open, at);
        match stack.last_mut() {
            Some(p) => p.toks.push(g),
            None => top.push(g),
        }
    };
    for (i, t) in flat.iter().enumerate() {
        let open = match t.kind {
            TokenKind::OpenParen => Some(Delim::Paren),
            TokenKind::OpenBrace => Some(Delim::Brace),
            TokenKind::OpenBracket => Some(Delim::Bracket),
            _ => None,
        };
        let shut = match t.kind {
            TokenKind::CloseParen => Some(Delim::Paren),
            TokenKind::CloseBrace => Some(Delim::Brace),
            TokenKind::CloseBracket => Some(Delim::Bracket),
            _ => None,
        };
        if let Some(d) = open {
            stack.push(Frame { delim: d, open: t.loc.clone(), toks: Vec::new() });
            continue;
        }
        if let Some(d) = shut {
            match stack.iter().rposition(|f| f.delim == d) {
                Some(k) => {
                    while stack.len() > k + 1 {
                        let f = stack.last().unwrap();
                        errs.push(Error::at(&f.open, format!("unclosed `{}`", f.delim.open())));
                        implicit.push((t.loc.line, t.loc.col));
                        close(&mut stack, &mut top, t.loc.clone());
                    }
                    close(&mut stack, &mut top, t.loc.clone());
                }
                None => errs.push(Error::at(&t.loc, format!("unexpected `{}`", t.text))),
            }
            continue;
        }
        let tt = match t.kind {
            TokenKind::Ident | TokenKind::RawIdent => TT::Ident(t.text.to_string(), t.loc.clone()),
            TokenKind::Literal { kind, .. } => {
                let mut s = t.text.to_string();
                if matches!(kind, LiteralKind::Str { terminated: false }) {
                    s.push('"'); // keep going as if it were closed
                }
                TT::Literal(s, t.loc.clone())
            }
            k => {
                let c = punct(k).unwrap();
                let joint = t.adjacent && flat.get(i + 1).is_some_and(|n| punct(n.kind).is_some());
                TT::Punct(c, if joint { Spacing::Joint } else { Spacing::Alone }, t.loc.clone())
            }
        };
        match stack.last_mut() {
            Some(f) => f.toks.push(tt),
            None => top.push(tt),
        }
    }
    while let Some(f) = stack.last() {
        errs.push(Error::at(&f.open, format!("unclosed `{}`", f.delim.open())));
        implicit.push((end.line, end.col));
        close(&mut stack, &mut top, end.clone());
    }
    Lexed { toks: top, errs, end, implicit }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::LineIndex;

    #[test]
    fn lex_tracks_exact_utf8_byte_spans_and_nested_comments() {
        let src = "/* a /* b */ c */\npart \"RΩ\" = kicad \"Device:R\" {}\n";
        let out = lex(src, "t.weft");
        assert!(out.errs.is_empty(), "unexpected errors: {:?}", out.errs);
        assert_eq!(out.toks.len(), 6);
        let idx = LineIndex::new(src);
        let TT::Literal(lit, loc) = &out.toks[1] else { panic!("expected string literal") };
        assert_eq!(lit, "\"RΩ\"");
        assert_eq!(&src[loc.span.start as usize..loc.span.end as usize], "\"RΩ\"");
        assert_eq!(idx.line_col(src, loc.span.start), (1, 5));
        assert_eq!(idx.line_col(src, loc.span.end), (1, 9));
    }

    #[test]
    fn is_ident_checks_lexical_identifier_shape() {
        assert!(is_ident("foo_1"));
        assert!(is_ident("_x"));
        assert!(!is_ident(""));
        assert!(!is_ident("1abc"));
        assert!(!is_ident("a-b"));
        assert!(!is_ident("D+"));
    }

    #[test]
    fn unclosed_and_unexpected_delimiters_report_errors() {
        let out = lex("module Root(a { b ]", "t.weft");
        assert!(out.errs.len() >= 2, "expected delimiter errors: {:?}", out.errs);
    }
}
