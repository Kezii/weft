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
//!          | "interface" IDENT "{" (IDENT ("[" expr "]")? STRING? ("@" nspec)* (":" path)? ";")* "}"
//!          | "module" IDENT "(" (port ("," port)*)? ")" ("ends" "(" IDENT "," IDENT ")")? "{" stmt* "}"
//!          | "netclass" IDENT "{" (IDENT "=" value ";")* "}"
//!          | "bom" "{" entry* "}"
//! entry   := path ("(" (value ("," seg "=" value)* | seg "=" value ("," seg "=" value)*) ")")? "{" (seg "=" value ";")* "}"
//! upath   := seg ("::" seg)* ("::" "*" | "::" "{" uname ("," uname)* "}")? ("as" IDENT)?
//! uname   := seg ("as" IDENT)?
//! seg     := IDENT | STRING                 // kicad::"74xx"
//! path    := seg ("::" seg)*                // Device::R
//! vrange  := VOLTS (".." VOLTS)?            // 3.3V, 0V, 5V..9V
//! nspec   := vrange | OHMS | path           // 3.3V, 90ohm, UsbSs
//! pbody   := "pin" PTOK "=" PTOK ("," PTOK)* ("@" vrange)? ":" IDENT ";"
//!          | "pins" PTOK ("," PTOK)* ("@" vrange)? ":" IDENT ";"
//!          | "alias" PTOK ("," PTOK)* "=" PTOK ("@" vrange)? (":" IDENT)? ";"
//!          | "dir" PTOK ("," PTOK)* ("@" vrange (":" IDENT)? | ":" IDENT) ";"
//!          | "domain" PTOK ":" PTOK ("," PTOK)* ";"
//!          | "swappable" "(" PTOK ("," PTOK)* ")" ";"
//!          | "iface" IDENT ("[" expr "]")? ("@" nspec)* (":" path)? "=" igroup ";"
//!          | "ends" "=" "(" PTOK "," PTOK ")" ";"
//!          | ("polarized" | "fitted" | "bom") "=" ("true" | "false") ";"
//!          | IDENT "=" value ";"
//! igroup  := "(" (ival ("," ival)* | starget "=" ival ("," ...)*) ")"
//! ival    := PTOK | igroup
//! starget := IDENT ("." IDENT | "[" expr "]")*
//! port    := "const" IDENT ("=" scalar)?
//!          | IDENT ("[" expr "]")? ("@" nspec)* (":" path ("[" expr "]")?)?
//! stmt    := "net" IDENT ("[" expr "]")? STRING? ("@" nspec)* ("," ...)* (":" path ("[" expr "]")?)? ";"
//!          | "nc" node ("," node)* ";"
//!          | IDENT ("[" expr "]")? "=" call ";"
//!          | chain ";"
//! chain   := elem (("--" | "~") elem)*   (`~` between nodes, `--` next to a part)
//! elem    := atom "*" elem | "[" chain "]" | "(" node ("," node)+ ")"
//!          | IDENT ":" call ends? | call ends? | node
//! ends    := "[" PTOK "," PTOK "]"         // the pins that are the two ends, left first
//! call    := path "(" (arg ("," arg)*)? ")"
//! arg     := IDENT "=" value | value
//! node    := IDENT ("." "chunks" "(" expr ")" | "." (IDENT | INT) | "[" STRING "]" | "[" ("..," )? slice ("," slice)* "]")*
//! slice   := expr ((".." | "..=") expr)?
//! expr    := expr ("+" | "-" | "*" | "/" | "%") expr | "-" expr | atom
//! atom    := INT | IDENT | "(" expr ")"
//! value   := STRING | NUMBER | "[" value ("," value)* "]" | expr | node | "(" node ("," node)+ ")"
//! ```

pub use crate::ast::*;
pub use crate::diag::{Error, Fix, LineIndex, Loc, Result, Span};
use crate::lex::{self, Delim, Spacing, TT};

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

    /// `..=` at cursor
    fn is_dot2_eq(&self) -> bool {
        matches!(self.peek(), Some(TT::Punct('.', Spacing::Joint, _)))
            && matches!(self.peek_at(1), Some(TT::Punct('.', Spacing::Joint, _)))
            && self.is_punct_at(2, '=')
    }

    /// `..` (not `..=`) at cursor
    fn is_dot2(&self) -> bool {
        matches!(self.peek(), Some(TT::Punct('.', Spacing::Joint, _))) && self.is_punct_at(1, '.') && !self.is_dot2_eq()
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

const ITEM_KWS: [&str; 6] = ["use", "part", "interface", "module", "netclass", "bom"];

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
        let mut part_def = PartDef {
            name,
            base,
            fields: Vec::new(),
            pins: Vec::new(),
            aliases: Vec::new(),
            dirs: Vec::new(),
            domains: Vec::new(),
            swappables: Vec::new(),
            ifaces: Vec::new(),
            ends: None,
            polarized: None,
            fitted: None,
            in_bom: None,
            loc,
            end: b.end.clone(),
        };
        while !b.done() {
            if let Err(e) = parse_part_entry(&mut b, &mut part_def) {
                errs.push(e);
                b.skip_stmt();
            }
        }
        return Ok(Item::Part(part_def));
    }
    if c.is_kw("interface") {
        c.next();
        let name = c.expect_name()?;
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut signals = Vec::new();
        while !b.done() {
            let r = (|| {
                let sloc = b.loc();
                let s = b.expect_name()?;
                let len = parse_opt_bracket_len(&mut b)?;
                let export = if b.is_string_at(0) {
                    let eloc = b.loc();
                    let exp = b.expect_string()?;
                    if exp.is_empty() {
                        return Err(Error::at(&eloc, "signal export name cannot be empty"));
                    }
                    Some((exp, eloc))
                } else {
                    None
                };
                let spec = parse_net_spec(&mut b)?;
                let ty = if b.is_punct(':') {
                    b.next();
                    Some(b.parse_path()?)
                } else {
                    None
                };
                b.expect_punct(';')?;
                Ok(SignalDecl { name: s, len, export, spec, ty, loc: sloc })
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
            let port = if p.is_kw("const") {
                p.next();
                let pname = p.expect_name()?;
                let default = if p.is_assign_at(0) {
                    p.next();
                    Some(parse_scalar_value(&mut p)?)
                } else {
                    None
                };
                PortDef { name: pname, kind: PortKind::Const { default } }
            } else {
                let pname = p.expect_name()?;
                let len = parse_opt_bracket_len(&mut p)?;
                let spec = parse_net_spec(&mut p)?;
                let spec = (!spec.is_empty()).then(|| Box::new(spec));
                let (ty, ty_len) = if p.is_punct(':') {
                    p.next();
                    let t = p.parse_path()?;
                    let tl = parse_opt_bracket_len(&mut p)?;
                    (Some(t), tl)
                } else {
                    (None, None)
                };
                if len.is_some() && ty_len.is_some() {
                    return Err(Error::at(
                        &pname.loc,
                        format!("array length specified twice on port `{pname}`: write `{pname}[N]: T` or `{pname}: T[N]`"),
                    ));
                }
                PortDef { name: pname, kind: PortKind::Port { len, spec, ty, ty_len } }
            };
            ports.push(port);
            if !p.done() {
                p.expect_punct(',')?;
            }
        }
        let ends = if c.is_kw("ends") {
            let eloc = c.loc();
            c.next();
            let (ets, eend) = c.expect_group(Delim::Paren)?;
            let mut e = c.sub(ets, eend);
            let left = e.expect_name()?;
            e.expect_punct(',')?;
            let right = e.expect_name()?;
            if !e.done() {
                return e.err(format!("expected `)` after two end ports, found {}", e.describe()));
            }
            Some(Box::new(Ends { left, right, loc: eloc }))
        } else {
            None
        };
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let stmts = parse_stmt_block(&mut b, errs);
        return Ok(Item::Module(ModuleDef { name, ports, ends, body: stmts, loc, end: b.end }));
    }
    if c.is_kw("netclass") {
        c.next();
        let name = c.expect_name()?;
        let (body, end) = c.expect_group(Delim::Brace)?;
        let mut b = c.sub(body, end);
        let mut fields: Vec<(Name, String, Loc)> = Vec::new();
        while !b.done() {
            let r = (|| {
                let key = b.expect_name()?;
                if fields.iter().any(|(k, ..)| *k == key) {
                    return Err(Error::at(&key.loc, format!("field `{key}` set twice in netclass `{name}`")));
                }
                b.expect_punct('=')?;
                let vloc = b.loc();
                let v = parse_scalar_value(&mut b)?;
                b.expect_punct(';')?;
                Ok((key, v, vloc))
            })();
            match r {
                Ok(f) => fields.push(f),
                Err(e) => {
                    errs.push(e);
                    b.skip_stmt();
                }
            }
        }
        return Ok(Item::Netclass(NetclassDef { name, fields, loc, end: b.end }));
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
    c.err(format!("expected a definition (`use`, `part`, `interface`, `module`, `netclass`, `bom`), found {}", c.describe()))
}

/// `Part(value, field = val, ...) { field = value; ... }` or `Part { ... }`.
fn parse_bom_entry(b: &mut Cursor, errs: &mut Vec<Error>) -> Result<BomEntry> {
    let loc = b.loc();
    let part = b.parse_path()?;
    let mut head_end = part.names.last().map(|n| {
        let len = n.text.chars().count() + 2 * usize::from(n.quoted);
        Loc { col: n.loc.col + len - 1, ..n.loc.clone() }
    });
    let mut value = None;
    let mut selectors: Vec<(Name, String)> = Vec::new();
    let bom_scalar = |a: &mut Cursor| -> Result<String> {
        match parse_value(a)? {
            Value::Text(t) => Ok(t),
            Value::Node(n) if n.subs.is_empty() => Ok(n.base.text),
            Value::Node(n) => Err(Error::at(&n.loc, "expected a value, found a pin reference")),
            Value::Tuple(_, l) | Value::Array(_, l) => Err(Error::at(&l, "expected a single value, not a tuple or array")),
            Value::Expr(e) => Err(Error::at(e.loc(), "expected a single value, not an expression")),
        }
    };
    if b.is_group_at(0, Delim::Paren) {
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut a = b.sub(ts, end);
        if a.done() {
            return a.err(format!("expected a value: `{} {{ ... }}` applies to every value", show(&part)));
        }
        let mut comma_loc: Option<Loc> = None;
        while !a.done() {
            if (a.is_ident_at(0) || a.is_string_at(0)) && a.is_assign_at(1) {
                let key = a.expect_seg()?;
                a.next();
                if key.text == "value" {
                    return Err(Error::at(&key.loc, "the value goes first without `value =`: `Part(value, ...)`"));
                }
                if selectors.iter().any(|(k, _)| *k == key) {
                    return Err(Error::at(&key.loc, format!("selector `{key}` set twice")));
                }
                let v = bom_scalar(&mut a)?;
                selectors.push((key, v));
            } else {
                if value.is_some() || !selectors.is_empty() {
                    let loc = comma_loc.unwrap_or_else(|| a.loc());
                    return Err(Error::at(&loc, "a BOM entry takes a single value"));
                }
                value = Some(bom_scalar(&mut a)?);
            }
            if !a.done() {
                comma_loc = Some(a.loc());
                a.expect_punct(',')?;
            }
        }
        head_end = Some(a.end);
    }
    let (body, end) = b.expect_group(Delim::Brace)?;
    let mut f = b.sub(body, end);
    let mut fields: Vec<(Name, String)> = Vec::new();
    let mut fitted: Option<bool> = None;
    let mut in_bom: Option<bool> = None;
    while !f.done() {
        // None: `fitted` / `bom`, which are booleans, not text fields
        let r = (|| {
            let key = f.expect_seg()?;
            f.expect_punct('=')?;
            if matches!(key.text.as_str(), "fitted" | "bom") {
                let vloc = f.loc();
                let v = match parse_value(&mut f)? {
                    Value::Node(n) if n.subs.is_empty() && matches!(n.base.text.as_str(), "true" | "false") => n.base.text == "true",
                    _ => return Err(Error::at(&vloc, format!("field `{}` takes `true` or `false`", key.text))),
                };
                f.expect_punct(';')?;
                let slot = if key.text == "fitted" { &mut fitted } else { &mut in_bom };
                if slot.is_some() {
                    return Err(Error::at(&key.loc, format!("field `{}` set twice", key.text)));
                }
                *slot = Some(v);
                return Ok(None);
            }
            let v = match parse_value(&mut f)? {
                Value::Text(t) => t,
                Value::Node(n) if n.subs.is_empty() => n.base.text,
                Value::Node(n) => return Err(Error::at(&n.loc, "expected a value, found a pin reference")),
                Value::Tuple(_, l) | Value::Array(_, l) => return Err(Error::at(&l, "a field takes a single value")),
                Value::Expr(e) => return Err(Error::at(e.loc(), "a field takes a single value, not an expression")),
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
    Ok(BomEntry { part, value, selectors, fields, fitted, in_bom, head_end: head_end.unwrap_or_else(|| loc.clone()), loc, end: f.end })
}

/// One entry of a part body: `pin`, `pins`, `alias`, `dir`, `iface`, boolean flags, or a field.
fn parse_part_entry(b: &mut Cursor, pd: &mut PartDef) -> Result<()> {
    if b.is_kw("ends") && b.is_assign_at(1) {
        let eloc = b.loc();
        if pd.ends.is_some() {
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
        pd.ends = Some(Box::new(Ends { left, right, loc }));
    } else if (b.is_kw("polarized") || b.is_kw("fitted") || b.is_kw("bom")) && b.is_assign_at(1) {
        let floc = b.loc();
        let kw = b.expect_ident()?;
        let slot = match kw.as_str() {
            "polarized" => &mut pd.polarized,
            "fitted" => &mut pd.fitted,
            "bom" => &mut pd.in_bom,
            _ => unreachable!(),
        };
        if slot.is_some() {
            return Err(Error::at(&floc, format!("`{kw}` set twice")));
        }
        b.next();
        let vloc = b.loc();
        let v = b.expect_ident().unwrap_or_default();
        let flag = match v.as_str() {
            "true" => true,
            "false" => false,
            _ => return Err(Error::at(&vloc, format!("`{kw}` takes `true` or `false`"))),
        };
        b.expect_punct(';')?;
        *slot = Some(flag);
    } else if b.is_kw("pin") && !b.is_assign_at(1) {
        b.next();
        let name = parse_pin_tok(b)?;
        b.expect_punct('=')?;
        let numbers = parse_pin_list(b)?;
        let voltage = parse_opt_vrange(b)?;
        b.expect_punct(':')?;
        let dir = b.expect_ident()?;
        b.expect_punct(';')?;
        pd.pins.push(PinDecl { name: Some(name), numbers, voltage, dir });
    } else if b.is_kw("pins") && !b.is_assign_at(1) {
        b.next();
        let numbers = parse_pin_list(b)?;
        let voltage = parse_opt_vrange(b)?;
        b.expect_punct(':')?;
        let dir = b.expect_ident()?;
        b.expect_punct(';')?;
        pd.pins.push(PinDecl { name: None, numbers, voltage, dir });
    } else if b.is_kw("alias") && !b.is_assign_at(1) {
        let aloc = b.loc();
        b.next();
        let names = parse_pin_list(b)?;
        b.expect_punct('=')?;
        let target = parse_pin_tok(b)?;
        let voltage = parse_opt_vrange(b)?;
        let dir = if b.is_punct(':') {
            b.next();
            let dl = b.loc();
            Some((b.expect_ident()?, dl))
        } else {
            None
        };
        b.expect_punct(';')?;
        pd.aliases.push(AliasDecl { names, target, voltage, dir, loc: aloc });
    } else if b.is_kw("dir") && !b.is_assign_at(1) {
        let dloc = b.loc();
        b.next();
        let pins = parse_pin_list(b)?;
        let voltage = parse_opt_vrange(b)?;
        let dir = if b.is_punct(':') {
            b.next();
            Some(b.expect_ident()?)
        } else if voltage.is_some() {
            None
        } else {
            b.expect_punct(':')?;
            unreachable!()
        };
        b.expect_punct(';')?;
        pd.dirs.push(DirDecl { pins, voltage, dir, loc: dloc });
    } else if b.is_kw("domain") && !b.is_assign_at(1) {
        let dloc = b.loc();
        b.next();
        let supply = parse_pin_tok(b)?;
        b.expect_punct(':')?;
        let members = parse_pin_list(b)?;
        b.expect_punct(';')?;
        pd.domains.push(DomainDecl { supply, members, loc: dloc });
    } else if b.is_kw("swappable") && b.is_group_at(1, Delim::Paren) {
        let sloc = b.loc();
        b.next();
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut sub = b.sub(ts, end);
        if sub.done() {
            return Err(Error::at(&sloc, "`swappable(...)` requires pins or array interfaces"));
        }
        let items = parse_pin_list(&mut sub)?;
        if !sub.done() {
            return sub.err(format!("expected `)`, found {}", sub.describe()));
        }
        b.expect_punct(';')?;
        pd.swappables.push(PartSwapDecl { items, loc: sloc });
    } else if b.is_kw("iface") && b.is_ident_at(1) {
        let iloc = b.loc();
        b.next();
        let name = b.expect_name()?;
        let len = parse_opt_bracket_len(b)?;
        let spec = parse_net_spec(b)?;
        let ty = if b.is_punct(':') {
            b.next();
            Some(b.parse_path()?)
        } else {
            None
        };
        if len.is_none() && ty.is_none() {
            return Err(Error::at(&name.loc, format!("expected `: Interface` or `[N]` after `iface {name}`")));
        }
        b.expect_punct('=')?;
        let (ts, end) = b.expect_group(Delim::Paren)?;
        let mut m = b.sub(ts, end);
        let map = parse_iface_map(&mut m)?;
        b.expect_punct(';')?;
        pd.ifaces.push(IfaceDecl { name, len, spec, ty, map, loc: iloc });
    } else {
        let key = b.expect_name()?;
        if pd.fields.iter().any(|(k, _)| k == &key.text) {
            return Err(Error::at(&key.loc, format!("field `{key}` set twice")));
        }
        b.expect_punct('=')?;
        let v = match parse_value(b)? {
            Value::Text(t) => t,
            Value::Node(n) if n.subs.is_empty() => n.base.text,
            Value::Node(n) => return Err(Error::at(&n.loc, "a field takes a single value, not a pin reference")),
            Value::Tuple(_, l) | Value::Array(_, l) => return Err(Error::at(&l, "a field takes a single value")),
            Value::Expr(e) => return Err(Error::at(e.loc(), "a field takes a single value, not an expression")),
        };
        b.expect_punct(';')?;
        pd.fields.push((key.text, v));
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

fn parse_volt_lit(c: &mut Cursor) -> Result<(f64, String, Loc)> {
    let start_loc = c.loc();
    let sign = if c.is_punct('-') {
        c.next();
        "-"
    } else if c.is_punct('+') {
        c.next();
        "+"
    } else {
        ""
    };
    let Some(TT::Literal(lit, _)) = c.peek() else {
        return Err(Error::at(&start_loc, format!("expected a voltage (e.g. `3.3V`, `0V`, `5V..9V`), found {}", c.describe())));
    };
    let lit = lit.clone();
    if lit.starts_with('"') || lit.starts_with('\'') {
        return Err(Error::at(&start_loc, format!("expected a voltage (e.g. `3.3V`, `0V`, `5V..9V`), found {}", c.describe())));
    }
    c.next();
    let raw = format!("{sign}{lit}");
    let Some(v) = parse_volts(&raw) else {
        return Err(Error::at(&start_loc, format!("expected a voltage with `V` unit (e.g. `3.3V`, `750mV`), found `{raw}`")));
    };
    Ok((v, raw, start_loc))
}

fn parse_opt_vrange(c: &mut Cursor) -> Result<Option<VRange>> {
    if !c.is_punct('@') {
        return Ok(None);
    }
    c.next();
    let (lo, lo_str, lo_loc) = parse_volt_lit(c)?;
    if c.is_dot2_eq() {
        return Err(Error::at(&c.loc(), "voltage ranges are inclusive: write `min..max` without `=`"));
    }
    if c.is_dot2() {
        c.pos += 2;
        let (hi, hi_str, _) = parse_volt_lit(c)?;
        if lo > hi + V_EPS {
            return Err(Error::at(&lo_loc, format!("invalid voltage range `{lo_str}..{hi_str}`: minimum exceeds maximum")));
        }
        Ok(Some(VRange { min: lo, max: hi, text: format!("{lo_str}..{hi_str}"), loc: lo_loc }))
    } else {
        Ok(Some(VRange { min: lo, max: lo, text: lo_str, loc: lo_loc }))
    }
}

fn parse_net_spec(c: &mut Cursor) -> Result<NetSpec> {
    let mut spec = NetSpec::default();
    while c.is_punct('@') {
        c.next();
        let start_loc = c.loc();
        let is_num_lit = c.is_punct('-')
            || c.is_punct('+')
            || matches!(c.peek(), Some(TT::Literal(l, _)) if !l.starts_with('"') && !l.starts_with('\''));
        if is_num_lit {
            let sign = if c.is_punct('-') {
                c.next();
                "-"
            } else if c.is_punct('+') {
                c.next();
                "+"
            } else {
                ""
            };
            let Some(TT::Literal(lit, _)) = c.peek() else {
                return Err(Error::at(&start_loc, format!("expected a voltage or impedance after `@`, found {}", c.describe())));
            };
            let lit = lit.clone();
            c.next();
            let raw = format!("{sign}{lit}");
            if sign.is_empty()
                && !c.is_dot2()
                && !c.is_dot2_eq()
                && let Some(ohms) = parse_ohms(&raw, false)
            {
                if spec.impedance.is_some() {
                    return Err(Error::at(&start_loc, "impedance specified twice after `@`"));
                }
                spec.impedance = Some((ohms, raw, start_loc));
            } else if let Some(lo) = parse_volts(&raw) {
                if spec.voltage.is_some() {
                    return Err(Error::at(&start_loc, "voltage specified twice after `@`"));
                }
                let vr = if c.is_dot2_eq() {
                    return Err(Error::at(&c.loc(), "voltage ranges are inclusive: write `min..max` without `=`"));
                } else if c.is_dot2() {
                    c.pos += 2;
                    let (hi, hi_str, _) = parse_volt_lit(c)?;
                    if lo > hi + V_EPS {
                        return Err(Error::at(&start_loc, format!("invalid voltage range `{raw}..{hi_str}`: minimum exceeds maximum")));
                    }
                    VRange { min: lo, max: hi, text: format!("{raw}..{hi_str}"), loc: start_loc }
                } else {
                    VRange { min: lo, max: lo, text: raw, loc: start_loc }
                };
                spec.voltage = Some(vr);
            } else {
                return Err(Error::at(
                    &start_loc,
                    format!("expected a voltage (`3.3V`, `5V..9V`), impedance (`90ohm`, `50Ω`), or netclass name, found `{raw}`"),
                ));
            }
        } else if c.is_ident_at(0) || c.is_string_at(0) {
            let path = c.parse_path()?;
            if spec.class.is_some() {
                return Err(Error::at(&start_loc, "netclass specified twice after `@`"));
            }
            spec.class = Some((path, start_loc));
        } else {
            return Err(Error::at(
                &start_loc,
                format!("expected a voltage (`3.3V`), impedance (`90ohm`), or netclass after `@`, found {}", c.describe()),
            ));
        }
    }
    Ok(spec)
}

fn parse_opt_bracket_len(c: &mut Cursor) -> Result<Option<IntExpr>> {
    if !c.is_group_at(0, Delim::Bracket) {
        return Ok(None);
    }
    let (ts, end) = c.expect_group(Delim::Bracket)?;
    let mut sub = c.sub(ts, end);
    if sub.done() {
        return sub.err("expected an array length inside `[...]`");
    }
    let e = parse_int_expr(&mut sub)?;
    if !sub.done() {
        return sub.err(format!("expected `]`, found {}", sub.describe()));
    }
    Ok(Some(e))
}

fn parse_sig_target(c: &mut Cursor) -> Result<SigTarget> {
    let loc = c.loc();
    let base = c.expect_name()?;
    let mut steps = Vec::new();
    loop {
        if c.is_punct('.') {
            c.next();
            steps.push(SigStep::Field(c.expect_name()?));
        } else if c.is_group_at(0, Delim::Bracket) {
            let iloc = c.loc();
            let (ts, end) = c.expect_group(Delim::Bracket)?;
            let mut b = c.sub(ts, end);
            let idx = parse_int_expr(&mut b)?;
            if !b.done() {
                return b.err(format!("expected `]`, found {}", b.describe()));
            }
            steps.push(SigStep::Index(idx, iloc));
        } else {
            break;
        }
    }
    Ok(SigTarget { base, steps, loc })
}

fn parse_iface_val(c: &mut Cursor) -> Result<IfaceVal> {
    if c.is_group_at(0, Delim::Paren) {
        let gloc = c.loc();
        let (ts, end) = c.expect_group(Delim::Paren)?;
        let mut sub = c.sub(ts, end);
        return Ok(IfaceVal::Group(parse_iface_map(&mut sub)?, gloc));
    }
    Ok(IfaceVal::Pin(parse_pin_tok(c)?))
}

fn parse_iface_map(m: &mut Cursor) -> Result<IfaceMap> {
    // Check whether the first top-level item has `=` before `,`.
    let mut k = 0;
    let mut has_eq = false;
    while let Some(t) = m.peek_at(k) {
        if matches!(t, TT::Punct(',', ..)) {
            break;
        }
        if m.is_assign_at(k) {
            has_eq = true;
            break;
        }
        k += 1;
    }
    if has_eq {
        let mut v = Vec::new();
        while !m.done() {
            let target = parse_sig_target(m)?;
            m.expect_punct('=')?;
            let val = parse_iface_val(m)?;
            v.push((target, val));
            if !m.done() {
                m.expect_punct(',')?;
            }
        }
        Ok(IfaceMap::Named(v))
    } else {
        let mut v = Vec::new();
        while !m.done() {
            v.push(parse_iface_val(m)?);
            if !m.done() {
                m.expect_punct(',')?;
            }
        }
        Ok(IfaceMap::Pos(v))
    }
}

fn parse_stmt_block(b: &mut Cursor, errs: &mut Vec<Error>) -> Vec<Stmt> {
    let mut stmts = Vec::new();
    while !b.done() {
        match parse_stmt(b) {
            Ok(st) => stmts.push(st),
            Err(e) => {
                errs.push(e);
                b.skip_stmt();
            }
        }
    }
    stmts
}

fn parse_stmt(c: &mut Cursor) -> Result<Stmt> {
    let loc = c.loc();
    if c.is_kw("net") && c.is_ident_at(1) {
        c.next();
        let mut decls = Vec::new();
        loop {
            let name = c.expect_name()?;
            let len = parse_opt_bracket_len(c)?;
            let export = if c.is_string_at(0) {
                let sloc = c.loc();
                let s = c.expect_string()?;
                if s.is_empty() {
                    return Err(Error::at(&sloc, "net export name cannot be empty"));
                }
                Some((s, sloc))
            } else {
                None
            };
            let spec = parse_net_spec(c)?;
            decls.push(NetDecl { name, len, export, spec });
            if c.is_punct(',') {
                c.next();
            } else {
                break;
            }
        }
        let (ty, ty_len) = if c.is_punct(':') {
            c.next();
            let t = c.parse_path()?;
            let tl = parse_opt_bracket_len(c)?;
            (Some(t), tl)
        } else {
            (None, None)
        };
        if ty_len.is_some()
            && let Some(d) = decls.iter().find(|d| d.len.is_some())
        {
            return Err(Error::at(
                &d.name.loc,
                format!("array length specified twice on `net {}`: write `{}[N]: T` or `{}: T[N]`", d.name, d.name, d.name),
            ));
        }
        c.expect_punct(';')?;
        return Ok(Stmt::Net { decls, ty, ty_len });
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
    if c.is_ident_at(0) && (c.is_assign_at(1) || (c.is_group_at(1, Delim::Bracket) && c.is_assign_at(2))) {
        let name = c.expect_name()?;
        let len = parse_opt_bracket_len(c)?;
        c.expect_punct('=')?;
        let call = parse_call(c)?;
        c.expect_punct(';')?;
        return Ok(Stmt::Bind { name, len, call, loc });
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

fn unwrap_repeat(mut e: &Elem) -> &Elem {
    while let Elem::Repeat(_, inner, _) = e {
        e = inner;
    }
    e
}

/// `~` joins nodes on the same net, `--` puts a part in series: each is
/// checked against its neighbours. Next to a branch either is accepted
/// (`a -- [C(1pF) -- GND] -- b`).
fn check_op(tilde: bool, a: &Elem, b: &Elem, op: &Loc) -> Result<()> {
    let a = unwrap_repeat(a);
    let b = unwrap_repeat(b);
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

fn is_repeat_ahead(c: &Cursor) -> bool {
    if !c.is_punct_at(1, '*') {
        return false;
    }
    c.is_group_at(0, Delim::Paren)
        || c.is_ident_at(0)
        || matches!(c.peek(), Some(TT::Literal(l, _)) if !l.starts_with('"') && !l.starts_with('\''))
}

fn parse_elem(c: &mut Cursor, depth: usize) -> Result<Elem> {
    if is_repeat_ahead(c) {
        if depth >= MAX_BRANCH_DEPTH {
            return c.err("branches nested too deeply (recursion?)");
        }
        let loc = c.loc();
        let count = parse_int_atom(c)?;
        c.expect_punct('*')?;
        let inner = parse_elem(c, depth + 1)?;
        match &inner {
            Elem::Branch(_) | Elem::Call(None, _) | Elem::Repeat(..) => {}
            Elem::Call(Some(_), _) => return Err(Error::at(&loc, "a named part in a repeat would be created once per copy")),
            Elem::Node(_) | Elem::Tuple(..) => return Err(Error::at(&loc, "expected `[...]` or a part call after `*`")),
        }
        return Ok(Elem::Repeat(count, Box::new(inner), loc));
    }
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

/// A scalar constant default value (`100k`, `"YELLOW"`, `RED`, `-1`).
fn parse_scalar_value(c: &mut Cursor) -> Result<String> {
    if c.is_punct('-') && matches!(c.peek_at(1), Some(TT::Literal(l, _)) if l.chars().next().is_some_and(|ch| ch.is_ascii_digit())) {
        c.next();
        if let Some(TT::Literal(ref l, _)) = c.next() {
            return Ok(format!("-{l}"));
        }
    }
    match c.peek() {
        Some(TT::Literal(l, _)) => {
            let s = l.clone();
            c.next();
            Ok(unquote(&s).unwrap_or(s))
        }
        Some(TT::Ident(..)) => Ok(c.expect_ident()?),
        _ => c.err(format!("expected a constant value, found {}", c.describe())),
    }
}

fn is_arith_op(c: &Cursor, offset: usize) -> bool {
    match c.peek_at(offset) {
        Some(TT::Punct('+' | '*' | '/' | '%', ..)) => true,
        Some(TT::Punct('-', Spacing::Alone, _)) => true,
        Some(TT::Punct('-', Spacing::Joint, _)) => !c.is_punct_at(offset + 1, '-'),
        _ => false,
    }
}

fn group_has_top_comma(toks: &[TT]) -> bool {
    toks.iter().any(|t| matches!(t, TT::Punct(',', ..)))
}

fn parse_int_lit_str(s: &str, loc: &Loc) -> Result<i64> {
    let clean: String = s.chars().filter(|&c| c != '_').collect();
    let res = if let Some(hex) = clean.strip_prefix("0x").or_else(|| clean.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16)
    } else if let Some(bin) = clean.strip_prefix("0b").or_else(|| clean.strip_prefix("0B")) {
        i64::from_str_radix(bin, 2)
    } else if let Some(oct) = clean.strip_prefix("0o").or_else(|| clean.strip_prefix("0O")) {
        i64::from_str_radix(oct, 8)
    } else {
        clean.parse::<i64>()
    };
    res.map_err(|_| Error::at(loc, format!("expected an integer, found `{s}`")))
}

fn parse_int_expr(c: &mut Cursor) -> Result<IntExpr> {
    parse_int_add(c)
}

fn parse_int_add(c: &mut Cursor) -> Result<IntExpr> {
    let mut lhs = parse_int_mul(c)?;
    loop {
        let loc = c.loc();
        let op = if c.is_punct('+') {
            c.next();
            IntOp::Add
        } else if c.is_punct('-') && !c.is_dash2() {
            c.next();
            IntOp::Sub
        } else {
            break;
        };
        let rhs = parse_int_mul(c)?;
        lhs = IntExpr::Bin(op, Box::new(lhs), Box::new(rhs), loc);
    }
    Ok(lhs)
}

fn parse_int_mul(c: &mut Cursor) -> Result<IntExpr> {
    let mut lhs = parse_int_unary(c)?;
    loop {
        let loc = c.loc();
        let op = if c.is_punct('*') {
            c.next();
            IntOp::Mul
        } else if c.is_punct('/') {
            c.next();
            IntOp::Div
        } else if c.is_punct('%') {
            c.next();
            IntOp::Rem
        } else {
            break;
        };
        let rhs = parse_int_unary(c)?;
        lhs = IntExpr::Bin(op, Box::new(lhs), Box::new(rhs), loc);
    }
    Ok(lhs)
}

fn parse_int_unary(c: &mut Cursor) -> Result<IntExpr> {
    if c.is_punct('-') && !c.is_dash2() {
        let loc = c.loc();
        c.next();
        let inner = parse_int_unary(c)?;
        return Ok(IntExpr::Neg(Box::new(inner), loc));
    }
    parse_int_atom(c)
}

fn parse_int_atom(c: &mut Cursor) -> Result<IntExpr> {
    match c.peek() {
        Some(TT::Literal(l, loc)) if !l.starts_with('"') && !l.starts_with('\'') => {
            let (s, loc) = (l.clone(), loc.clone());
            c.next();
            Ok(IntExpr::Lit(parse_int_lit_str(&s, &loc)?, loc))
        }
        Some(TT::Ident(..)) => Ok(IntExpr::Var(c.expect_name()?)),
        Some(TT::Group(Delim::Paren, ..)) => {
            let (ts, end) = c.expect_group(Delim::Paren)?;
            let mut sub = c.sub(ts, end);
            let e = parse_int_expr(&mut sub)?;
            if !sub.done() {
                return sub.err(format!("expected `)`, found {}", sub.describe()));
            }
            Ok(e)
        }
        _ => c.err(format!("expected an integer expression, found {}", c.describe())),
    }
}

fn parse_value(c: &mut Cursor) -> Result<Value> {
    if c.is_group_at(0, Delim::Bracket) {
        let loc = c.loc();
        let (ts, end) = c.expect_group(Delim::Bracket)?;
        let mut b = c.sub(ts, end);
        if b.done() {
            return Err(Error::at(&loc, "an array argument `[...]` cannot be empty"));
        }
        let mut items = Vec::new();
        while !b.done() {
            items.push(parse_value(&mut b)?);
            if !b.done() {
                b.expect_punct(',')?;
            }
        }
        return Ok(Value::Array(items, loc));
    }
    // Parenthesized value: `(a, b)` is a node tuple; `(n + 1)` (no comma) is an integer expression.
    if let Some(TT::Group(Delim::Paren, inner, ..)) = c.peek() {
        let looks_like_expr = !group_has_top_comma(inner)
            && (is_arith_op(c, 1)
                || inner.iter().any(|t| matches!(t, TT::Punct('+' | '-' | '*' | '/' | '%', ..)))
                || matches!(inner.first(), Some(TT::Literal(l, _)) if !l.starts_with('"')));
        if looks_like_expr {
            return Ok(Value::Expr(parse_int_expr(c)?));
        }
        let (nodes, loc) = parse_tuple(c)?;
        return Ok(Value::Tuple(nodes, loc));
    }
    // Compound arithmetic starting with `-`, literal, or plain identifier (`-n`, `2 * k`, `n + 1`).
    if c.is_punct('-') {
        if matches!(c.peek_at(1), Some(TT::Literal(l, _)) if l.chars().next().is_some_and(|ch| ch.is_ascii_digit())) && !is_arith_op(c, 2) {
            c.next();
            if let Some(TT::Literal(ref l, _)) = c.next() {
                return Ok(Value::Text(format!("-{l}")));
            }
        }
        if matches!(c.peek_at(1), Some(TT::Literal(l, _)) if !l.starts_with('"') && !l.starts_with('\''))
            || matches!(c.peek_at(1), Some(TT::Ident(..) | TT::Group(Delim::Paren, ..)))
        {
            return Ok(Value::Expr(parse_int_expr(c)?));
        }
    }
    if matches!(c.peek(), Some(TT::Literal(l, _)) if !l.starts_with('"')) && is_arith_op(c, 1) {
        return Ok(Value::Expr(parse_int_expr(c)?));
    }
    if c.is_ident_at(0) && is_arith_op(c, 1) {
        return Ok(Value::Expr(parse_int_expr(c)?));
    }
    match c.peek() {
        Some(TT::Literal(l, _)) => {
            let s = l.clone();
            c.next();
            Ok(Value::Text(unquote(&s).unwrap_or(s)))
        }
        Some(TT::Ident(..)) => Ok(Value::Node(parse_node(c)?)),
        _ => c.err(format!("expected a value, found {}", c.describe())),
    }
}

fn parse_slice_item(c: &mut Cursor) -> Result<SliceItem> {
    let start = parse_int_expr(c)?;
    if c.is_dot2_eq() {
        let loc = c.loc();
        c.pos += 3;
        let end = parse_int_expr(c)?;
        Ok(SliceItem::Range { start, end, inclusive: true, loc })
    } else if c.is_dot2() {
        let loc = c.loc();
        c.pos += 2;
        let end = parse_int_expr(c)?;
        Ok(SliceItem::Range { start, end, inclusive: false, loc })
    } else {
        Ok(SliceItem::Single(start))
    }
}

fn parse_node(c: &mut Cursor) -> Result<Node> {
    let loc = c.loc();
    let base = c.expect_name()?;
    let mut subs = Vec::new();
    loop {
        if c.is_punct('.') {
            c.next();
            if c.is_kw("chunks") && c.is_group_at(1, Delim::Paren) {
                let cloc = c.loc();
                c.next();
                let (ts, end) = c.expect_group(Delim::Paren)?;
                let mut sub = c.sub(ts, end);
                if sub.done() {
                    return Err(Error::at(&cloc, "expected chunk size in `.chunks(K)`"));
                }
                let k = parse_int_expr(&mut sub)?;
                if !sub.done() {
                    return sub.err(format!("expected `)`, found {}", sub.describe()));
                }
                subs.push(Sub::Chunks(k, cloc));
                continue;
            }
            subs.push(Sub::Field(match c.next() {
                Some(TT::Ident(ref mut text, ref loc)) => Name { text: std::mem::take(text), loc: loc.clone(), quoted: false },
                Some(TT::Literal(ref mut text, ref loc)) if text.chars().next().is_some_and(|ch| ch.is_ascii_digit()) => {
                    Name { text: std::mem::take(text), loc: loc.clone(), quoted: false }
                }
                _ => return Err(Error::at(&loc, "expected a pin, port or signal name after `.`")),
            }));
        } else if c.is_group_at(0, Delim::Bracket) {
            let iloc = c.loc();
            let (ts, end) = c.expect_group(Delim::Bracket)?;
            let mut b = c.sub(ts, end);
            if b.done() {
                return Err(Error::at(&iloc, "expected an index or pin name inside `[...]`"));
            }
            if b.is_string_at(0) {
                // u["D+"]: a pin whose name is not an identifier.
                let q = b.expect_quoted()?;
                if !b.done() {
                    return b.err("expected `]`");
                }
                subs.push(Sub::Field(q));
            } else {
                let keep_outer = if b.is_dot2() {
                    b.pos += 2;
                    b.expect_punct(',')?;
                    if b.done() {
                        return Err(Error::at(&iloc, "expected inner indices after `..,`"));
                    }
                    true
                } else {
                    false
                };
                let mut items = Vec::new();
                while !b.done() {
                    items.push(parse_slice_item(&mut b)?);
                    if !b.done() {
                        b.expect_punct(',')?;
                    }
                }
                subs.push(Sub::Index { keep_outer, items, loc: iloc });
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
        assert_eq!(p.ifaces[0].ty.as_ref().map(|t| show(t)), Some("DiffPair".to_string()));
        assert!(matches!(&p.ifaces[0].map, IfaceMap::Pos(v)
            if matches!(&v[..], [IfaceVal::Pin(a), IfaceVal::Pin(b)] if a == "a" && b == "b")));
        assert!(matches!(&p.ifaces[1].map, IfaceMap::Named(v)
            if v.len() == 2 && v[0].0.base == "m" && matches!(&v[0].1, IfaceVal::Pin(p) if p == "a")
            && v[1].0.base == "n" && matches!(&v[1].1, IfaceVal::Pin(p) if p == "b")));
    }

    #[test]
    fn interface_defs() {
        let items = ok("interface DiffPair { p; n : in; }");
        let Item::Interface(i) = &items[0] else { panic!("not an interface") };
        assert_eq!(i.signals.len(), 2);
        assert_eq!(i.signals[0].name, "p");
        assert!(i.signals[0].ty.is_none());
        assert_eq!(i.signals[1].ty.as_ref().map(|t| show(t)), Some("in".to_string()));
    }

    #[test]
    fn module_and_statements() {
        let items = ok("module M(a, b : DiffPair) { net GND, V3V3 : Power; nc u.NC, v.NC; u = Tpd4e05(); }");
        let m = the_module(&items);
        assert_eq!(m.ports.len(), 2);
        assert_eq!(m.ports[0].name, "a");
        assert!(matches!(&m.ports[0].kind, PortKind::Port { ty: None, .. }));
        assert!(matches!(&m.ports[1].kind, PortKind::Port { ty: Some(p), .. } if show(p) == "DiffPair"));
        assert!(matches!(&m.body[0], Stmt::Net { decls, ty: Some(ty), .. }
            if decls.len() == 2 && decls[0].name == "GND" && decls[1].name == "V3V3" && show(ty) == "Power"));
        assert!(matches!(&m.body[1], Stmt::Nc(ns) if ns.len() == 2 && ns[0].show() == "u.NC"));
        assert!(
            matches!(&m.body[2], Stmt::Bind { name: n, len: None, call: c, .. } if n == "u" && show(&c.callee) == "Tpd4e05" && c.args.is_empty())
        );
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
                assert!(matches!(&b.subs[0], Sub::Field(n) if n.quoted));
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
