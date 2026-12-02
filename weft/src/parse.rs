//! Parser for the v0 subset. It works on the token trees of `lex.rs` (Rust's
//! token rules), so every accepted file is also valid input for a Rust macro.
//!
//! It recovers from errors: a broken statement is skipped up to its `;`, a
//! broken definition up to the next `use`/`part`/`interface`/`module`, and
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
//! upath   := seg ("::" seg)* ("::" "*" | "::" "{" uname ("," uname)* "}")? ("as" IDENT)?
//! uname   := seg ("as" IDENT)?
//! seg     := IDENT | STRING                 // kicad::"74xx"
//! path    := seg ("::" seg)*                // Device::R
//! pbody   := "pin" PTOK "=" PTOK ("," PTOK)* ":" IDENT ";"
//!          | "pins" PTOK ("," PTOK)* ":" IDENT ";"
//!          | "iface" IDENT ":" path "=" "(" (PTOK ("," PTOK)* | IDENT "=" PTOK ("," ...)*) ")" ";"
//!          | IDENT "=" value ";"
//! port    := IDENT (":" path)?              // typed: a part (component port) or an interface
//! stmt    := "net" IDENT ("," IDENT)* (":" path)? ";"
//!          | "nc" node ("," node)* ";"
//!          | IDENT "=" call ";"
//!          | chain ";"
//! chain   := elem (("--" | "~") elem)*
//! elem    := "[" chain "]" | "(" node ("," node)+ ")" | IDENT ":" call | call | node
//! call    := path "(" (arg ("," arg)*)? ")"
//! arg     := IDENT "=" value | value
//! node    := IDENT ("." (IDENT | INT) | "[" STRING "]")*
//! value   := STRING | NUMBER | node | "(" node ("," node)+ ")"
//! ```

use crate::lex::{self, Delim, Spacing, TT};
use std::fmt;

#[derive(Clone, Debug)]
pub struct Loc {
    pub file: String,
    pub line: usize,
    pub col: usize,
}

impl fmt::Display for Loc {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.col)
    }
}

#[derive(Debug)]
pub struct Error {
    pub loc: Option<Loc>,
    pub msg: String,
    /// Further errors reported together with this one.
    pub also: Vec<Error>,
}

impl Error {
    pub fn at(loc: &Loc, msg: impl Into<String>) -> Self {
        Error { loc: Some(loc.clone()), msg: msg.into(), also: Vec::new() }
    }
    pub fn bare(msg: impl Into<String>) -> Self {
        Error { loc: None, msg: msg.into(), also: Vec::new() }
    }
    /// One error carrying all of them (`errs` must not be empty).
    pub fn many(mut errs: Vec<Error>) -> Self {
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

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------- AST

/// A `::`-separated path. Segments that are not identifiers come from strings.
pub type Path = Vec<String>;

pub fn show(p: &[String]) -> String {
    p.join("::")
}

#[derive(Debug, Clone)]
pub enum UseKind {
    /// `use a::b;` / `use a::b as x;`: the namespace (or a single item) under a name.
    Name(String),
    /// `use a::b::*;`
    Glob,
    /// `use a::b::{X, Y as Z};`
    Names(Vec<(String, String)>),
}

#[derive(Debug)]
pub enum Item {
    Use { path: Path, kind: UseKind, loc: Loc },
    Part(PartDef),
    Interface(InterfaceDef),
    Module(ModuleDef),
}

#[derive(Debug)]
pub enum PartBase {
    Kicad(String),
    Part(Path),
}

#[derive(Debug)]
pub struct PinDecl {
    pub name: Option<String>,
    pub numbers: Vec<String>,
    pub dir: String,
}

#[derive(Debug)]
pub enum IfaceMap {
    /// ("TX1+", "TX1-"): in the order of the interface's signals.
    Pos(Vec<String>),
    /// (p = "TX1+", n = "TX1-")
    Named(Vec<(String, String)>),
}

#[derive(Debug)]
pub struct IfaceDecl {
    pub name: String,
    pub ty: Path,
    pub map: IfaceMap,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct PartDef {
    pub name: String,
    pub base: PartBase,
    pub fields: Vec<(String, String)>,
    pub pins: Vec<PinDecl>,
    pub ifaces: Vec<IfaceDecl>,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct InterfaceDef {
    pub name: String,
    /// (signal, optional direction): directions are not checked in v0.
    pub signals: Vec<(String, Option<String>)>,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct ModuleDef {
    pub name: String,
    /// (name, type): the type is a part (component port) or an interface.
    pub ports: Vec<(String, Option<Path>)>,
    pub body: Vec<Stmt>,
    pub loc: Loc,
}

#[derive(Debug)]
pub enum Stmt {
    Net(Vec<(String, Loc)>, Option<Path>),
    Nc(Vec<Node>),
    Bind(String, Call, Loc),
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
    Call(Option<String>, Call),
    Branch(Chain),
}

#[derive(Debug, Clone)]
pub struct Node {
    pub base: String,
    pub subs: Vec<String>,
    pub loc: Loc,
}

impl Node {
    pub fn show(&self) -> String {
        let mut s = self.base.clone();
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
    Named(String, Value, Loc),
}

// ---------------------------------------------------------------- cursor

struct Cursor {
    toks: Vec<TT>,
    pos: usize,
    end: Loc,
}

impl Cursor {
    fn new(toks: Vec<TT>, end: Loc) -> Self {
        Cursor { toks, pos: 0, end }
    }

    fn sub(&self, toks: Vec<TT>, end: Loc) -> Cursor {
        Cursor::new(toks, end)
    }

    fn loc(&self) -> Loc {
        match self.toks.get(self.pos) {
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
        self.toks.get(self.pos)
    }

    fn peek_at(&self, n: usize) -> Option<&TT> {
        self.toks.get(self.pos + n)
    }

    fn next(&mut self) -> Option<TT> {
        let t = self.toks.get(self.pos).cloned();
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
        matches!(self.peek(), Some(TT::Punct('-', Spacing::Joint, _)))
            && self.is_punct_at(1, '-')
    }

    /// `::` at offset n
    fn is_path_sep_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TT::Punct(':', Spacing::Joint, _)))
            && self.is_punct_at(n + 1, ':')
    }

    fn is_path_sep(&self) -> bool {
        self.is_path_sep_at(0)
    }

    /// `=` that is not part of `==` or `=>`.
    fn is_assign_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TT::Punct('=', Spacing::Alone, _)))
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
        match self.peek() {
            Some(TT::Ident(i, _)) => {
                let s = i.clone();
                self.pos += 1;
                Ok(s)
            }
            _ => self.err(format!("expected a name, found {}", self.describe())),
        }
    }

    fn expect_group(&mut self, d: Delim) -> Result<(Vec<TT>, Loc)> {
        match self.peek() {
            Some(TT::Group(g, toks, _, close)) if *g == d => {
                let r = (toks.clone(), close.clone());
                self.pos += 1;
                Ok(r)
            }
            _ => self.err(format!("expected `{}`, found {}", d.open(), self.describe())),
        }
    }

    fn expect_string(&mut self) -> Result<String> {
        match self.peek() {
            Some(TT::Literal(l, _)) => match unquote(l) {
                Some(s) => {
                    self.pos += 1;
                    Ok(s)
                }
                None => self.err("expected a string"),
            },
            _ => self.err(format!("expected a string, found {}", self.describe())),
        }
    }

    /// A path segment: identifier or string.
    fn expect_seg(&mut self) -> Result<String> {
        if self.is_string_at(0) { self.expect_string() } else { self.expect_ident() }
    }

    fn parse_path(&mut self) -> Result<Path> {
        let mut p = vec![self.expect_seg()?];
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

const ITEM_KWS: [&str; 4] = ["use", "part", "interface", "module"];

/// Parses as much as it can: the items that parsed, and every error
/// (lexical and syntactic). A broken item is left out; a broken statement or
/// part entry is left out of its item.
pub fn parse_partial(src: &str, file: &str) -> (Vec<Item>, Vec<Error>) {
    let lexed = lex::lex(src, file);
    let lines = src.lines().count().max(1);
    let mut c = Cursor::new(lexed.toks, Loc { file: file.to_string(), line: lines, col: 1 });
    let mut items = Vec::new();
    let mut errs = Vec::new();
    while !c.done() {
        match parse_item(&mut c, &mut errs) {
            Ok(it) => items.push(it),
            Err(e) => {
                errs.push(e);
                c.next();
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
    let mut path = vec![c.expect_seg()?];
    let mut kind = None;
    while c.is_path_sep() {
        c.pos += 2;
        if c.is_punct('*') {
            c.next();
            kind = Some(UseKind::Glob);
            break;
        }
        if c.is_group_at(0, Delim::Brace) {
            let (ts, end) = c.expect_group(Delim::Brace)?;
            let mut b = c.sub(ts, end);
            let mut names = Vec::new();
            while !b.done() {
                let n = b.expect_seg()?;
                let alias = if b.is_kw("as") {
                    b.next();
                    b.expect_ident()?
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
            UseKind::Name(c.expect_ident()?)
        }
        None => UseKind::Name(path.last().unwrap().clone()),
    };
    c.expect_punct(';')?;
    Ok(Item::Use { path, kind, loc })
}

fn parse_item(c: &mut Cursor, errs: &mut Vec<Error>) -> Result<Item> {
    let loc = c.loc();
    if c.is_kw("use") {
        c.next();
        return parse_use(c, loc);
    }
    if c.is_kw("part") {
        c.next();
        let name = c.expect_ident()?;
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
        while !b.done() {
            if let Err(e) = parse_part_entry(&mut b, &mut fields, &mut pins, &mut ifaces) {
                errs.push(e);
                b.skip_stmt();
            }
        }
        return Ok(Item::Part(PartDef { name, base, fields, pins, ifaces, loc }));
    }
    if c.is_kw("interface") {
        c.next();
        let name = c.expect_ident()?;
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut signals = Vec::new();
        while !b.done() {
            let r = (|| {
                let s = b.expect_ident()?;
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
        return Ok(Item::Interface(InterfaceDef { name, signals, loc }));
    }
    if c.is_kw("module") {
        c.next();
        let name = c.expect_ident()?;
        let (ps, pend) = c.expect_group(Delim::Paren)?;
        let mut p = c.sub(ps, pend);
        let mut ports = Vec::new();
        while !p.done() {
            let pname = p.expect_ident()?;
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
        return Ok(Item::Module(ModuleDef { name, ports, body: stmts, loc }));
    }
    c.err(format!("expected a definition (`use`, `part`, `interface`, `module`), found {}", c.describe()))
}

/// One entry of a part body: `pin`, `pins`, `iface` or a field.
fn parse_part_entry(
    b: &mut Cursor,
    fields: &mut Vec<(String, String)>,
    pins: &mut Vec<PinDecl>,
    ifaces: &mut Vec<IfaceDecl>,
) -> Result<()> {
    if b.is_kw("pin") {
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
        let name = b.expect_ident()?;
        b.expect_punct(':')?;
        let ty = b.parse_path()?;
        b.expect_punct('=')?;
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut m = b.sub(ts, end);
        let map = if m.is_ident_at(0) && m.is_assign_at(1) {
            let mut v = Vec::new();
            while !m.done() {
                let sig = m.expect_ident()?;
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
        let key = b.expect_ident()?;
        b.expect_punct('=')?;
        let v = match parse_value(b)? {
            Value::Text(t) => t,
            Value::Node(n) => n.base,
            Value::Tuple(_, l) => return Err(Error::at(&l, "a field takes a single value")),
        };
        b.expect_punct(';')?;
        fields.push((key, v));
    }
    Ok(())
}

fn parse_pin_tok(c: &mut Cursor) -> Result<String> {
    match c.peek() {
        Some(TT::Ident(i, _)) => {
            let s = i.clone();
            c.next();
            Ok(s)
        }
        Some(TT::Literal(l, _)) => {
            let s = l.clone();
            c.next();
            Ok(unquote(&s).unwrap_or(s))
        }
        _ => c.err(format!("expected a pin name or number, found {}", c.describe())),
    }
}

fn parse_pin_list(c: &mut Cursor) -> Result<Vec<String>> {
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
            let l = c.loc();
            names.push((c.expect_ident()?, l));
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
        let name = c.expect_ident()?;
        c.next();
        let call = parse_call(c)?;
        c.expect_punct(';')?;
        return Ok(Stmt::Bind(name, call, loc));
    }
    let chain = parse_chain(c)?;
    c.expect_punct(';')?;
    Ok(Stmt::Chain(chain))
}

fn parse_chain(c: &mut Cursor) -> Result<Chain> {
    let loc = c.loc();
    let mut elems = vec![parse_elem(c)?];
    loop {
        if c.is_dash2() {
            c.pos += 2;
        } else if c.is_punct('~') {
            c.next();
        } else {
            break;
        }
        elems.push(parse_elem(c)?);
    }
    Ok(Chain { elems, loc })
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

fn parse_elem(c: &mut Cursor) -> Result<Elem> {
    if c.is_group_at(0, Delim::Bracket) {
        let (ts, end) = c.expect_group(Delim::Bracket)?;
        let mut b = c.sub(ts, end);
        let chain = parse_chain(&mut b)?;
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
        let name = c.expect_ident()?;
        c.next();
        return Ok(Elem::Call(Some(name), parse_call(c)?));
    }
    if c.is_call_ahead() {
        return Ok(Elem::Call(None, parse_call(c)?));
    }
    Ok(Elem::Node(parse_node(c)?))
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
            let k = a.expect_ident()?;
            a.next();
            args.push(Arg::Named(k, parse_value(&mut a)?, l));
        } else {
            args.push(Arg::Pos(parse_value(&mut a)?));
        }
        if !a.done() {
            a.expect_punct(',')?;
        }
    }
    Ok(Call { callee, args, loc })
}

fn parse_value(c: &mut Cursor) -> Result<Value> {
    // minus sign in front of a number
    if c.is_punct('-') && matches!(c.peek_at(1), Some(TT::Literal(..))) {
        c.next();
        if let Some(TT::Literal(l, _)) = c.next() {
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
    let base = c.expect_ident()?;
    let mut subs = Vec::new();
    loop {
        if c.is_punct('.') {
            c.next();
            subs.push(match c.next() {
                Some(TT::Ident(i, _)) => i,
                Some(TT::Literal(l, _)) => l,
                _ => return Err(Error::at(&loc, "expected a pin, port or signal name after `.`")),
            });
        } else if matches!(c.peek(), Some(TT::Group(Delim::Bracket, inner, ..))
            if matches!(inner.first(), Some(TT::Literal(l, _)) if l.starts_with('"')))
        {
            // u["D+"]: a pin whose name is not an identifier. A `[` that does not
            // start with a string is a chain branch, not an index.
            let (ts, end) = c.expect_group(Delim::Bracket)?;
            let mut b = c.sub(ts, end);
            subs.push(b.expect_string()?);
            if !b.done() {
                return b.err("expected `]`");
            }
        } else {
            break;
        }
    }
    Ok(Node { base, subs, loc })
}
