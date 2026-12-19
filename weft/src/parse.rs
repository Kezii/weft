//! Parser for the v0 subset. It works on the token trees of `lex.rs` (Rust's
//! token rules), so every accepted file is also valid input for a Rust macro.
//!
//! It recovers from errors: a broken statement is skipped up to its `;`, a
//! broken definition up to the next `use`/`part`/`interface`/`module`/`bom`, and
//! every error is reported.
//!
//! v0 grammar:
//!
//! ```text
//! file    := item*
//! item    := "use" upath ";"
//!          | "part" IDENT "=" ("kicad" STRING | path) "{" pbody* "}"
//!          | "interface" IDENT "{" (IDENT (":" IDENT)? ";")* "}"
//!          | "module" IDENT "(" (port ("," port)*)? ")" "{" stmt* "}"
//!          | "bom" "{" entry* "}"                 // only in the project's BOM file
//! entry   := path ("(" value ")")? "{" (seg "=" value ";")* "}"
//! upath   := seg ("::" seg)* ("::" "*" | "::" "{" uname ("," uname)* "}")? ("as" IDENT)?
//! uname   := seg ("as" IDENT)?
//! seg     := IDENT | STRING                 // kicad::"74xx"
//! path    := seg ("::" seg)*                // Device::R
//! pbody   := "pin" PTOK "=" PTOK ("," PTOK)* ":" IDENT ";"
//!          | "pins" PTOK ("," PTOK)* ":" IDENT ";"
//!          | "iface" IDENT ":" path "=" "(" (PTOK ("," PTOK)* | IDENT "=" PTOK ("," ...)*) ")" ";"
//!          | "ends" "=" "(" PTOK "," PTOK ")" ";"
//!          | "polarized" "=" ("true" | "false") ";"
//!          | IDENT "=" value ";"
//! port    := IDENT (":" path)?              // typed: a part (component port) or an interface
//! stmt    := "net" IDENT ("," IDENT)* (":" path)? ";"
//!          | "nc" node ("," node)* ";"
//!          | IDENT "=" call ";"
//!          | chain ";"
//! chain   := elem (("--" | "~") elem)*   (`~` between nodes, `--` next to a part)
//! elem    := "[" chain "]" | "(" node ("," node)+ ")" | IDENT ":" call ends? | call ends? | node
//! ends    := "[" PTOK "," PTOK "]"         // the pins that are the two ends, left first
//! call    := path "(" (arg ("," arg)*)? ")"
//! arg     := IDENT "=" value | value
//! node    := IDENT ("." (IDENT | INT) | "[" STRING "]")*
//! value   := STRING | NUMBER | node | "(" node ("," node)+ ")"
//! ```

pub use crate::diag::{Error, Fix, LineIndex, Loc, Result, Span};
use crate::lex::{self, Delim, Spacing, TT};
use std::fmt;

// ---------------------------------------------------------------- AST

/// A name as written in the source: its text (unquoted) and where it starts.
/// The language server finds names by these positions.
#[derive(Clone, Debug)]
pub struct Name {
    pub text: String,
    pub loc: Loc,
    /// Written as a string: `"D+"`, `kicad::"74xx"`.
    pub quoted: bool,
}

impl Name {
    /// Exact byte span of the name text (inside `"..."` when quoted, so escapes
    /// like `\"` never drift out of sync with the source).
    pub fn inner_span(&self) -> Span {
        let s = self.loc.span;
        if s.is_empty() {
            return s;
        }
        if self.quoted && s.end >= s.start + 2 { Span { start: s.start + 1, end: s.end - 1 } } else { s }
    }

    /// Columns (0-based, in characters) of the text, without the quotes.
    pub fn span(&self) -> (usize, usize) {
        let s = self.loc.col.saturating_sub(1) + usize::from(self.quoted);
        (s, s + self.text.chars().count())
    }

    /// Exact 0-based `(start_col, end_col)` in characters using the real byte span.
    pub fn span_in(&self, src: &str, idx: &LineIndex) -> (usize, usize) {
        let inner = self.inner_span();
        if !inner.is_empty() {
            let (_, sc) = idx.line_col(src, inner.start);
            let (_, ec) = idx.line_col(src, inner.end);
            return (sc, ec);
        }
        self.span()
    }
}

impl std::ops::Deref for Name {
    type Target = String;
    fn deref(&self) -> &String {
        &self.text
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.text)
    }
}

/// Names compare by their text: where they are written does not matter.
macro_rules! eq_by_text {
    ($t:ty, $o:ty, |$s:ident, $x:ident| $body:expr) => {
        impl PartialEq<$o> for $t {
            fn eq(&self, $x: &$o) -> bool {
                let $s = self;
                $body
            }
        }
    };
}
eq_by_text!(Name, Name, |s, o| s.text == o.text);
eq_by_text!(Name, str, |s, o| s.text == o);
eq_by_text!(Name, &str, |s, o| s.text == *o);
eq_by_text!(Name, String, |s, o| s.text == *o);
eq_by_text!(String, Name, |s, o| *s == o.text);

/// A `::`-separated path. Segments that are not identifiers come from strings.
#[derive(Clone, Debug, Default)]
pub struct Path {
    pub segs: Vec<String>,
    /// The segments as written.
    pub names: Vec<Name>,
}

impl std::ops::Deref for Path {
    type Target = Vec<String>;
    fn deref(&self) -> &Vec<String> {
        &self.segs
    }
}

impl Path {
    fn push(&mut self, n: Name) {
        self.segs.push(n.text.clone());
        self.names.push(n);
    }
}

pub fn show(p: &[String]) -> String {
    p.join("::")
}

#[derive(Debug, Clone)]
pub enum UseKind {
    /// `use a::b;` / `use a::b as x;`: the namespace (or a single item) under a name.
    Name(Name),
    /// `use a::b::*;`
    Glob,
    /// `use a::b::{X, Y as Z};`
    Names(Vec<(Name, Name)>),
}

#[derive(Debug)]
pub enum Item {
    Use {
        path: Path,
        kind: UseKind,
        loc: Loc,
        /// Exact byte span from `use` through `;`.
        span: Span,
        /// Exact byte span of `{ ... }` for `UseKind::Names`.
        braces: Option<Span>,
    },
    Part(PartDef),
    Interface(InterfaceDef),
    Module(ModuleDef),
    Bom(BomDef),
}

/// `bom { ... }`: manufacturing data of the project (spec §5).
#[derive(Debug)]
pub struct BomDef {
    pub entries: Vec<BomEntry>,
    pub loc: Loc,
    /// The closing `}`.
    pub end: Loc,
}

/// `C(100nF) { LCSC = "C1525"; }`, or `R { ... }` for every value of `R`.
#[derive(Debug)]
pub struct BomEntry {
    pub part: Path,
    pub value: Option<String>,
    /// (field, value, where the field is written).
    pub fields: Vec<(Name, String)>,
    /// `fitted = false`: the part is not assembled (DNP). A boolean, not a
    /// text field: it says the component is absent, so it has no value.
    pub fitted: Option<bool>,
    pub loc: Loc,
    /// The last character of the head (`)` or the part name): inlay hints go
    /// after it.
    pub head_end: Loc,
    /// The closing `}`.
    pub end: Loc,
}

#[derive(Debug)]
pub enum PartBase {
    Kicad(String),
    Part(Path),
}

#[derive(Debug)]
pub struct PinDecl {
    pub name: Option<Name>,
    pub numbers: Vec<Name>,
    pub dir: String,
}

#[derive(Debug)]
pub enum IfaceMap {
    /// ("TX1+", "TX1-"): in the order of the interface's signals.
    Pos(Vec<Name>),
    /// (p = "TX1+", n = "TX1-")
    Named(Vec<(Name, Name)>),
}

#[derive(Debug)]
pub struct IfaceDecl {
    pub name: Name,
    pub ty: Path,
    pub map: IfaceMap,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct PartDef {
    pub name: Name,
    pub base: PartBase,
    pub fields: Vec<(String, String)>,
    pub pins: Vec<PinDecl>,
    pub ifaces: Vec<IfaceDecl>,
    /// `ends = (A, K)`: the two ends of a two-terminal, in its forward
    /// direction. `None`: the order the pins are declared in.
    pub ends: Option<Box<Ends>>,
    /// `polarized = true`: it cannot go in a chain without naming its ends.
    pub polarized: Option<bool>,
    pub loc: Loc,
    /// The closing `}`.
    pub end: Loc,
}

#[derive(Debug)]
pub struct InterfaceDef {
    pub name: Name,
    /// (signal, optional direction): directions are not checked in v0.
    pub signals: Vec<(Name, Option<String>)>,
    pub loc: Loc,
    pub end: Loc,
}

#[derive(Debug)]
pub struct ModuleDef {
    pub name: Name,
    /// (name, type): the type is a part (component port) or an interface.
    pub ports: Vec<(Name, Option<Path>)>,
    pub body: Vec<Stmt>,
    pub loc: Loc,
    pub end: Loc,
}

#[derive(Debug)]
pub enum Stmt {
    Net(Vec<Name>, Option<Path>),
    Nc(Vec<Node>),
    Bind(Name, Call, Loc),
    Chain(Chain),
}

#[derive(Debug)]
pub struct Chain {
    pub elems: Vec<Elem>,
    pub loc: Loc,
}

#[derive(Debug)]
pub enum Elem {
    Node(Node),
    Tuple(Vec<Node>, Loc),
    Call(Option<Name>, Call),
    Branch(Chain),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub base: Name,
    pub subs: Vec<Name>,
    pub loc: Loc,
}

impl Node {
    pub fn show(&self) -> String {
        let mut s = self.base.text.clone();
        for x in &self.subs {
            s.push('.');
            s.push_str(x);
        }
        s
    }
}

#[derive(Debug)]
pub struct Call {
    pub callee: Path,
    pub args: Vec<Arg>,
    pub loc: Loc,
    /// The closing `)`.
    pub end: Loc,
    /// `Part(...)[p, q]`: which pins are its two ends, left one first. Only a
    /// part placed in a chain takes ends. Boxed: it is two names.
    pub ends: Option<Box<Ends>>,
}

/// The two ends of a two-terminal part, in the order the chain places them.
#[derive(Debug, Clone)]
pub struct Ends {
    pub left: Name,
    pub right: Name,
    pub loc: Loc,
}

#[derive(Debug)]
pub enum Value {
    Text(String),
    Node(Node),
    Tuple(Vec<Node>, Loc),
}

#[derive(Debug)]
pub enum Arg {
    Pos(Value),
    Named(Name, Value, Loc),
}

// ---------------------------------------------------------------- cursor

struct Cursor {
    toks: Vec<Option<TT>>,
    pos: usize,
    end: Loc,
}

impl Cursor {
    fn new(toks: Vec<TT>, end: Loc) -> Self {
        Cursor { toks: toks.into_iter().map(Some).collect(), pos: 0, end }
    }

    fn sub(&self, toks: Vec<TT>, end: Loc) -> Cursor {
        Cursor::new(toks, end)
    }

    fn loc(&self) -> Loc {
        match self.peek() {
            Some(t) => t.loc().clone(),
            None => self.end.clone(),
        }
    }

    /// Error recovery: skips past the next `;` (or to the end of the block).
    fn skip_stmt(&mut self) {
        while let Some(t) = self.next() {
            if matches!(t, TT::Punct(';', ..)) {
                break;
            }
        }
    }

    fn done(&self) -> bool {
        self.pos >= self.toks.len()
    }

    fn peek(&self) -> Option<&TT> {
        self.peek_at(0)
    }

    fn peek_at(&self, n: usize) -> Option<&TT> {
        self.toks.get(self.pos + n).and_then(Option::as_ref)
    }

    fn next(&mut self) -> Option<TT> {
        let t = self.toks.get_mut(self.pos).and_then(Option::take);
        self.pos += 1;
        t
    }

    fn is_punct_at(&self, n: usize, c: char) -> bool {
        matches!(self.peek_at(n), Some(TT::Punct(p, ..)) if *p == c)
    }

    fn is_punct(&self, c: char) -> bool {
        self.is_punct_at(0, c)
    }

    /// `--`: two consecutive '-', the first one with Joint spacing.
    fn is_dash2(&self) -> bool {
        matches!(self.peek(), Some(TT::Punct('-', Spacing::Joint, _))) && self.is_punct_at(1, '-')
    }

    /// `::` at offset n
    fn is_path_sep_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TT::Punct(':', Spacing::Joint, _))) && self.is_punct_at(n + 1, ':')
    }

    fn is_path_sep(&self) -> bool {
        self.is_path_sep_at(0)
    }

    /// `=` that is not part of `==` or `=>` (`x=-1` has `Joint` spacing before `-`).
    fn is_assign_at(&self, n: usize) -> bool {
        match self.peek_at(n) {
            Some(TT::Punct('=', Spacing::Alone, _)) => true,
            Some(TT::Punct('=', Spacing::Joint, _)) => !matches!(self.peek_at(n + 1), Some(TT::Punct('=' | '>', ..))),
            _ => false,
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(TT::Ident(i, _)) if i == kw)
    }

    fn is_ident_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TT::Ident(..)))
    }

    fn is_string_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TT::Literal(l, _)) if l.starts_with('"'))
    }

    fn is_group_at(&self, n: usize, d: Delim) -> bool {
        matches!(self.peek_at(n), Some(TT::Group(g, ..)) if *g == d)
    }

    fn err<T>(&self, msg: impl Into<String>) -> Result<T> {
        Err(Error::at(&self.loc(), msg))
    }

    fn expect_punct(&mut self, c: char) -> Result<()> {
        if self.is_punct(c) {
            self.pos += 1;
            Ok(())
        } else {
            self.err(format!("expected `{c}`, found {}", self.describe()))
        }
    }

    fn expect_ident(&mut self) -> Result<String> {
        self.expect_name().map(|n| n.text)
    }

    fn expect_name(&mut self) -> Result<Name> {
        match self.peek() {
            Some(TT::Ident(i, l)) => {
                let n = Name { text: i.clone(), loc: l.clone(), quoted: false };
                self.pos += 1;
                Ok(n)
            }
            _ => self.err(format!("expected a name, found {}", self.describe())),
        }
    }

    fn expect_group(&mut self, d: Delim) -> Result<(Vec<TT>, Loc)> {
        match self.peek() {
            Some(TT::Group(g, ..)) if *g == d => match self.next() {
                // the group is moved out of its token, not copied
                Some(TT::Group(_, ref mut toks, _, ref close)) => Ok((std::mem::take(toks), close.clone())),
                _ => unreachable!("peek found the group"),
            },
            _ => self.err(format!("expected `{}`, found {}", d.open(), self.describe())),
        }
    }

    fn expect_string(&mut self) -> Result<String> {
        self.expect_quoted().map(|n| n.text)
    }

    fn expect_quoted(&mut self) -> Result<Name> {
        match self.peek() {
            Some(TT::Literal(l, loc)) => match unquote(l) {
                Some(s) => {
                    let n = Name { text: s, loc: loc.clone(), quoted: true };
                    self.pos += 1;
                    Ok(n)
                }
                None => self.err("expected a string"),
            },
            _ => self.err(format!("expected a string, found {}", self.describe())),
        }
    }

    /// A path segment: identifier or string.
    fn expect_seg(&mut self) -> Result<Name> {
        if self.is_string_at(0) { self.expect_quoted() } else { self.expect_name() }
    }

    fn parse_path(&mut self) -> Result<Path> {
        let mut p = Path::default();
        p.push(self.expect_seg()?);
        while self.is_path_sep() {
            self.pos += 2;
            p.push(self.expect_seg()?);
        }
        Ok(p)
    }

    /// Is there a call `path(` at the cursor?
    fn is_call_ahead(&self) -> bool {
        let mut n = 0;
        loop {
            if !(self.is_ident_at(n) || self.is_string_at(n)) {
                return false;
            }
            n += 1;
            if self.is_path_sep_at(n) {
                n += 2;
                continue;
            }
            return self.is_group_at(n, Delim::Paren);
        }
    }

    fn describe(&self) -> String {
        match self.peek() {
            None => "the end of the block".into(),
            Some(t) => format!("`{t}`"),
        }
    }
}

/// The value of a `"..."` string token (escapes resolved), None otherwise.
fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    rustc_literal_escaper::unescape_str(inner, |_, c| {
        if let Ok(c) = c {
            out.push(c);
        }
    });
    Some(out)
}

// ---------------------------------------------------------------- parser

/// Parses a whole file. Fails only if there are errors, with all of them.
pub fn parse_file(src: &str, file: &str) -> Result<Vec<Item>> {
    let (items, errs) = parse_partial(src, file);
    if errs.is_empty() { Ok(items) } else { Err(Error::many(errs)) }
}

const ITEM_KWS: [&str; 5] = ["use", "part", "interface", "module", "bom"];

/// Parses as much as it can: the items that parsed, and every error
/// (lexical and syntactic). A broken item is left out; a broken statement or
/// part entry is left out of its item.
pub fn parse_partial(src: &str, file: &str) -> (Vec<Item>, Vec<Error>) {
    let lexed = lex::lex(src, file);
    let mut c = Cursor::new(lexed.toks, lexed.end);
    let mut items = Vec::new();
    let mut errs = Vec::new();
    while !c.done() {
        match parse_item(&mut c, &mut errs) {
            Ok(it) => items.push(it),
            Err(e) => {
                errs.push(e);
                // The error is often reported at the keyword that starts the
                // next item (e.g. `use a::b module ...`: expected `;`): resume
                // there. Consume one token only if the cursor is not already
                // at an item start, so recovery always makes progress.
                if !ITEM_KWS.iter().any(|k| c.is_kw(k)) {
                    c.next();
                }
                while !c.done() && !ITEM_KWS.iter().any(|k| c.is_kw(k)) {
                    c.next();
                }
            }
        }
    }
    // a parse error where an unclosed delimiter was closed is a consequence of it
    errs.retain(|e| !e.loc.as_ref().is_some_and(|l| lexed.implicit.contains(&(l.line, l.col))));
    let mut all = lexed.errs;
    all.extend(errs);
    all.sort_by_key(|e| e.loc.as_ref().map(|l| (l.line, l.col)));
    (items, all)
}

fn parse_use(c: &mut Cursor, loc: Loc) -> Result<Item> {
    let mut path = Path::default();
    path.push(c.expect_seg()?);
    let mut kind = None;
    let mut braces = None;
    while c.is_path_sep() {
        c.pos += 2;
        if c.is_punct('*') {
            c.next();
            kind = Some(UseKind::Glob);
            break;
        }
        if c.is_group_at(0, Delim::Brace) {
            let open = c.loc();
            let (ts, end) = c.expect_group(Delim::Brace)?;
            braces = Some(open.span.join(end.span));
            let mut b = c.sub(ts, end);
            let mut names = Vec::new();
            while !b.done() {
                let n = b.expect_seg()?;
                let alias = if b.is_kw("as") {
                    b.next();
                    b.expect_name()?
                } else {
                    n.clone()
                };
                names.push((n, alias));
                if !b.done() {
                    b.expect_punct(',')?;
                }
            }
            kind = Some(UseKind::Names(names));
            break;
        }
        path.push(c.expect_seg()?);
    }
    let kind = match kind {
        Some(k) => k,
        None if c.is_kw("as") => {
            c.next();
            UseKind::Name(c.expect_name()?)
        }
        None => UseKind::Name(path.names.last().unwrap().clone()),
    };
    let semi = c.loc();
    c.expect_punct(';')?;
    let span = loc.span.join(semi.span);
    Ok(Item::Use { path, kind, loc, span, braces })
}

fn parse_item(c: &mut Cursor, errs: &mut Vec<Error>) -> Result<Item> {
    let loc = c.loc();
    if c.is_kw("use") {
        c.next();
        return parse_use(c, loc);
    }
    if c.is_kw("part") {
        c.next();
        let name = c.expect_name()?;
        c.expect_punct('=')?;
        let base = if c.is_kw("kicad") && c.is_string_at(1) {
            c.next();
            PartBase::Kicad(c.expect_string()?)
        } else {
            let b = PartBase::Part(c.parse_path()?);
            if c.is_punct('+') {
                return c.err("composition with `+` is not implemented yet (v0)");
            }
            b
        };
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut fields = Vec::new();
        let mut pins = Vec::new();
        let mut ifaces = Vec::new();
        let mut ends = None;
        let mut polarized = None;
        while !b.done() {
            if let Err(e) = parse_part_entry(&mut b, &mut fields, &mut pins, &mut ifaces, &mut ends, &mut polarized) {
                errs.push(e);
                b.skip_stmt();
            }
        }
        return Ok(Item::Part(PartDef { name, base, fields, pins, ifaces, ends, polarized, loc, end: b.end }));
    }
    if c.is_kw("interface") {
        c.next();
        let name = c.expect_name()?;
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut signals = Vec::new();
        while !b.done() {
            let r = (|| {
                let s = b.expect_name()?;
                let dir = if b.is_punct(':') {
                    b.next();
                    Some(b.expect_ident()?)
                } else {
                    None
                };
                b.expect_punct(';')?;
                Ok((s, dir))
            })();
            match r {
                Ok(sig) => signals.push(sig),
                Err(e) => {
                    errs.push(e);
                    b.skip_stmt();
                }
            }
        }
        return Ok(Item::Interface(InterfaceDef { name, signals, loc, end: b.end }));
    }
    if c.is_kw("module") {
        c.next();
        let name = c.expect_name()?;
        let (ps, pend) = c.expect_group(Delim::Paren)?;
        let mut p = c.sub(ps, pend);
        let mut ports = Vec::new();
        while !p.done() {
            let pname = p.expect_name()?;
            let ty = if p.is_punct(':') {
                p.next();
                Some(p.parse_path()?)
            } else {
                None
            };
            ports.push((pname, ty));
            if !p.done() {
                p.expect_punct(',')?;
            }
        }
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut stmts = Vec::new();
        while !b.done() {
            match parse_stmt(&mut b) {
                Ok(st) => stmts.push(st),
                Err(e) => {
                    errs.push(e);
                    b.skip_stmt();
                }
            }
        }
        return Ok(Item::Module(ModuleDef { name, ports, body: stmts, loc, end: b.end }));
    }
    if c.is_kw("bom") {
        // The keyword is consumed before anything can fail, as every other
        // item keyword does: a `bom` without its `{ ... }` is one error, and
        // the recovery loop moves on instead of failing at the same token
        // forever (an infinite loop appending one error per pass).
        c.next();
        if !c.is_group_at(0, Delim::Brace) {
            return Err(Error::at(&loc, format!("expected `{{` after `bom`, found {}", c.describe())));
        }
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut entries = Vec::new();
        while !b.done() {
            match parse_bom_entry(&mut b, errs) {
                Ok(e) => entries.push(e),
                Err(e) => {
                    errs.push(e);
                    // skip to the end of the entry: its `{ ... }`
                    while !b.done() && !b.is_group_at(0, Delim::Brace) {
                        b.next();
                    }
                    b.next();
                }
            }
        }
        return Ok(Item::Bom(BomDef { entries, loc, end: b.end }));
    }
    c.err(format!("expected a definition (`use`, `part`, `interface`, `module`, `bom`), found {}", c.describe()))
}

/// `Part(value) { field = value; ... }` or `Part { ... }`.
fn parse_bom_entry(b: &mut Cursor, errs: &mut Vec<Error>) -> Result<BomEntry> {
    let loc = b.loc();
    let part = b.parse_path()?;
    let mut head_end = part.names.last().map(|n| {
        let len = n.text.chars().count() + 2 * usize::from(n.quoted);
        Loc { col: n.loc.col + len - 1, ..n.loc.clone() }
    });
    let mut value = None;
    if b.is_group_at(0, Delim::Paren) {
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut a = b.sub(ts, end);
        if a.done() {
            return a.err(format!("expected a value: `{} {{ ... }}` applies to every value", show(&part)));
        }
        value = Some(match parse_value(&mut a)? {
            Value::Text(t) => t,
            Value::Node(n) if n.subs.is_empty() => n.base.text,
            Value::Node(n) => return Err(Error::at(&n.loc, "expected a value, found a pin reference")),
            Value::Tuple(_, l) => return Err(Error::at(&l, "expected a value, found a tuple")),
        });
        if !a.done() {
            return a.err("a BOM entry takes a single value");
        }
        head_end = Some(a.end);
    }
    let (body, end) = b.expect_group(Delim::Brace)?;
    let mut f = b.sub(body, end);
    let mut fields: Vec<(Name, String)> = Vec::new();
    let mut fitted: Option<bool> = None;
    while !f.done() {
        // None: `fitted`, which is a boolean, not a text field
        let r = (|| {
            let key = f.expect_seg()?;
            f.expect_punct('=')?;
            if key.text == "fitted" {
                let vloc = f.loc();
                let v = match parse_value(&mut f)? {
                    Value::Node(n) if n.subs.is_empty() && matches!(n.base.text.as_str(), "true" | "false") => n.base.text == "true",
                    _ => return Err(Error::at(&vloc, "field `fitted` takes `true` or `false`")),
                };
                f.expect_punct(';')?;
                if fitted.is_some() {
                    return Err(Error::at(&key.loc, "field `fitted` set twice"));
                }
                fitted = Some(v);
                return Ok(None);
            }
            let v = match parse_value(&mut f)? {
                Value::Text(t) => t,
                Value::Node(n) if n.subs.is_empty() => n.base.text,
                Value::Node(n) => return Err(Error::at(&n.loc, "expected a value, found a pin reference")),
                Value::Tuple(_, l) => return Err(Error::at(&l, "a field takes a single value")),
            };
            f.expect_punct(';')?;
            if fields.iter().any(|(k, _)| *k == key) {
                return Err(Error::at(&key.loc, format!("field `{key}` set twice")));
            }
            Ok(Some((key, v)))
        })();
        match r {
            Ok(Some(kv)) => fields.push(kv),
            Ok(None) => {}
            Err(e) => {
                errs.push(e);
                f.skip_stmt();
            }
        }
    }
    Ok(BomEntry { part, value, fields, fitted, head_end: head_end.unwrap_or_else(|| loc.clone()), loc, end: f.end })
}

/// One entry of a part body: `pin`, `pins`, `iface` or a field.
fn parse_part_entry(
    b: &mut Cursor,
    fields: &mut Vec<(String, String)>,
    pins: &mut Vec<PinDecl>,
    ifaces: &mut Vec<IfaceDecl>,
    ends: &mut Option<Box<Ends>>,
    polarized: &mut Option<bool>,
) -> Result<()> {
    if b.is_kw("ends") && b.is_assign_at(1) {
        let eloc = b.loc();
        if ends.is_some() {
            return Err(Error::at(&eloc, "`ends` set twice"));
        }
        b.next();
        b.next();
        let loc = b.loc();
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut m = b.sub(ts, end);
        let left = parse_pin_tok(&mut m)?;
        m.expect_punct(',')?;
        let right = parse_pin_tok(&mut m)?;
        if !m.done() {
            return m.err(format!("expected `)`, found {}", m.describe()));
        }
        b.expect_punct(';')?;
        *ends = Some(Box::new(Ends { left, right, loc }));
    } else if b.is_kw("polarized") && b.is_assign_at(1) {
        let ploc = b.loc();
        if polarized.is_some() {
            return Err(Error::at(&ploc, "`polarized` set twice"));
        }
        b.next();
        b.next();
        let vloc = b.loc();
        let v = b.expect_ident()?;
        let flag = match v.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(Error::at(&vloc, format!("`polarized` takes `true` or `false`, found `{v}`"))),
        };
        b.expect_punct(';')?;
        *polarized = Some(flag);
    } else if b.is_kw("pin") {
        b.next();
        let name = parse_pin_tok(b)?;
        b.expect_punct('=')?;
        let numbers = parse_pin_list(b)?;
        b.expect_punct(':')?;
        let dir = b.expect_ident()?;
        b.expect_punct(';')?;
        pins.push(PinDecl { name: Some(name), numbers, dir });
    } else if b.is_kw("pins") {
        b.next();
        let numbers = parse_pin_list(b)?;
        b.expect_punct(':')?;
        let dir = b.expect_ident()?;
        b.expect_punct(';')?;
        pins.push(PinDecl { name: None, numbers, dir });
    } else if b.is_kw("iface") && b.is_ident_at(1) {
        let iloc = b.loc();
        b.next();
        let name = b.expect_name()?;
        b.expect_punct(':')?;
        let ty = b.parse_path()?;
        b.expect_punct('=')?;
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut m = b.sub(ts, end);
        let map = if m.is_ident_at(0) && m.is_assign_at(1) {
            let mut v = Vec::new();
            while !m.done() {
                let sig = m.expect_name()?;
                m.expect_punct('=')?;
                v.push((sig, parse_pin_tok(&mut m)?));
                if !m.done() {
                    m.expect_punct(',')?;
                }
            }
            IfaceMap::Named(v)
        } else {
            let mut v = Vec::new();
            while !m.done() {
                v.push(parse_pin_tok(&mut m)?);
                if !m.done() {
                    m.expect_punct(',')?;
                }
            }
            IfaceMap::Pos(v)
        };
        b.expect_punct(';')?;
        ifaces.push(IfaceDecl { name, ty, map, loc: iloc });
    } else {
        let key = b.expect_name()?;
        if fields.iter().any(|(k, _)| k == &key.text) {
            return Err(Error::at(&key.loc, format!("field `{key}` set twice")));
        }
        b.expect_punct('=')?;
        let v = match parse_value(b)? {
            Value::Text(t) => t,
            Value::Node(n) if n.subs.is_empty() => n.base.text,
            Value::Node(n) => return Err(Error::at(&n.loc, "a field takes a single value, not a pin reference")),
            Value::Tuple(_, l) => return Err(Error::at(&l, "a field takes a single value")),
        };
        b.expect_punct(';')?;
        fields.push((key.text, v));
    }
    Ok(())
}

fn parse_pin_tok(c: &mut Cursor) -> Result<Name> {
    match c.peek() {
        Some(TT::Ident(..)) => c.expect_name(),
        Some(TT::Literal(l, loc)) => {
            let n = match unquote(l) {
                Some(text) => Name { text, loc: loc.clone(), quoted: true },
                None => Name { text: l.clone(), loc: loc.clone(), quoted: false },
            };
            c.next();
            Ok(n)
        }
        _ => c.err(format!("expected a pin name or number, found {}", c.describe())),
    }
}

fn parse_pin_list(c: &mut Cursor) -> Result<Vec<Name>> {
    let mut v = vec![parse_pin_tok(c)?];
    while c.is_punct(',') {
        c.next();
        v.push(parse_pin_tok(c)?);
    }
    Ok(v)
}

fn parse_stmt(c: &mut Cursor) -> Result<Stmt> {
    let loc = c.loc();
    if c.is_kw("net") && c.is_ident_at(1) {
        c.next();
        let mut names = Vec::new();
        loop {
            names.push(c.expect_name()?);
            if c.is_punct(',') {
                c.next();
            } else {
                break;
            }
        }
        let ty = if c.is_punct(':') {
            c.next();
            Some(c.parse_path()?)
        } else {
            None
        };
        c.expect_punct(';')?;
        return Ok(Stmt::Net(names, ty));
    }
    if c.is_kw("nc") && c.is_ident_at(1) {
        c.next();
        let mut nodes = vec![parse_node(c)?];
        while c.is_punct(',') {
            c.next();
            nodes.push(parse_node(c)?);
        }
        c.expect_punct(';')?;
        return Ok(Stmt::Nc(nodes));
    }
    if c.is_ident_at(0) && c.is_assign_at(1) {
        let name = c.expect_name()?;
        c.next();
        let call = parse_call(c)?;
        c.expect_punct(';')?;
        return Ok(Stmt::Bind(name, call, loc));
    }
    let chain = parse_chain(c, 0)?;
    c.expect_punct(';')?;
    Ok(Stmt::Chain(chain))
}

/// `[` branches nest by recursion (one `parse_chain`/`parse_elem` pair per
/// level), so the nesting depth is bounded: a file of tens of thousands of
/// `[` must not exhaust the stack, even in unoptimized debug builds (2 MiB
/// test threads). 128 is far beyond any realistic parallel-branch schematic
/// (module instantiation allows 64 levels of nesting, elab.rs).
const MAX_BRANCH_DEPTH: usize = 128;

fn parse_chain(c: &mut Cursor, depth: usize) -> Result<Chain> {
    let loc = c.loc();
    let mut elems = vec![parse_elem(c, depth)?];
    loop {
        let op = c.loc();
        let tilde = if c.is_dash2() {
            c.pos += 2;
            false
        } else if c.is_punct('~') {
            c.next();
            true
        } else {
            break;
        };
        let next = parse_elem(c, depth)?;
        check_op(tilde, elems.last().unwrap(), &next, &op)?;
        elems.push(next);
    }
    Ok(Chain { elems, loc })
}

/// `~` joins nodes on the same net, `--` puts a part in series: each is
/// checked against its neighbours. Next to a branch either is accepted
/// (`a -- [C(1pF) -- GND] -- b`).
fn check_op(tilde: bool, a: &Elem, b: &Elem, op: &Loc) -> Result<()> {
    let part = |e: &Elem| matches!(e, Elem::Call(..));
    let branch = |e: &Elem| matches!(e, Elem::Branch(..));
    if branch(a) || branch(b) {
        return Ok(());
    }
    if tilde && (part(a) || part(b)) {
        return Err(Error::at(op, "`~` joins nets; a part goes in series with `--`"));
    }
    if !tilde && !part(a) && !part(b) {
        return Err(Error::at(op, "nothing in series here: join nets with `~`, not `--`"));
    }
    Ok(())
}

/// `(a, b, ...)`: a tuple of nodes.
fn parse_tuple(c: &mut Cursor) -> Result<(Vec<Node>, Loc)> {
    let loc = c.loc();
    let (ts, end) = c.expect_group(Delim::Paren)?;
    let mut b = c.sub(ts, end);
    let mut nodes = Vec::new();
    while !b.done() {
        nodes.push(parse_node(&mut b)?);
        if !b.done() {
            b.expect_punct(',')?;
        }
    }
    if nodes.len() < 2 {
        return Err(Error::at(&loc, "a tuple needs at least two nodes: `(a, b)`"));
    }
    Ok((nodes, loc))
}

fn parse_elem(c: &mut Cursor, depth: usize) -> Result<Elem> {
    if c.is_group_at(0, Delim::Bracket) {
        if depth >= MAX_BRANCH_DEPTH {
            return c.err("branches nested too deeply (recursion?)");
        }
        let (ts, end) = c.expect_group(Delim::Bracket)?;
        let mut b = c.sub(ts, end);
        let chain = parse_chain(&mut b, depth + 1)?;
        if !b.done() {
            return b.err(format!("expected `]`, found {}", b.describe()));
        }
        return Ok(Elem::Branch(chain));
    }
    if c.is_group_at(0, Delim::Paren) {
        let (nodes, loc) = parse_tuple(c)?;
        return Ok(Elem::Tuple(nodes, loc));
    }
    // name: Part(...)   (single `:`, not `::`)
    if c.is_ident_at(0) && c.is_punct_at(1, ':') && !c.is_path_sep_at(1) {
        let name = c.expect_name()?;
        c.next();
        let mut call = parse_call(c)?;
        parse_ends(c, &mut call)?;
        return Ok(Elem::Call(Some(name), call));
    }
    if c.is_call_ahead() {
        let mut call = parse_call(c)?;
        parse_ends(c, &mut call)?;
        return Ok(Elem::Call(None, call));
    }
    Ok(Elem::Node(parse_node(c)?))
}

/// `[p, q]` after a call in a chain: the two pins that are its ends, the one
/// on the left first. A part that does not declare its `ends` takes the order
/// its pins are declared in; a `polarized` one has to say.
fn parse_ends(c: &mut Cursor, call: &mut Call) -> Result<()> {
    if !c.is_group_at(0, Delim::Bracket) {
        return Ok(());
    }
    let loc = c.loc();
    let (ts, end) = c.expect_group(Delim::Bracket)?;
    let mut b = c.sub(ts, end);
    let left = parse_pin_tok(&mut b)?;
    b.expect_punct(',')?;
    let right = parse_pin_tok(&mut b)?;
    if !b.done() {
        return b.err(format!("expected `]` after two pins, found {}", b.describe()));
    }
    call.end = b.end;
    call.ends = Some(Box::new(Ends { left, right, loc }));
    Ok(())
}

fn parse_call(c: &mut Cursor) -> Result<Call> {
    let loc = c.loc();
    let callee = c.parse_path()?;
    let (ts, end) = c.expect_group(Delim::Paren)?;
    let mut a = c.sub(ts, end);
    let mut args = Vec::new();
    while !a.done() {
        if a.is_ident_at(0) && a.is_assign_at(1) {
            let l = a.loc();
            let k = a.expect_name()?;
            a.next();
            args.push(Arg::Named(k, parse_value(&mut a)?, l));
        } else {
            args.push(Arg::Pos(parse_value(&mut a)?));
        }
        if !a.done() {
            a.expect_punct(',')?;
        }
    }
    Ok(Call { callee, args, loc, end: a.end, ends: None })
}

fn parse_value(c: &mut Cursor) -> Result<Value> {
    // minus sign in front of a numeric literal
    if c.is_punct('-') && matches!(c.peek_at(1), Some(TT::Literal(l, _)) if l.chars().next().is_some_and(|ch| ch.is_ascii_digit())) {
        c.next();
        if let Some(TT::Literal(ref l, _)) = c.next() {
            return Ok(Value::Text(format!("-{l}")));
        }
    }
    match c.peek() {
        Some(TT::Literal(l, _)) => {
            let s = l.clone();
            c.next();
            Ok(Value::Text(unquote(&s).unwrap_or(s)))
        }
        Some(TT::Ident(..)) => Ok(Value::Node(parse_node(c)?)),
        Some(TT::Group(Delim::Paren, ..)) => {
            let (nodes, loc) = parse_tuple(c)?;
            Ok(Value::Tuple(nodes, loc))
        }
        _ => c.err(format!("expected a value, found {}", c.describe())),
    }
}

fn parse_node(c: &mut Cursor) -> Result<Node> {
    let loc = c.loc();
    let base = c.expect_name()?;
    let mut subs = Vec::new();
    loop {
        if c.is_punct('.') {
            c.next();
            subs.push(match c.next() {
                Some(TT::Ident(ref mut text, ref loc)) => Name { text: std::mem::take(text), loc: loc.clone(), quoted: false },
                Some(TT::Literal(ref mut text, ref loc)) if text.chars().next().is_some_and(|ch| ch.is_ascii_digit()) => {
                    Name { text: std::mem::take(text), loc: loc.clone(), quoted: false }
                }
                _ => return Err(Error::at(&loc, "expected a pin, port or signal name after `.`")),
            });
        } else if matches!(c.peek(), Some(TT::Group(Delim::Bracket, inner, ..))
            if matches!(inner.first(), Some(TT::Literal(l, _)) if l.starts_with('"')))
        {
            // u["D+"]: a pin whose name is not an identifier. A `[` that does not
            // start with a string is a chain branch, not an index.
            let (ts, end) = c.expect_group(Delim::Bracket)?;
            let mut b = c.sub(ts, end);
            subs.push(b.expect_quoted()?);
            if !b.done() {
                return b.err("expected `]`");
            }
        } else {
            break;
        }
    }
    Ok(Node { base, subs, loc })
}

// ---------------------------------------------------------------- tests
// The v0 grammar in the header comment, one case per production: what must
// parse (and into what AST), what must not (and with which error), and how
// recovery behaves. When the grammar changes, these change with it.

#[cfg(test)]
mod tests {
    use super::*;

    /// Parses, or panics with every error.
    fn ok(src: &str) -> Vec<Item> {
        match parse_file(src, "t.weft") {
            Ok(items) => items,
            Err(e) => panic!("{e}"),
        }
    }

    /// The errors of a source that must not parse (panics if it does).
    fn err(src: &str) -> String {
        match parse_file(src, "t.weft") {
            Ok(_) => panic!("parsed: {src}"),
            Err(e) => e.to_string(),
        }
    }

    fn the_module(items: &[Item]) -> &ModuleDef {
        match items {
            [Item::Module(m)] => m,
            _ => panic!("expected one module, got {} item(s)", items.len()),
        }
    }

    fn the_part(items: &[Item]) -> &PartDef {
        match items {
            [Item::Part(p)] => p,
            _ => panic!("expected one part, got {} item(s)", items.len()),
        }
    }

    fn the_chain(s: &Stmt) -> &Chain {
        match s {
            Stmt::Chain(c) => c,
            _ => panic!("not a chain"),
        }
    }

    fn texts(names: &[Name]) -> Vec<&str> {
        names.iter().map(|n| n.text.as_str()).collect()
    }

    #[test]
    fn use_kinds() {
        let items = ok("use a::b;");
        let Item::Use { path, kind, .. } = &items[0] else { panic!("not a use") };
        assert_eq!(show(path), "a::b");
        assert!(matches!(kind, UseKind::Name(n) if n == "b"));

        let items = ok("use a::b as x;");
        assert!(matches!(&items[0], Item::Use { kind: UseKind::Name(n), .. } if n == "x"));

        let items = ok("use a::*;");
        assert!(matches!(&items[0], Item::Use { kind: UseKind::Glob, .. }));

        let items = ok("use a::{X, Y as Z};");
        assert!(matches!(&items[0], Item::Use { kind: UseKind::Names(v), .. }
            if v.len() == 2 && v[0].0 == "X" && v[0].1 == "X" && v[1].0 == "Y" && v[1].1 == "Z"));

        // a segment that is not an identifier comes from a string
        let items = ok("use kicad::\"74xx\"::R;");
        assert!(matches!(&items[0], Item::Use { path, .. } if show(path) == "kicad::74xx::R"));
    }

    #[test]
    fn part_defs() {
        let items = ok("part R = kicad \"Device:R\" { pins 1, 2 : Passive; pin en = 3 : Input; }");
        let p = the_part(&items);
        assert!(matches!(&p.base, PartBase::Kicad(id) if id == "Device:R"));
        assert_eq!(p.pins.len(), 2);
        assert_eq!(texts(&p.pins[0].numbers), ["1", "2"]);
        assert_eq!(p.pins[0].name, None);
        assert_eq!(p.pins[0].dir, "Passive");
        assert_eq!(p.pins[1].name.as_ref().map(|n| n.text.as_str()), Some("en"));

        let items = ok("part X = R { value = \"1k\"; }");
        let p = the_part(&items);
        assert!(matches!(&p.base, PartBase::Part(b) if show(b) == "R"));
        assert_eq!(p.fields, [("value".to_string(), "1k".to_string())]);

        let items = ok("part U = kicad \"Lib:U\" { iface p : DiffPair = (a, b); iface q : DiffPair = (m = a, n = b); }");
        let p = the_part(&items);
        assert_eq!(p.ifaces.len(), 2);
        assert_eq!(show(&p.ifaces[0].ty), "DiffPair");
        assert!(matches!(&p.ifaces[0].map, IfaceMap::Pos(v) if texts(v) == ["a", "b"]));
        assert!(matches!(&p.ifaces[1].map, IfaceMap::Named(v)
            if v.len() == 2 && v[0].0 == "m" && v[0].1 == "a" && v[1].0 == "n" && v[1].1 == "b"));
    }

    #[test]
    fn interface_defs() {
        let items = ok("interface DiffPair { p; n : in; }");
        let Item::Interface(i) = &items[0] else { panic!("not an interface") };
        assert_eq!(i.signals.len(), 2);
        assert_eq!(i.signals[0].0, "p");
        assert_eq!(i.signals[0].1, None);
        assert_eq!(i.signals[1].1, Some("in".to_string()));
    }

    #[test]
    fn module_and_statements() {
        let items = ok("module M(a, b : DiffPair) { net GND, V3V3 : Power; nc u.NC, v.NC; u = Tpd4e05(); }");
        let m = the_module(&items);
        assert_eq!(m.ports.len(), 2);
        assert_eq!(m.ports[0].0, "a");
        assert!(m.ports[0].1.is_none());
        assert_eq!(m.ports[1].1.as_ref().map(|p| show(p)), Some("DiffPair".to_string()));
        assert!(matches!(&m.body[0], Stmt::Net(ns, Some(ty)) if texts(ns) == ["GND", "V3V3"] && show(ty) == "Power"));
        assert!(matches!(&m.body[1], Stmt::Nc(ns) if ns.len() == 2 && ns[0].show() == "u.NC"));
        assert!(matches!(&m.body[2], Stmt::Bind(n, c, _) if n == "u" && show(&c.callee) == "Tpd4e05" && c.args.is_empty()));
    }

    #[test]
    fn part_ends_and_polarized() {
        // `ends` is the part's forward direction, `polarized` marks the ones
        // that have to name their ends in a chain. Neither is a KiCad field.
        let items = ok("part D = kicad \"Device:LED\" { pin K = 1 : Passive; pin A = 2 : Passive; polarized = true; ends = (A, K); }");
        let p = the_part(&items);
        let e = p.ends.as_ref().expect("ends");
        assert_eq!((e.left.text.as_str(), e.right.text.as_str()), ("A", "K"));
        assert_eq!(p.polarized, Some(true));
        assert!(p.fields.is_empty());

        // a refinement may override them, and `false` is a value too
        let items = ok("part X = D { polarized = false; }");
        assert_eq!(the_part(&items).polarized, Some(false));
        assert!(the_part(&items).ends.is_none());

        assert!(err("part D = kicad \"Device:LED\" { polarized = maybe; }").contains("takes `true` or `false`"));
        assert!(err("part D = kicad \"Device:LED\" { ends = (A); }").contains("expected `,`"));
        assert!(err("part D = kicad \"Device:LED\" { ends = (A, K, Q); }").contains("expected `)`"));
    }

    #[test]
    fn chains() {
        let items = ok("module M() { a ~ b; u.ch1 ~ u[\"D+\"]; a -- C(100nF) -- b; }");
        let m = the_module(&items);
        let c = the_chain(&m.body[0]);
        assert_eq!(c.elems.len(), 2);
        assert!(matches!(&c.elems[0], Elem::Node(n) if n.show() == "a"));
        // a pin that is not an identifier: quoted
        let c = the_chain(&m.body[1]);
        match (&c.elems[0], &c.elems[1]) {
            (Elem::Node(a), Elem::Node(b)) => {
                assert_eq!(a.show(), "u.ch1");
                assert_eq!(b.show(), "u.D+");
                assert!(b.subs[0].quoted);
            }
            _ => panic!("expected two nodes"),
        }
        // a part in series, with a value argument
        let c = the_chain(&m.body[2]);
        assert_eq!(c.elems.len(), 3);
        match &c.elems[1] {
            Elem::Call(None, call) => {
                assert_eq!(show(&call.callee), "C");
                assert!(matches!(&call.args[..], [Arg::Pos(Value::Text(v))] if v == "100nF"));
            }
            _ => panic!("expected a call"),
        }

        // named call in series with a tuple, branch
        let items = ok("module M() { lbl: Part(1, k = \"x\") -- (a, b); a -- [C(1pF) -- GND] -- b; }");
        let m = the_module(&items);
        let c = the_chain(&m.body[0]);
        assert_eq!(c.elems.len(), 2);
        match &c.elems[0] {
            Elem::Call(Some(n), call) => {
                assert_eq!(n, "lbl");
                assert_eq!(call.args.len(), 2);
            }
            _ => panic!("expected a named call"),
        }
        assert!(matches!(&c.elems[1], Elem::Tuple(ns, _) if ns.len() == 2));
        let c = the_chain(&m.body[1]);
        assert_eq!(c.elems.len(), 3);
        assert!(matches!(&c.elems[1], Elem::Branch(b) if b.elems.len() == 2));
    }

    #[test]
    fn chain_ends() {
        // `[p, q]`: the two pins that are the ends of a part in a chain, the
        // one on the left first.
        let items = ok("module M() { a -- LED(\"Y\")[A, K] -- b; x: R(1k)[1, 2] -- c; d -- C(1n) -- e; }");
        let m = the_module(&items);
        match &the_chain(&m.body[0]).elems[1] {
            Elem::Call(None, call) => {
                let e = call.ends.as_ref().expect("ends");
                assert_eq!((e.left.text.as_str(), e.right.text.as_str()), ("A", "K"));
            }
            _ => panic!("expected a call"),
        }
        match &the_chain(&m.body[1]).elems[0] {
            Elem::Call(Some(n), call) if n == "x" => {
                let e = call.ends.as_ref().expect("ends");
                assert_eq!((e.left.text.as_str(), e.right.text.as_str()), ("1", "2"));
            }
            _ => panic!("expected a named call"),
        }
        match &the_chain(&m.body[2]).elems[1] {
            Elem::Call(_, call) => assert!(call.ends.is_none(), "no ends unless written"),
            _ => panic!("expected a call"),
        }
        assert!(err("module M() { a -- C(1n)[1] -- b; }").contains("expected `,`"));
        assert!(err("module M() { a -- C(1n)[1, 2, 3] -- b; }").contains("expected `]`"));
    }

    #[test]
    fn bom_entries() {
        let items = ok("bom { C(100nF) { LCSC = \"C1525\"; } R { footprint = \"R0402\"; } }");
        let Item::Bom(b) = &items[0] else { panic!("not a bom") };
        assert_eq!(b.entries.len(), 2);
        assert_eq!(show(&b.entries[0].part), "C");
        assert_eq!(b.entries[0].value, Some("100nF".to_string()));
        assert_eq!(b.entries[0].fields[0].0, "LCSC");
        assert_eq!(b.entries[0].fields[0].1, "C1525");
        assert_eq!(show(&b.entries[1].part), "R");
        assert_eq!(b.entries[1].value, None);
    }

    #[test]
    fn errors() {
        // the chain operators are checked against their neighbours
        assert!(err("module M() { a ~ C(1uF); }").contains("a part goes in series with `--`"));
        assert!(err("module M() { a -- b; }").contains("nothing in series here"));
        assert!(err("module M() { (a) ~ b; }").contains("a tuple needs at least two nodes"));
        assert!(err("module M() { a ~ b }").contains("expected `;`"));
        assert!(err("x;").contains("expected a definition"));
        assert!(err("bom { R { a = \"1\"; a = \"2\"; } }").contains("field `a` set twice"));
        assert!(err("part X = kicad \"Device:R\" { value = -\"hi\"; }").contains("expected a value"));
        assert!(err("module M() { a ~ u.\"D+\"; }").contains("expected a pin, port or signal name"));
        assert!(err("part X = kicad \"Device:R\" { value = a.b; }").contains("not a pin reference"));
        assert!(err("part X = kicad \"Device:R\" { value = \"1\"; value = \"2\"; }").contains("field `value` set twice"));
        // tight negative named argument (`x=-1` has Joint `=` before `-`)
        assert!(matches!(&ok("module M() { u = R(value=-1); }")[..], [Item::Module(_)]));
    }

    #[test]
    fn recovery() {
        // a broken statement leaves the rest of the module
        let (items, errs) = parse_partial("module M() { net A; a -- b; net B; }", "t.weft");
        assert_eq!(errs.len(), 1);
        assert_eq!(the_module(&items).body.len(), 2);

        // a broken item leaves the rest of the file
        let (items, errs) = parse_partial("junk;\nmodule M() {}\n", "t.weft");
        assert_eq!(errs.len(), 1);
        assert!(matches!(&items[..], [Item::Module(m)] if m.body.is_empty()));

        // an unclosed brace: the module survives, and no error cascade
        let (items, errs) = parse_partial("module M() { net A;", "t.weft");
        assert_eq!(errs.len(), 1);
        assert!(errs[0].msg.contains("unclosed `{`"));
        assert!(matches!(&items[..], [Item::Module(m)] if m.body.len() == 1));

        // the error is reported at the keyword of the next item (missing `;`):
        // recovery resumes there instead of eating the definition
        let (items, errs) = parse_partial("use a::b module M() { net A; }", "t.weft");
        assert_eq!(errs.len(), 1);
        assert!(errs[0].msg.contains("expected `;`"));
        assert!(matches!(&items[..], [Item::Module(m)] if m.body.len() == 1));
    }

    #[test]
    fn bare_bom_is_one_error_and_recovery_ends() {
        // a `bom` without its `{ ... }`: the keyword is consumed before the
        // check, so recovery moves on instead of failing at the same token
        // forever (an infinite loop appending one error per pass)
        let (items, errs) = parse_partial("module Root() { net VCC; }\nbom\n", "t.weft");
        assert!(matches!(&items[..], [Item::Module(_)]));
        assert_eq!(errs.len(), 1);
        assert!(errs[0].msg.contains("expected `{` after `bom`"), "{}", errs[0]);

        let (items, errs) = parse_partial("bom", "t.weft");
        assert!(items.is_empty());
        assert_eq!(errs.len(), 1);
        assert!(errs[0].msg.contains("expected `{` after `bom`"));

        // recovery resumes at the item that follows the broken one
        let (items, errs) = parse_partial("bom part R = kicad \"Device:R\" { }", "t.weft");
        assert!(matches!(&items[..], [Item::Part(_)]));
        assert_eq!(errs.len(), 1);
    }

    #[test]
    fn branch_nesting_is_bounded() {
        // `[` branches nest by recursion, so the depth is bounded: a file of
        // tens of thousands of `[` is a clean error, not a lost stack
        let src = format!("module M() {{ {} a {}; }}", "[".repeat(10_000), "]".repeat(10_000));
        assert!(err(&src).contains("branches nested too deeply"));

        // a schematic-shaped nesting parses
        let src = format!("module M() {{ {} a {}; }}", "[".repeat(64), "]".repeat(64));
        assert!(matches!(&ok(&src)[..], [Item::Module(_)]));
    }
}
