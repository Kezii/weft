//! Diagnostics: byte spans, line index, source locations, compiler errors,
//! and structured quick-fix payloads carried to the language server.

use std::fmt;
use std::sync::Arc;

/// Exact byte range `[start, end)` in a source file.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Span {
    pub start: u32,
    pub end: u32,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start: start as u32, end: end as u32 }
    }

    pub fn is_empty(self) -> bool {
        self.start == self.end
    }

    /// Smallest span covering both `self` and `other` (ignoring empty synthetic spans).
    pub fn join(self, other: Span) -> Span {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        Span { start: self.start.min(other.start), end: self.end.max(other.end) }
    }

    pub fn slice(self, src: &str) -> Option<&str> {
        src.get(self.start as usize..self.end as usize)
    }
}

/// Fast byte-offset <-> `(line, col)` / `(line, utf16_col)` mapping for one
/// source file. Built once per file.
#[derive(Clone, Debug)]
pub struct LineIndex {
    /// Byte offset where each 0-based line starts.
    starts: Vec<u32>,
    len: u32,
}

impl LineIndex {
    pub fn new(src: &str) -> Self {
        let mut starts = vec![0u32];
        for (i, b) in src.bytes().enumerate() {
            if b == b'\n' {
                starts.push((i + 1) as u32);
            }
        }
        LineIndex { starts, len: src.len() as u32 }
    }

    /// 0-based line index containing `byte`.
    pub fn line(&self, byte: u32) -> usize {
        let byte = byte.min(self.len);
        match self.starts.binary_search(&byte) {
            Ok(i) => i,
            Err(i) => i.saturating_sub(1),
        }
    }

    /// `(0-based line, 0-based char column)` for `byte`.
    pub fn line_col(&self, src: &str, byte: u32) -> (usize, usize) {
        let byte = (byte.min(self.len)) as usize;
        let line = self.line(byte as u32);
        let ls = self.starts[line] as usize;
        let end = byte.min(src.len());
        let col = src.get(ls..end).map_or(0, |s| s.chars().count());
        (line, col)
    }

    /// `(0-based line, 0-based UTF-16 column)` for `byte` (LSP `Position`).
    pub fn line_utf16(&self, src: &str, byte: u32) -> (u32, u32) {
        let byte = (byte.min(self.len)) as usize;
        let line = self.line(byte as u32);
        let ls = self.starts[line] as usize;
        let end = byte.min(src.len());
        let col = src.get(ls..end).map_or(0, |s| s.encode_utf16().count());
        (line as u32, col as u32)
    }

    /// Byte offset of the start of 0-based `line`.
    pub fn line_start(&self, line: usize) -> Option<u32> {
        self.starts.get(line).copied()
    }

    /// The text of 0-based `line` without its trailing newline, in O(1).
    pub fn line_slice<'a>(&self, src: &'a str, line: usize) -> &'a str {
        let Some(&s) = self.starts.get(line) else { return "" };
        let e = self.starts.get(line + 1).map_or(src.len(), |&n| n as usize);
        src[s as usize..e].trim_end_matches(['\r', '\n'])
    }
}

#[derive(Clone, Debug)]
pub struct Loc {
    /// Interned: cloned with every token and every name, shared per file.
    pub file: Arc<str>,
    pub line: usize,
    pub col: usize,
    /// Exact byte span `[start, end)` in `file` (`0..0` when synthetic).
    pub span: Span,
}

impl Loc {
    pub fn new(file: Arc<str>, line: usize, col: usize, span: Span) -> Self {
        Loc { file, line, col, span }
    }

    pub fn point(file: impl Into<Arc<str>>, line: usize, col: usize) -> Self {
        Loc { file: file.into(), line, col, span: Span::default() }
    }

    pub fn to(&self, end: &Loc) -> Loc {
        Loc { file: Arc::clone(&self.file), line: self.line, col: self.col, span: self.span.join(end.span) }
    }
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

/// What an editor can do about an error, as data (the language server's code
/// actions work from it, not from the message).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "fix", rename_all = "snake_case")]
pub enum Fix {
    /// `name` is not defined: a `use` that brings it in.
    Use { name: String },
    /// Unknown namespace `name`: a `use` of a file called that.
    Namespace { name: String },
    /// Components of one part and value lack required BOM fields: an entry
    /// for the BOM file. `file` is the label of the part's file (`kicad::Device`,
    /// `usb_c`, `std::iface`): its `use` path.
    BomEntry { part: String, file: String, value: Option<String>, missing: Vec<String> },
}

#[derive(Debug)]
pub struct Error {
    pub loc: Option<Loc>,
    pub msg: String,
    /// Further errors reported together with this one.
    pub also: Vec<Error>,
    pub fix: Option<Box<Fix>>,
}

impl Error {
    pub fn at(loc: &Loc, msg: impl Into<String>) -> Self {
        Error { loc: Some(loc.clone()), msg: msg.into(), also: Vec::new(), fix: None }
    }
    /// With the fix an editor can offer.
    pub fn fixable(mut self, fix: Fix) -> Self {
        self.fix = Some(Box::new(fix));
        self
    }
    pub fn bare(msg: impl Into<String>) -> Self {
        Error { loc: None, msg: msg.into(), also: Vec::new(), fix: None }
    }
    /// One error carrying all of them (`errs` must not be empty).
    pub fn many(mut errs: Vec<Error>) -> Self {
        assert!(!errs.is_empty(), "Error::many requires at least one error");
        let mut first = errs.remove(0);
        first.also.extend(errs);
        first
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.loc {
            Some(l) => write!(f, "{l}: error: {}", self.msg)?,
            None => write!(f, "error: {}", self.msg)?,
        }
        for e in &self.also {
            write!(f, "\n{e}")?;
        }
        Ok(())
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_index_handles_utf8_and_utf16() {
        // `µ` is 2 UTF-8 bytes / 1 UTF-16 unit; `⚡` is 3/1; `🔌` is 4 UTF-8 bytes / 2 UTF-16 units.
        let src = "10µF\n🔌a\n";
        let idx = LineIndex::new(src);
        let a_byte = src.find('a').unwrap() as u32;
        assert_eq!(idx.line_col(src, a_byte), (1, 1));
        assert_eq!(idx.line_utf16(src, a_byte), (1, 2));
        let f_byte = src.find('F').unwrap() as u32;
        assert_eq!(idx.line_col(src, f_byte), (0, 3));
        assert_eq!(idx.line_utf16(src, f_byte), (0, 3));
    }
}
