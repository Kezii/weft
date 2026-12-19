//! Diagnostics: source locations, compiler errors, and structured quick-fix
//! payloads carried to the language server.

use std::fmt;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub struct Loc {
    /// Interned: cloned with every token and every name, shared per file.
    pub file: Arc<str>,
    pub line: usize,
    pub col: usize,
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
