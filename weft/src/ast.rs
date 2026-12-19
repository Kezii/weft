//! Abstract syntax tree and shared traversal helpers for `.weft` source files.

use crate::diag::{LineIndex, Loc, Span};
use std::fmt;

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
    /// Exact byte span of the name text inside `src` (stripping quotes only
    /// when actually present, so unterminated UTF-8 strings never split a char).
    pub fn inner_span_in(&self, src: &str) -> Span {
        let s = self.loc.span;
        if s.is_empty() {
            return s;
        }
        if !self.quoted {
            return s;
        }
        let bytes = src.as_bytes();
        let start = if bytes.get(s.start as usize) == Some(&b'"') { s.start + 1 } else { s.start };
        let end = if s.end > start && bytes.get((s.end - 1) as usize) == Some(&b'"') { s.end - 1 } else { s.end };
        Span { start, end: end.max(start) }
    }

    /// Columns (0-based, in characters) of the text, without the quotes.
    pub fn span(&self) -> (usize, usize) {
        let s = self.loc.col.saturating_sub(1) + usize::from(self.quoted);
        (s, s + self.text.chars().count())
    }

    /// Exact 0-based `(start_col, end_col)` in characters using the real byte span.
    pub fn span_in(&self, src: &str, idx: &LineIndex) -> (usize, usize) {
        let inner = self.inner_span_in(src);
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
    pub(crate) fn push(&mut self, n: Name) {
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
    Netclass(NetclassDef),
    Bom(BomDef),
}

/// `netclass UsbSs { diff_impedance = 90ohm; skew = 0.15mm; return_vias = true; }`
#[derive(Debug, Clone)]
pub struct NetclassDef {
    pub name: Name,
    pub fields: Vec<(Name, String, Loc)>,
    pub loc: Loc,
    pub end: Loc,
}

/// `bom { ... }`: manufacturing data of the project (spec §5).
#[derive(Debug)]
pub struct BomDef {
    pub entries: Vec<BomEntry>,
    pub loc: Loc,
    /// The closing `}`.
    pub end: Loc,
}

/// `C(100nF) { LCSC = "C1525"; }`, `C(100nF, voltage = 50V) { ... }`, or `R { ... }`.
#[derive(Debug)]
pub struct BomEntry {
    pub part: Path,
    pub value: Option<String>,
    /// Required source-field selectors in the entry head: `C(100nF, voltage = 50V)`.
    pub selectors: Vec<(Name, String)>,
    /// (field, value, where the field is written).
    pub fields: Vec<(Name, String)>,
    /// `fitted = false`: the part is not assembled (DNP). A boolean, not a
    /// text field: it says the component is absent, so it has no value.
    pub fitted: Option<bool>,
    /// `bom = false`: excluded from BOM export and non-footprint required
    /// fields (e.g. bare PCB copper features like mounting holes or test points),
    /// while remaining `fitted` (not DNP) in KiCad unless `fitted = false`.
    pub in_bom: Option<bool>,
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

pub const V_EPS: f64 = 1e-6;

/// A voltage or closed voltage interval in volts (`@ 3.3V`, `@ 5V..9V`).
#[derive(Clone, Debug)]
pub struct VRange {
    pub min: f64,
    pub max: f64,
    pub text: String,
    pub loc: Loc,
}

impl VRange {
    pub fn approx_eq(&self, other: &Self) -> bool {
        (self.min - other.min).abs() <= V_EPS && (self.max - other.max).abs() <= V_EPS
    }

    pub fn contains(&self, inner: &Self) -> bool {
        inner.min >= self.min - V_EPS && inner.max <= self.max + V_EPS
    }
}

/// Parses a voltage string with an explicit `V` unit (`0V`, `3.3V`, `3V3`,
/// `750mV`, `-5V`, `1.2kV`) into volts.
pub fn parse_volts(s: &str) -> Option<f64> {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    let sign = if c.get(i) == Some(&'-') {
        i += 1;
        -1.0
    } else if c.get(i) == Some(&'+') {
        i += 1;
        1.0
    } else {
        1.0
    };
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < c.len() && c[*i].is_ascii_digit() {
            *i += 1;
        }
        c[s..*i].iter().collect::<String>()
    };
    let int = digits(&mut i);
    if int.is_empty() {
        return None;
    }
    // Infixed `3V3`, `1V8`, `0V75`
    if i < c.len() && matches!(c[i], 'V' | 'v') && i + 1 < c.len() {
        i += 1;
        let frac = digits(&mut i);
        if !frac.is_empty() && i == c.len() {
            let v: f64 = format!("{int}.{frac}").parse().ok()?;
            let res = sign * v;
            return res.is_finite().then_some(res);
        }
        return None;
    }
    let mut frac = String::new();
    let mut had_dot = false;
    if i < c.len() && c[i] == '.' {
        had_dot = true;
        i += 1;
        frac = digits(&mut i);
        if frac.is_empty() {
            return None;
        }
    }
    let mut scale = 1.0_f64;
    if i < c.len() {
        let p_scale = match c[i] {
            'p' => Some(1e-12),
            'n' => Some(1e-9),
            'u' | 'µ' | 'μ' => Some(1e-6),
            'm' => Some(1e-3),
            'k' | 'K' => Some(1e3),
            'M' => Some(1e6),
            'G' => Some(1e9),
            _ => None,
        };
        if let Some(sc) = p_scale {
            scale = sc;
            i += 1;
            let extra = digits(&mut i);
            if !extra.is_empty() {
                if had_dot {
                    return None;
                }
                frac = extra;
            }
        }
    }
    if i + 1 != c.len() || !matches!(c[i], 'V' | 'v') {
        return None;
    }
    let num_str = if frac.is_empty() { int } else { format!("{int}.{frac}") };
    let v: f64 = num_str.parse().ok()?;
    let res = sign * v * scale;
    res.is_finite().then_some(res)
}

/// Formats volts cleanly for diagnostics (`3.3V`, `9V`, `0.75V`, `50mV`).
pub fn format_volts(v: f64) -> String {
    if v.abs() < 1e-12 {
        return "0V".into();
    }
    let (scaled, unit) = if v.abs() < 0.1 { (v * 1000.0, "mV") } else { (v, "V") };
    let s = format!("{scaled:.6}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    format!("{s}{unit}")
}

/// Parses an impedance string (`50ohm`, `90Ω`, `100Ohm`, and `50R`/`49R9` when `allow_r` is true) into Ohms.
pub fn parse_ohms(s: &str, allow_r: bool) -> Option<f64> {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < c.len() && c[*i].is_ascii_digit() {
            *i += 1;
        }
        c[s..*i].iter().collect::<String>()
    };
    let int = digits(&mut i);
    if int.is_empty() {
        return None;
    }
    if allow_r && i < c.len() && matches!(c[i], 'R' | 'r') && i + 1 < c.len() {
        i += 1;
        let frac = digits(&mut i);
        if !frac.is_empty() && i == c.len() {
            let v: f64 = format!("{int}.{frac}").parse().ok()?;
            return (v.is_finite() && v > 0.0).then_some(v);
        }
        return None;
    }
    let mut frac = String::new();
    if i < c.len() && c[i] == '.' {
        i += 1;
        frac = digits(&mut i);
        if frac.is_empty() {
            return None;
        }
    }
    let mut scale = 1.0_f64;
    if i < c.len() {
        let sc = match c[i] {
            'm' => Some(1e-3),
            'k' | 'K' => Some(1e3),
            'M' => Some(1e6),
            'G' => Some(1e9),
            _ => None,
        };
        if let Some(sv) = sc {
            let tail: String = c[i + 1..].iter().collect();
            if matches!(tail.as_str(), "ohm" | "Ohm" | "OHM" | "Ω" | "\u{2126}") || (allow_r && tail.is_empty()) {
                scale = sv;
                i += 1;
            }
        }
    }
    let unit: String = c[i..].iter().collect();
    let ok_unit = matches!(unit.as_str(), "ohm" | "Ohm" | "OHM" | "Ω" | "\u{2126}")
        || (allow_r && (matches!(unit.as_str(), "R" | "r") || (scale != 1.0 && unit.is_empty())));
    if !ok_unit {
        return None;
    }
    let num = if frac.is_empty() { int } else { format!("{int}.{frac}") };
    let v: f64 = num.parse().ok()?;
    let res = v * scale;
    (res.is_finite() && res > 0.0).then_some(res)
}

/// Parses a length string (`2.5mm`, `150um`, `5mil`, `1cm`) into millimeters.
pub fn parse_mm(s: &str) -> Option<f64> {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
        i += 1;
    }
    if i == 0 || c[..i].iter().filter(|&&ch| ch == '.').count() > 1 || c[..i].ends_with(&['.']) || c[..i].starts_with(&['.']) {
        return None;
    }
    let num: f64 = c[..i].iter().collect::<String>().parse().ok()?;
    let unit: String = c[i..].iter().collect();
    let scale = match unit.as_str() {
        "nm" => 1e-6,
        "um" | "µm" | "μm" => 1e-3,
        "mm" => 1.0,
        "cm" => 10.0,
        "m" => 1000.0,
        "mil" => 0.0254,
        _ => return None,
    };
    let res = num * scale;
    (res.is_finite() && res > 0.0).then_some(res)
}

/// Parses a propagation time string (`10ps`, `0.5ns`, `500fs`) into picoseconds.
pub fn parse_ps(s: &str) -> Option<f64> {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < c.len() && (c[i].is_ascii_digit() || c[i] == '.') {
        i += 1;
    }
    if i == 0 || c[..i].iter().filter(|&&ch| ch == '.').count() > 1 || c[..i].ends_with(&['.']) || c[..i].starts_with(&['.']) {
        return None;
    }
    let num: f64 = c[..i].iter().collect::<String>().parse().ok()?;
    let unit: String = c[i..].iter().collect();
    let scale = match unit.as_str() {
        "fs" => 1e-3,
        "ps" => 1.0,
        "ns" => 1e3,
        "us" | "µs" | "μs" => 1e6,
        _ => return None,
    };
    let res = num * scale;
    (res.is_finite() && res > 0.0).then_some(res)
}

/// Parses a capacitance value (`100nF`, `100n`, `1uF`, `4.7uF`, `4u7`, `33pF`) into Farads.
pub fn parse_farads(s: &str) -> Option<f64> {
    let t = s.trim();
    let c: Vec<char> = t.chars().collect();
    let mut i = 0;
    let digits = |i: &mut usize| {
        let s = *i;
        while *i < c.len() && c[*i].is_ascii_digit() {
            *i += 1;
        }
        c[s..*i].iter().collect::<String>()
    };
    let int = digits(&mut i);
    if int.is_empty() {
        return None;
    }
    let mut frac = String::new();
    let mut had_dot = false;
    if i < c.len() && c[i] == '.' {
        had_dot = true;
        i += 1;
        frac = digits(&mut i);
        if frac.is_empty() {
            return None;
        }
    }
    let mut scale = None;
    if i < c.len() {
        scale = match c[i] {
            'p' => Some(1e-12),
            'n' => Some(1e-9),
            'u' | 'µ' | 'μ' => Some(1e-6),
            'm' => Some(1e-3),
            _ => None,
        };
        if scale.is_some() {
            i += 1;
            let extra = digits(&mut i);
            if !extra.is_empty() {
                if had_dot {
                    return None;
                }
                frac = extra;
            }
        }
    }
    let tail: String = c[i..].iter().collect();
    let ok = (tail == "F") || (scale.is_some() && tail.is_empty());
    if !ok {
        return None;
    }
    let num = if frac.is_empty() { int } else { format!("{int}.{frac}") };
    let v: f64 = num.parse().ok()?;
    let res = v * scale.unwrap_or(1.0);
    (res.is_finite() && res > 0.0).then_some(res)
}

/// Physical & EM annotations attached via repeatable `@` (`@ 3.3V @ PowerPlane`, `@ 90ohm`, `@ UsbSs`).
#[derive(Clone, Debug, Default)]
pub struct NetSpec {
    pub voltage: Option<VRange>,
    pub impedance: Option<(f64, String, Loc)>,
    pub class: Option<(Path, Loc)>,
}

impl NetSpec {
    pub fn is_empty(&self) -> bool {
        self.voltage.is_none() && self.impedance.is_none() && self.class.is_none()
    }

    pub fn display_suffix(&self) -> String {
        let mut s = String::new();
        if let Some(vr) = &self.voltage {
            s.push_str(&format!(" @ {}", vr.text));
        }
        if let Some((_, txt, _)) = &self.impedance {
            s.push_str(&format!(" @ {txt}"));
        }
        if let Some((p, _)) = &self.class {
            s.push_str(&format!(" @ {}", p.join("::")));
        }
        s
    }
}

#[derive(Debug)]
pub struct PinDecl {
    pub name: Option<Name>,
    pub numbers: Vec<Name>,
    pub voltage: Option<VRange>,
    pub dir: String,
}

/// `alias PA5, ADC5 = "PA5/ADC5" [@ 0V..3.6V] [: In];`
#[derive(Debug)]
pub struct AliasDecl {
    pub names: Vec<Name>,
    pub target: Name,
    pub voltage: Option<VRange>,
    pub dir: Option<(String, Loc)>,
    pub loc: Loc,
}

/// `dir PG, INT_N [@ 0V..5.5V] [: Od];`
#[derive(Debug)]
pub struct DirDecl {
    pub pins: Vec<Name>,
    pub voltage: Option<VRange>,
    pub dir: Option<String>,
    pub loc: Loc,
}

/// `domain VCCIO8 : jtag, uart, spd, CFG_0;`
#[derive(Debug)]
pub struct DomainDecl {
    pub supply: Name,
    pub members: Vec<Name>,
    pub loc: Loc,
}

#[derive(Debug, Clone)]
pub enum SigStep {
    Field(Name),
    Index(IntExpr, Loc),
}

#[derive(Debug, Clone)]
pub struct SigTarget {
    pub base: Name,
    pub steps: Vec<SigStep>,
    pub loc: Loc,
}

impl SigTarget {
    pub fn for_each_var<'a>(&'a self, f: &mut impl FnMut(&'a Name)) {
        for s in &self.steps {
            if let SigStep::Index(e, _) = s {
                e.for_each_var(f);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum IfaceVal {
    Pin(Name),
    Group(IfaceMap, Loc),
}

#[derive(Debug, Clone)]
pub enum IfaceMap {
    /// `("TX1+", "TX1-")` or `((CK0, "CK0#"), (CK1, "CK1#"))`
    Pos(Vec<IfaceVal>),
    /// `(p = "TX1+", n = "TX1-")` or `(d = (D0, D1), dqs[0].p = DQS0)`
    Named(Vec<(SigTarget, IfaceVal)>),
}

/// `swappable(a, b);` or `swappable(p1, p2, p3, p4);` inside `part`.
#[derive(Debug)]
pub struct PartSwapDecl {
    pub items: Vec<Name>,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct IfaceDecl {
    pub name: Name,
    pub len: Option<IntExpr>,
    pub spec: NetSpec,
    pub ty: Option<Path>,
    pub map: IfaceMap,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct PartDef {
    pub name: Name,
    pub base: PartBase,
    pub fields: Vec<(String, String)>,
    pub pins: Vec<PinDecl>,
    pub aliases: Vec<AliasDecl>,
    pub dirs: Vec<DirDecl>,
    pub domains: Vec<DomainDecl>,
    pub swappables: Vec<PartSwapDecl>,
    pub ifaces: Vec<IfaceDecl>,
    /// `ends = (A, K)`: the two ends of a two-terminal, in its forward
    /// direction. `None`: the order the pins are declared in.
    pub ends: Option<Box<Ends>>,
    /// `polarized = true`: it cannot go in a chain without naming its ends.
    pub polarized: Option<bool>,
    /// Default `fitted = false` (DNP) on this part refinement.
    pub fitted: Option<bool>,
    /// Default `bom = false` (exclude from BOM) on this part refinement.
    pub in_bom: Option<bool>,
    pub loc: Loc,
    /// The closing `}`.
    pub end: Loc,
}

#[derive(Debug, Clone)]
pub struct SignalDecl {
    pub name: Name,
    pub len: Option<IntExpr>,
    /// Optional KiCad export net label (`v3v3 "+3.3V";`).
    pub export: Option<(String, Loc)>,
    /// Optional physical/EM spec (`@ 3.3V @ PowerPlane`, `@ 90ohm`, `@ UsbSs`).
    pub spec: NetSpec,
    /// Either a pin direction (`Out`, `Od`, ...) or a sub-interface path (`DiffPair`, `ns::Bus`).
    pub ty: Option<Path>,
    pub loc: Loc,
}

#[derive(Debug)]
pub struct InterfaceDef {
    pub name: Name,
    pub signals: Vec<SignalDecl>,
    pub loc: Loc,
    pub end: Loc,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl IntOp {
    pub fn symbol(self) -> &'static str {
        match self {
            IntOp::Add => "+",
            IntOp::Sub => "-",
            IntOp::Mul => "*",
            IntOp::Div => "/",
            IntOp::Rem => "%",
        }
    }
}

/// Compile-time integer expression used in array sizes, indices, slices,
/// repeat counts, loop bounds, and `const` arguments.
#[derive(Debug, Clone)]
pub enum IntExpr {
    Lit(i64, Loc),
    Var(Name),
    Neg(Box<IntExpr>, Loc),
    Bin(IntOp, Box<IntExpr>, Box<IntExpr>, Loc),
}

impl IntExpr {
    pub fn loc(&self) -> &Loc {
        match self {
            IntExpr::Lit(_, l) | IntExpr::Neg(_, l) | IntExpr::Bin(_, _, _, l) => l,
            IntExpr::Var(n) => &n.loc,
        }
    }

    pub fn show(&self) -> String {
        match self {
            IntExpr::Lit(v, _) => v.to_string(),
            IntExpr::Var(n) => n.text.clone(),
            IntExpr::Neg(e, _) => format!("-{}", e.show()),
            IntExpr::Bin(op, a, b, _) => format!("({} {} {})", a.show(), op.symbol(), b.show()),
        }
    }

    pub fn for_each_var<'a>(&'a self, f: &mut impl FnMut(&'a Name)) {
        match self {
            IntExpr::Lit(..) => {}
            IntExpr::Var(n) => f(n),
            IntExpr::Neg(e, _) => e.for_each_var(f),
            IntExpr::Bin(_, a, b, _) => {
                a.for_each_var(f);
                b.for_each_var(f);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum PortKind {
    /// Electrical port: net, bundle, array, or component port.
    Port { len: Option<IntExpr>, spec: Option<Box<NetSpec>>, ty: Option<Path>, ty_len: Option<IntExpr> },
    /// Compile-time value parameter: `const r_top` or `const color = "YELLOW"`.
    Const { default: Option<String> },
}

#[derive(Debug, Clone)]
pub struct PortDef {
    pub name: Name,
    pub kind: PortKind,
}

impl PortDef {
    pub fn is_const(&self) -> bool {
        matches!(self.kind, PortKind::Const { .. })
    }

    pub fn display(&self) -> String {
        match &self.kind {
            PortKind::Const { default: None } => format!("const {}", self.name),
            PortKind::Const { default: Some(d) } => {
                let bare = crate::lex::is_ident(d)
                    || (d.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-') && !d.chars().any(char::is_whitespace));
                if bare { format!("const {} = {d}", self.name) } else { format!("const {} = {d:?}", self.name) }
            }
            PortKind::Port { len, spec, ty, ty_len } => {
                let mut s = self.name.to_string();
                if let Some(n) = len {
                    s.push_str(&format!("[{}]", n.show()));
                }
                if let Some(sp) = spec {
                    s.push_str(&sp.display_suffix());
                }
                if let Some(t) = ty {
                    s.push_str(": ");
                    s.push_str(&t.join("::"));
                    if let Some(n) = ty_len {
                        s.push_str(&format!("[{}]", n.show()));
                    }
                }
                s
            }
        }
    }

    pub fn detail(&self) -> String {
        match &self.kind {
            PortKind::Const { default: None } => "const".into(),
            PortKind::Const { default: Some(d) } => format!("const = {d}"),
            PortKind::Port { len, spec, ty, ty_len } => {
                let base = ty.as_ref().map_or_else(|| "net".to_string(), |t| t.join("::"));
                let mut s = match len.as_ref().or(ty_len.as_ref()) {
                    Some(n) => format!("{base}[{}]", n.show()),
                    None => base,
                };
                if let Some(sp) = spec {
                    s.push_str(&sp.display_suffix());
                }
                s
            }
        }
    }
}

#[derive(Debug)]
pub struct ModuleDef {
    pub name: Name,
    /// Electrical ports and `const` value parameters, in header order.
    pub ports: Vec<PortDef>,
    /// Optional two-terminal chain ports: `module Filter(a, b, gnd) ends(a, b) { ... }`.
    pub ends: Option<Box<Ends>>,
    pub body: Vec<Stmt>,
    pub loc: Loc,
    pub end: Loc,
}

#[derive(Debug, Clone)]
pub struct NetDecl {
    pub name: Name,
    pub len: Option<IntExpr>,
    /// Optional explicit KiCad net label (`net v3v3 "+3.3V";`).
    pub export: Option<(String, Loc)>,
    /// Optional physical/EM spec (`@ 0V @ PowerPlane`, `@ 90ohm`, `@ UsbSs`).
    pub spec: NetSpec,
}

#[derive(Debug)]
pub enum Stmt {
    Net { decls: Vec<NetDecl>, ty: Option<Path>, ty_len: Option<IntExpr> },
    Nc(Vec<Node>),
    Bind { name: Name, len: Option<IntExpr>, call: Call, loc: Loc },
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
    Repeat(IntExpr, Box<Elem>, Loc),
}

#[derive(Debug, Clone)]
pub enum SliceItem {
    Single(IntExpr),
    Range { start: IntExpr, end: IntExpr, inclusive: bool, loc: Loc },
}

impl SliceItem {
    pub fn show(&self) -> String {
        match self {
            SliceItem::Single(e) => e.show(),
            SliceItem::Range { start, end, inclusive: false, .. } => format!("{}..{}", start.show(), end.show()),
            SliceItem::Range { start, end, inclusive: true, .. } => format!("{}..={}", start.show(), end.show()),
        }
    }

    pub fn for_each_var<'a>(&'a self, f: &mut impl FnMut(&'a Name)) {
        match self {
            SliceItem::Single(e) => e.for_each_var(f),
            SliceItem::Range { start, end, .. } => {
                start.for_each_var(f);
                end.for_each_var(f);
            }
        }
    }
}

#[derive(Debug, Clone)]
pub enum Sub {
    Field(Name),
    Chunks(IntExpr, Loc),
    Index { keep_outer: bool, items: Vec<SliceItem>, loc: Loc },
}

#[derive(Debug, Clone)]
pub struct Node {
    pub base: Name,
    pub subs: Vec<Sub>,
    pub loc: Loc,
}

impl Node {
    pub fn show(&self) -> String {
        let mut s = self.base.text.clone();
        for x in &self.subs {
            match x {
                Sub::Field(n) => {
                    s.push('.');
                    s.push_str(n);
                }
                Sub::Chunks(k, _) => {
                    s.push_str(".chunks(");
                    s.push_str(&k.show());
                    s.push(')');
                }
                Sub::Index { keep_outer, items, .. } => {
                    s.push('[');
                    if *keep_outer {
                        s.push_str(".., ");
                    }
                    for (i, it) in items.iter().enumerate() {
                        if i > 0 {
                            s.push_str(", ");
                        }
                        s.push_str(&it.show());
                    }
                    s.push(']');
                }
            }
        }
        s
    }

    pub fn for_each_expr_var<'a>(&'a self, f: &mut impl FnMut(&'a Name)) {
        for sub in &self.subs {
            match sub {
                Sub::Chunks(k, _) => k.for_each_var(f),
                Sub::Index { items, .. } => {
                    for it in items {
                        it.for_each_var(f);
                    }
                }
                Sub::Field(_) => {}
            }
        }
    }
}

#[derive(Debug)]
pub struct Call {
    pub callee: Path,
    pub args: Vec<Arg>,
    pub loc: Loc,
    /// The closing `)` (or `]` when `ends` is present).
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
    Array(Vec<Value>, Loc),
    Expr(IntExpr),
}

#[derive(Debug)]
pub enum Arg {
    Pos(Value),
    Named(Name, Value, Loc),
}

// ---------------------------------------------------------------- shared walkers

impl Value {
    /// Visits every `Node` inside this argument value.
    pub fn for_each_node<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        match self {
            Value::Node(n) => f(n),
            Value::Tuple(ns, _) => ns.iter().for_each(f),
            Value::Array(vs, _) => vs.iter().for_each(|v| v.for_each_node(f)),
            Value::Text(_) | Value::Expr(_) => {}
        }
    }

    /// Visits every variable `Name` inside `IntExpr` values.
    pub fn for_each_expr_var<'a>(&'a self, f: &mut impl FnMut(&'a Name)) {
        match self {
            Value::Expr(e) => e.for_each_var(f),
            Value::Array(vs, _) => vs.iter().for_each(|v| v.for_each_expr_var(f)),
            Value::Text(_) | Value::Node(_) | Value::Tuple(..) => {}
        }
    }
}

impl Call {
    /// Visits every `Node` appearing in this call's positional or named arguments.
    pub fn for_each_arg_node<'a>(&'a self, f: &mut impl FnMut(&'a Node)) {
        for a in &self.args {
            match a {
                Arg::Pos(v) | Arg::Named(_, v, _) => v.for_each_node(f),
            }
        }
    }
}

impl Elem {
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Elem)) {
        match self {
            Elem::Branch(b) => b.walk(f),
            Elem::Repeat(_, inner, _) => {
                f(self);
                inner.walk(f);
            }
            _ => f(self),
        }
    }
}

impl Chain {
    /// Visits every non-branch element in this chain and its nested branches.
    pub fn walk<'a>(&'a self, f: &mut impl FnMut(&'a Elem)) {
        for e in &self.elems {
            e.walk(f);
        }
    }
}

impl ModuleDef {
    /// Visits every `(optional_binding_name, call)` in the module body.
    pub fn for_each_call<'a>(&'a self, mut f: impl FnMut(Option<&'a Name>, &'a Call)) {
        for st in &self.body {
            match st {
                Stmt::Bind { name, call, .. } => f(Some(name), call),
                Stmt::Chain(ch) => ch.walk(&mut |e| {
                    if let Elem::Call(n, c) = e {
                        f(n.as_ref(), c);
                    }
                }),
                Stmt::Net { .. } | Stmt::Nc(..) => {}
            }
        }
    }

    /// Visits every `Node` referenced in the module body, descending into a
    /// call's arguments only when `include_call_args(call)` is true.
    pub fn for_each_node_where<'a>(&'a self, mut include_call_args: impl FnMut(&'a Call) -> bool, mut f: impl FnMut(&'a Node)) {
        for st in &self.body {
            match st {
                Stmt::Nc(ns) => ns.iter().for_each(&mut f),
                Stmt::Bind { call, .. } if include_call_args(call) => call.for_each_arg_node(&mut f),
                Stmt::Chain(ch) => ch.walk(&mut |e| match e {
                    Elem::Node(n) => f(n),
                    Elem::Tuple(ns, _) => ns.iter().for_each(&mut f),
                    Elem::Call(_, c) if include_call_args(c) => c.for_each_arg_node(&mut f),
                    Elem::Call(..) | Elem::Branch(_) | Elem::Repeat(..) => {}
                }),
                Stmt::Net { .. } | Stmt::Bind { .. } => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::diag::Loc;

    #[test]
    fn unterminated_utf8_quoted_name_span_never_splits_char() {
        let src = "part \"Ω\n";
        let loc = Loc::new("t.weft".into(), 1, 6, Span { start: 5, end: 9 });
        let n = Name { text: "Ω".into(), loc, quoted: true };
        let idx = LineIndex::new(src);
        let (sc, ec) = n.span_in(src, &idx);
        assert_eq!((sc, ec), (6, 7));
    }
}
