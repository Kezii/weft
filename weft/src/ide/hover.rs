//! Hover documentation, BOM field preview, and go-to-definition.

use super::resolve::{
    Local, Role, Target, comp_or_mod_segs, container_shape, declaration, inner_iface, is_wire_array, name_at, parse, place, resolve,
};
use super::{Ctx, pin_groups, with_defs_at};
use crate::ast::{Call, ModuleDef};
use crate::compile;
use crate::elab::{self, DefId, Defs, Kind, Part, Shape, SourceFile};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A place in a file: line (0-based) and column in characters.
#[derive(Clone, PartialEq, Debug)]
pub struct Place {
    pub path: PathBuf,
    pub line: usize,
    pub col: usize,
}

pub(crate) fn module_signature(m: &ModuleDef) -> String {
    let ports: Vec<String> = m.ports.iter().map(|p| p.display()).collect();
    match &m.ends {
        Some(e) => format!("module {}({}) ends({}, {})", m.name, ports.join(", "), e.left, e.right),
        None => format!("module {}({})", m.name, ports.join(", ")),
    }
}

pub fn hover(ctx: &Ctx) -> Option<String> {
    let items = parse(ctx.path, ctx.text);
    let o = name_at(&items, ctx.text, ctx.line, ctx.col)?;
    with_defs_at(ctx, true, |defs, files, fi| {
        if let Role::Path(p, 0, Some(_)) = o.role
            && p.len() == 1
            && !p.names[0].quoted
            && defs.lookup(fi, p).is_none()
            && let Some(doc) = layout_builtin_hover(&p[0])
        {
            return Some(doc.to_string());
        }
        match resolve(&o, defs, files, fi)? {
            Target::File(f) => Some(format!("namespace `{}`: {} definitions", defs.file_label(f), defs.items_of(f).len())),
            Target::Member(l, segs, name, base) => {
                let mut locals = BTreeMap::new();
                locals.insert(base.clone(), l);
                let mut all = vec![base];
                all.extend(segs);
                describe_member(defs, files, &locals, &all, &name)
            }
            Target::Local(word, m, l) => {
                let port_def = m.ports.iter().find(|p| p.name == word);
                let port = port_def.is_some();
                let spec_note = port_def
                    .and_then(|p| match &p.kind {
                        crate::ast::PortKind::Port { spec: Some(sp), .. } if !sp.is_empty() => Some(sp.display_suffix().trim().to_string()),
                        _ => None,
                    })
                    .or_else(|| {
                        m.body.iter().find_map(|st| match st {
                            crate::ast::Stmt::Net { decls, .. } => decls
                                .iter()
                                .find(|d| d.name == word && !d.spec.is_empty())
                                .map(|d| d.spec.display_suffix().trim().to_string()),
                            _ => None,
                        })
                    });
                let what = match l {
                    Local::Net => "net".to_string(),
                    Local::Bundle(sh) => format!("`{}` bundle", defs.shape_name(&sh)),
                    Local::Comp(p) => return Some(format!("`{word}`: {}", describe(defs, &p, Kind::Part))),
                    Local::CompArray(p, n) => return Some(format!("`{word}[{n}]`: array of {n}× {}", describe(defs, &p, Kind::Part))),
                    Local::Mod(mid) => format!("instance of {}", module_signature(defs.module(&mid)?)),
                    Local::ModArray(mid, n) => format!("{n}× array of {}", module_signature(defs.module(&mid)?)),
                    Local::Val(None) => return Some(format!("`{word}`: `const` parameter")),
                    Local::Val(Some(d)) => return Some(format!("`{word}`: `const` parameter (default `{d}`)")),
                };
                let vs = spec_note.map_or_else(String::new, |v| format!(" (`{v}`)"));
                Some(format!("`{word}`: {}{what}{vs}", if port { "port, " } else { "" }))
            }
            Target::Def(id, k) => {
                let mut text = describe(defs, &id, k);
                if let Role::Path(p, i, Some(call)) = o.role
                    && k == Kind::Part
                    && i + 1 == p.len()
                    && let Some(row) = bom_fields(ctx, call)
                {
                    text.push_str(&row);
                }
                Some(text)
            }
        }
    })
    .flatten()
}

fn layout_builtin_hover(name: &str) -> Option<&'static str> {
    match name {
        "near" => Some(
            "```weft\nnear(subject, target, max = 3.0mm);\n```\nPlacement proximity constraint between components, pins, or module instances.",
        ),
        "match" => Some(
            "```weft\nmatch(signals..., tol = 1.0mm, name = \"...\");\n```\nLength/delay matching across signals or XNets (broadcasts across 2D `.chunks(K)` groups).",
        ),
        "keep_away" => Some(
            "```weft\nkeep_away(aggressor, victim, gap_mm);\n```\nPairwise copper clearance / crosstalk repulsion between nets or bundles.",
        ),
        "flow" => Some(
            "```weft\nflow(stage1, stage2, ..., name = \"...\");\n```\nOrdered flow-through component chain (e.g. connector → ESD → mux).",
        ),
        "kelvin" => {
            Some("```weft\nkelvin(sense_pin, target);\n```\nDedicated Kelvin sense routing from `sense_pin` to a load net or component.")
        }
        "swappable" => Some(
            "```weft\nswappable(pins_or_diffpairs..., name = \"...\");\n```\nDeclares interchangeable IC pins (checked for voltage-domain safety) or `DiffPair` P/N polarity swap.",
        ),
        _ => None,
    }
}

/// The fields a part call `Part(value, ...)` gets from the BOM file.
fn bom_fields(ctx: &Ctx, call: &Call) -> Option<String> {
    let bom = ctx.opts.bom.as_ref()?;
    let name = bom.path.file_name()?.to_string_lossy();
    let here = |l: &crate::diag::Loc| PathBuf::from(&*l.file).canonicalize().ok().as_deref() == Some(ctx.path);
    let format_hit = |d: &elab::Design| -> Option<String> {
        let c = d.comps.iter().find(|c| c.end.line == call.end.line && c.end.col == call.end.col && here(&c.end))?;
        if c.bom_fields.is_empty() {
            return Some(format!("\n\n**{name}**: nothing"));
        }
        let shown: Vec<String> = c.bom_fields.iter().map(|k| format!("{k} `{}`", c.field(k).unwrap_or(""))).collect();
        Some(format!("\n\n**{name}**: {}", shown.join(" · ")))
    };
    if let Some(designs) = ctx.designs {
        for d in designs {
            if let Some(s) = format_hit(d) {
                return Some(s);
            }
        }
        return None;
    }
    let main = ctx.main.as_ref()?;
    let targets: Vec<Option<&str>> =
        if ctx.opts.tops.is_empty() { vec![None] } else { ctx.opts.tops.iter().map(|t| t.as_deref()).collect() };
    for top in targets {
        let o = ctx.opts.for_target(top, false);
        let Ok(d) = compile::design(main, top, &o) else { continue };
        if let Some(s) = format_hit(&d) {
            return Some(s);
        }
    }
    None
}

/// Go to definition: parts, modules and interfaces (in the project, the
/// standard library or a converted KiCad library), pins and interfaces of a
/// part, signals, ports, nets and components of a module, files in `use`.
pub fn definition(ctx: &Ctx) -> Option<Place> {
    let items = parse(ctx.path, ctx.text);
    let o = name_at(&items, ctx.text, ctx.line, ctx.col)?;
    with_defs_at(ctx, true, |defs, files, fi| {
        let (f, name) = declaration(&resolve(&o, defs, files, fi)?, defs, files, fi)?;
        Some(place(files, f, name.as_ref()))
    })
    .flatten()
}

fn describe(defs: &Defs, id: &DefId, k: Kind) -> String {
    match k {
        Kind::Part => defs.part(id).map(|p| describe_part(defs, &p)).unwrap_or_default(),
        Kind::Module => defs.module(id).map(|m| format!("```weft\n{}\n```", module_signature(m))).unwrap_or_default(),
        Kind::Interface => defs
            .iface(id)
            .map(|i| {
                let fields: Vec<String> = i
                    .fields
                    .iter()
                    .map(|f| match &f.shape {
                        Shape::Net => format!("{};", f.name),
                        Shape::Array(n, elem) if **elem == Shape::Net => format!("{}[{n}];", f.name),
                        Shape::Array(n, elem) => format!("{}[{n}]: {};", f.name, defs.shape_name(elem)),
                        other => format!("{}: {};", f.name, defs.shape_name(other)),
                    })
                    .collect();
                format!("```weft\ninterface {} {{ {} }}\n```\nin `{}`", i.name, fields.join(" "), defs.file_label(id.0))
            })
            .unwrap_or_default(),
        Kind::Netclass => defs
            .netclass(id)
            .map(|nc| {
                let mut props = Vec::new();
                if let Some(z) = nc.impedance_ohm {
                    props.push(format!("impedance = {z}ohm;"));
                }
                if let Some(z) = nc.diff_impedance_ohm {
                    props.push(format!("diff_impedance = {z}ohm;"));
                }
                if let Some(s) = nc.skew_mm {
                    props.push(format!("skew = {s}mm;"));
                } else if let Some(s) = nc.skew_ps {
                    props.push(format!("skew = {s}ps;"));
                }
                if let Some(w) = nc.width_mm {
                    props.push(format!("width = {w}mm;"));
                }
                if let Some(c) = nc.clearance_mm {
                    props.push(format!("clearance = {c}mm;"));
                }
                if let Some(r) = &nc.route {
                    props.push(format!("route = {r};"));
                }
                if let Some(rv) = nc.return_vias {
                    props.push(format!("return_vias = {rv};"));
                }
                format!("```weft\nnetclass {} {{ {} }}\n```\nin `{}`", nc.name, props.join(" "), defs.file_label(id.0))
            })
            .unwrap_or_default(),
    }
}

fn describe_part(defs: &Defs, p: &Part) -> String {
    let lineage: Vec<String> = p.lineage.iter().rev().map(|(f, n)| format!("{}::{n}", defs.file_label(*f))).collect();
    let mut s = format!("**{}**: part, symbol `{}`\n\n{}\n", p.name, p.lib_id, lineage.join(" ← "));
    let fields: Vec<String> =
        p.fields.iter().filter(|(k, v)| k != "datasheet" && !v.is_empty()).map(|(k, v)| format!("{k} `{v}`")).collect();
    if !fields.is_empty() {
        s.push_str(&format!("\n{}\n", fields.join(" · ")));
    }
    let groups = pin_groups(p);
    s.push_str(&format!("\n{} pins:\n", p.pins.len()));
    const MAX: usize = 40;
    for (label, nums, dir) in groups.iter().take(MAX) {
        if nums.len() == 1 && nums[0] == *label {
            s.push_str(&format!("- `{label}` *{dir}*\n"));
        } else {
            s.push_str(&format!("- `{label}` {} *{dir}*\n", nums.join(", ")));
        }
    }
    if groups.len() > MAX {
        s.push_str(&format!("- … {} more\n", groups.len() - MAX));
    }
    if !p.ifaces.is_empty() {
        s.push_str("\ninterfaces:\n");
        for i in &p.ifaces {
            let ty = defs.shape_name(&i.shape);
            s.push_str(&format!("- `{}`: {ty} ({})\n", i.name, i.pins.join(", ")));
        }
    }
    if let Some(d) = p.field("datasheet").filter(|d| !d.is_empty() && *d != "~") {
        s.push_str(&format!("\n[datasheet]({d})\n"));
    }
    s
}

fn describe_member(defs: &Defs, files: &[SourceFile], locals: &BTreeMap<String, Local>, segs: &[String], name: &str) -> Option<String> {
    let base_local = locals.get(&segs[0])?;
    let (opt_id, is_comp, eff_segs) = comp_or_mod_segs(base_local, &segs[1..]);
    let prefix_str = {
        let mut s = segs[0].clone();
        for seg in &segs[1..] {
            match seg.as_str() {
                "[]" | "[..]" | "[..,]" => s.push_str("[…]"),
                "chunks()" => s.push_str(".chunks(…)"),
                other if !s.is_empty() => {
                    s.push('.');
                    s.push_str(other);
                }
                other => s.push_str(other),
            }
        }
        if !s.is_empty() {
            s.push('.');
        }
        s
    };
    if let Some(id) = opt_id
        && eff_segs.is_empty()
    {
        if is_comp {
            let p = defs.part(id)?;
            if let Some(i) = p.ifaces.iter().find(|i| i.name == name) {
                let leaves = defs.shape_leaves(&i.shape);
                let map: Vec<String> =
                    leaves.iter().zip(&i.pins).map(|((_, ds), pin)| format!("`{}` = `{pin}`", ds.trim_start_matches('.'))).collect();
                return Some(format!("`{prefix_str}{name}`: {} of `{}`\n\n{}", defs.shape_name(&i.shape), p.name, map.join(" · ")));
            }
            if let Some((_, nums)) = p.aliases.iter().find(|(a, _)| a == name) {
                let pin = p.pins.iter().find(|pin| nums.first() == Some(&pin.number));
                let orig = pin.and_then(|x| x.name.as_deref()).unwrap_or_else(|| nums.first().map_or("", String::as_str));
                let dir = pin.map_or("Unspecified", |x| x.dir.as_str());
                return Some(format!("`{prefix_str}{name}`: alias of `{orig}` (pin {} of `{}`), *{dir}*", nums.join(", "), p.name));
            }
            let g = pin_groups(&p).into_iter().find(|(l, nums, _)| l == name || nums.iter().any(|n| n == name))?;
            return Some(format!("`{prefix_str}{name}`: pin {} of `{}`, *{}*", g.1.join(", "), p.name, g.2));
        } else {
            let m = defs.module(id)?;
            let pd = m.ports.iter().find(|p| p.name == name)?;
            return Some(format!("`{prefix_str}{}`: port of `{}` ({})", pd.name, m.name, pd.detail()));
        }
    }
    if let Some(id) = opt_id
        && is_comp
        && let [pin_name] = eff_segs
        && name == "pins"
    {
        let p = defs.part(id)?;
        let nums = p.lookup(pin_name);
        if !nums.is_empty() {
            return Some(format!("`{prefix_str}pins`: `net[{}]` ({} physical pad(s): {})", nums.len(), nums.len(), nums.join(", ")));
        }
    }
    if let Local::Comp(id) = base_local
        && segs.len() == 2
        && let Some(p) = defs.part(id)
        && let Some(pi) = p.ifaces.iter().find(|i| i.name == segs[1])
        && let Shape::Iface(iid) = &pi.shape
        && let Some(f) = defs.iface(iid)
        && let Some(fld) = f.fields.iter().find(|fld| fld.name == name)
        && fld.stride == 1
    {
        return Some(format!("`{prefix_str}{name}`: signal of {} = pin `{}` of `{}`", f.name, pi.pins[fld.offset], p.name));
    }
    let cshape = container_shape(defs, files, base_local, &segs[1..])?;
    if name == "join" && is_wire_array(&cshape) {
        return Some(format!("`{prefix_str}join`: ties all wires of `{}` onto one net", defs.shape_name(&cshape)));
    }
    if let Some(iid) = inner_iface(&cshape) {
        let f = defs.iface(iid)?;
        let fld = f.fields.iter().find(|fld| fld.name == name)?;
        let kind = match &fld.shape {
            Shape::Net => format!("signal of {}", f.name),
            other => format!("`{}` in {}", defs.shape_name(other), f.name),
        };
        return Some(format!("`{prefix_str}{name}`: {kind}"));
    }
    None
}
