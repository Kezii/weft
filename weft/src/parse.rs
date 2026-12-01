//! Parser for the v0 subset. It works on `proc_macro2` token trees, so every
//! accepted file is also valid input for a Rust macro.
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

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use std::fmt;
use std::str::FromStr;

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
}

impl Error {
    pub fn at(loc: &Loc, msg: impl Into<String>) -> Self {
        Error { loc: Some(loc.clone()), msg: msg.into() }
    }
    pub fn bare(msg: impl Into<String>) -> Self {
        Error { loc: None, msg: msg.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match &self.loc {
            Some(l) => write!(f, "{l}: error: {}", self.msg),
            None => write!(f, "error: {}", self.msg),
        }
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

struct Cursor<'a> {
    toks: Vec<TokenTree>,
    pos: usize,
    file: &'a str,
    end: Loc,
}

impl<'a> Cursor<'a> {
    fn new(ts: TokenStream, file: &'a str, end: Loc) -> Self {
        Cursor { toks: ts.into_iter().collect(), pos: 0, file, end }
    }

    fn sub(&self, ts: TokenStream, end: Loc) -> Cursor<'a> {
        Cursor::new(ts, self.file, end)
    }

    fn loc_of(&self, t: &TokenTree) -> Loc {
        let s = t.span().start();
        Loc { file: self.file.to_string(), line: s.line, col: s.column + 1 }
    }

    fn loc(&self) -> Loc {
        match self.toks.get(self.pos) {
            Some(t) => self.loc_of(t),
            None => self.end.clone(),
        }
    }

    fn done(&self) -> bool {
        self.pos >= self.toks.len()
    }

    fn peek(&self) -> Option<&TokenTree> {
        self.toks.get(self.pos)
    }

    fn peek_at(&self, n: usize) -> Option<&TokenTree> {
        self.toks.get(self.pos + n)
    }

    fn next(&mut self) -> Option<TokenTree> {
        let t = self.toks.get(self.pos).cloned();
        self.pos += 1;
        t
    }

    fn is_punct_at(&self, n: usize, c: char) -> bool {
        matches!(self.peek_at(n), Some(TokenTree::Punct(p)) if p.as_char() == c)
    }

    fn is_punct(&self, c: char) -> bool {
        self.is_punct_at(0, c)
    }

    /// `--`: two consecutive '-', the first one with Joint spacing.
    fn is_dash2(&self) -> bool {
        matches!(self.peek(), Some(TokenTree::Punct(p)) if p.as_char() == '-' && p.spacing() == Spacing::Joint)
            && self.is_punct_at(1, '-')
    }

    /// `::` at offset n
    fn is_path_sep_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TokenTree::Punct(p)) if p.as_char() == ':' && p.spacing() == Spacing::Joint)
            && self.is_punct_at(n + 1, ':')
    }

    fn is_path_sep(&self) -> bool {
        self.is_path_sep_at(0)
    }

    /// `=` that is not part of `==` or `=>`.
    fn is_assign_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TokenTree::Punct(p)) if p.as_char() == '=' && p.spacing() == Spacing::Alone)
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(TokenTree::Ident(i)) if i == kw)
    }

    fn is_ident_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TokenTree::Ident(_)))
    }

    fn is_string_at(&self, n: usize) -> bool {
        matches!(self.peek_at(n), Some(TokenTree::Literal(l)) if l.to_string().starts_with('"'))
    }

    fn is_group_at(&self, n: usize, d: Delimiter) -> bool {
        matches!(self.peek_at(n), Some(TokenTree::Group(g)) if g.delimiter() == d)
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
            Some(TokenTree::Ident(i)) => {
                let s = i.to_string();
                self.pos += 1;
                Ok(s)
            }
            _ => self.err(format!("expected a name, found {}", self.describe())),
        }
    }

    fn expect_group(&mut self, d: Delimiter) -> Result<(TokenStream, Loc)> {
        match self.peek() {
            Some(TokenTree::Group(g)) if g.delimiter() == d => {
                let g = g.clone();
                self.pos += 1;
                let e = g.span_close().start();
                Ok((g.stream(), Loc { file: self.file.to_string(), line: e.line, col: e.column + 1 }))
            }
            _ => {
                let want = match d {
                    Delimiter::Brace => "`{`",
                    Delimiter::Parenthesis => "`(`",
                    Delimiter::Bracket => "`[`",
                    Delimiter::None => "group",
                };
                self.err(format!("expected {want}, found {}", self.describe()))
            }
        }
    }

    fn expect_string(&mut self) -> Result<String> {
        match self.peek() {
            Some(TokenTree::Literal(l)) => match unquote(&l.to_string()) {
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
            return self.is_group_at(n, Delimiter::Parenthesis);
        }
    }

    fn describe(&self) -> String {
        match self.peek() {
            None => "the end of the block".into(),
            Some(TokenTree::Group(g)) => match g.delimiter() {
                Delimiter::Brace => "`{`".into(),
                Delimiter::Parenthesis => "`(`".into(),
                Delimiter::Bracket => "`[`".into(),
                Delimiter::None => "a group".into(),
            },
            Some(t) => format!("`{t}`"),
        }
    }
}

fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::new();
    let mut it = inner.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next()? {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                o => out.push(o),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

// ---------------------------------------------------------------- parser

pub fn parse_file(src: &str, file: &str) -> Result<Vec<Item>> {
    let ts = TokenStream::from_str(src).map_err(|e| {
        let s = e.span().start();
        Error::at(
            &Loc { file: file.to_string(), line: s.line, col: s.column + 1 },
            "invalid token (see the lexical rules in design/spec.md §0)",
        )
    })?;
    let lines = src.lines().count().max(1);
    let mut c = Cursor::new(ts, file, Loc { file: file.to_string(), line: lines, col: 1 });
    let mut items = Vec::new();
    while !c.done() {
        items.push(parse_item(&mut c)?);
    }
    Ok(items)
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
        if c.is_group_at(0, Delimiter::Brace) {
            let (ts, end) = c.expect_group(Delimiter::Brace)?;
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

fn parse_item(c: &mut Cursor) -> Result<Item> {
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
        let (body, end) = c.expect_group(Delimiter::Brace)?;
        let mut b = c.sub(body, end);
        let mut fields = Vec::new();
        let mut pins = Vec::new();
        let mut ifaces = Vec::new();
        while !b.done() {
            if b.is_kw("pin") {
                b.next();
                let name = parse_pin_tok(&mut b)?;
                b.expect_punct('=')?;
                let numbers = parse_pin_list(&mut b)?;
                b.expect_punct(':')?;
                let dir = b.expect_ident()?;
                b.expect_punct(';')?;
                pins.push(PinDecl { name: Some(name), numbers, dir });
            } else if b.is_kw("pins") {
                b.next();
                let numbers = parse_pin_list(&mut b)?;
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
                let (ts, end) = b.expect_group(Delimiter::Parenthesis)?;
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
                let v = match parse_value(&mut b)? {
                    Value::Text(t) => t,
                    Value::Node(n) => n.base,
                    Value::Tuple(_, l) => return Err(Error::at(&l, "a field takes a single value")),
                };
                b.expect_punct(';')?;
                fields.push((key, v));
            }
        }
        return Ok(Item::Part(PartDef { name, base, fields, pins, ifaces, loc }));
    }
    if c.is_kw("interface") {
        c.next();
        let name = c.expect_ident()?;
        let (body, end) = c.expect_group(Delimiter::Brace)?;
        let mut b = c.sub(body, end);
        let mut signals = Vec::new();
        while !b.done() {
            let s = b.expect_ident()?;
            let dir = if b.is_punct(':') {
                b.next();
                Some(b.expect_ident()?)
            } else {
                None
            };
            b.expect_punct(';')?;
            signals.push((s, dir));
        }
        return Ok(Item::Interface(InterfaceDef { name, signals, loc }));
    }
    if c.is_kw("module") {
        c.next();
        let name = c.expect_ident()?;
        let (ps, pend) = c.expect_group(Delimiter::Parenthesis)?;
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
        let (body, end) = c.expect_group(Delimiter::Brace)?;
        let mut b = c.sub(body, end);
        let mut stmts = Vec::new();
        while !b.done() {
            stmts.push(parse_stmt(&mut b)?);
        }
        return Ok(Item::Module(ModuleDef { name, ports, body: stmts, loc }));
    }
    c.err(format!("expected a definition (`use`, `part`, `interface`, `module`), found {}", c.describe()))
}

fn parse_pin_tok(c: &mut Cursor) -> Result<String> {
    match c.peek() {
        Some(TokenTree::Ident(i)) => {
            let s = i.to_string();
            c.next();
            Ok(s)
        }
        Some(TokenTree::Literal(l)) => {
            let s = l.to_string();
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
    let (ts, end) = c.expect_group(Delimiter::Parenthesis)?;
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
    if c.is_group_at(0, Delimiter::Bracket) {
        let (ts, end) = c.expect_group(Delimiter::Bracket)?;
        let mut b = c.sub(ts, end);
        let chain = parse_chain(&mut b)?;
        if !b.done() {
            return b.err(format!("expected `]`, found {}", b.describe()));
        }
        return Ok(Elem::Branch(chain));
    }
    if c.is_group_at(0, Delimiter::Parenthesis) {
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
    let (ts, end) = c.expect_group(Delimiter::Parenthesis)?;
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
    if c.is_punct('-') && matches!(c.peek_at(1), Some(TokenTree::Literal(_))) {
        c.next();
        if let Some(TokenTree::Literal(l)) = c.next() {
            return Ok(Value::Text(format!("-{l}")));
        }
    }
    match c.peek() {
        Some(TokenTree::Literal(l)) => {
            let s = l.to_string();
            c.next();
            Ok(Value::Text(unquote(&s).unwrap_or(s)))
        }
        Some(TokenTree::Ident(_)) => Ok(Value::Node(parse_node(c)?)),
        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => {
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
                Some(TokenTree::Ident(i)) => i.to_string(),
                Some(TokenTree::Literal(l)) => l.to_string(),
                _ => return Err(Error::at(&loc, "expected a pin, port or signal name after `.`")),
            });
        } else if matches!(c.peek(), Some(TokenTree::Group(g))
            if g.delimiter() == Delimiter::Bracket
                && matches!(g.stream().into_iter().next(), Some(TokenTree::Literal(l)) if l.to_string().starts_with('"')))
        {
            // u["D+"]: a pin whose name is not an identifier. A `[` that does not
            // start with a string is a chain branch, not an index.
            let (ts, end) = c.expect_group(Delimiter::Bracket)?;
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
