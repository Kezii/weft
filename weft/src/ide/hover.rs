//! Hover documentation, BOM field preview, and go-to-definition.

use super::resolve::{Local, Role, Target, declaration, name_at, parse, place, resolve};
use super::{Ctx, pin_groups, with_defs_at};
use crate::ast::{Call, ModuleDef};
use crate::compile;
use crate::elab::{self, DefId, Defs, Kind, Part};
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
    let ports: Vec<String> = m
        .ports
        .iter()
        .map(|(p, t)| match t {
            Some(t) => format!("{p}: {}", t.join("::")),
            None => p.to_string(),
        })
        .collect();
    format!("module {}({})", m.name, ports.join(", "))
}

pub fn hover(ctx: &Ctx) -> Option<String> {
    let items = parse(ctx.path, ctx.text);
    let o = name_at(&items, ctx.text, ctx.line, ctx.col)?;
    with_defs_at(ctx, true, |defs, files, fi| match resolve(&o, defs, files, fi)? {
        Target::File(f) => Some(format!("namespace `{}`: {} definitions", defs.file_label(f), defs.items_of(f).len())),
        Target::Member(l, segs, name, base) => {
            let mut locals = BTreeMap::new();
            locals.insert(base.clone(), l);
            let mut all = vec![base];
            all.extend(segs);
            describe_member(defs, &locals, &all, &name)
        }
        Target::Local(word, m, l) => {
            let what = match l {
                Local::Net => "net".to_string(),
                Local::Bundle(i) => format!("`{}` bundle", defs.iface(&i)?.name),
                Local::Comp(p) => return Some(format!("`{word}`: {}", describe(defs, &p, Kind::Part))),
                Local::Mod(mid) => format!("instance of {}", module_signature(defs.module(&mid)?)),
            };
            let port = m.ports.iter().any(|(p, _)| *p == word);
            Some(format!("`{word}`: {}{what}", if port { "port, " } else { "" }))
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
    })
    .flatten()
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
                format!(
                    "```weft\ninterface {} {{ {} }}\n```\nin `{}`",
                    i.name,
                    i.signals.iter().map(|s| format!("{s};")).collect::<Vec<_>>().join(" "),
                    defs.file_label(id.0)
                )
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
            let ty = defs.iface(&i.iface).map_or(String::new(), |f| f.name.clone());
            s.push_str(&format!("- `{}`: {ty} ({})\n", i.name, i.pins.join(", ")));
        }
    }
    if let Some(d) = p.field("datasheet").filter(|d| !d.is_empty() && *d != "~") {
        s.push_str(&format!("\n[datasheet]({d})\n"));
    }
    s
}

fn describe_member(defs: &Defs, locals: &BTreeMap<String, Local>, segs: &[String], name: &str) -> Option<String> {
    match (locals.get(&segs[0])?, &segs[1..]) {
        (Local::Comp(id), []) => {
            let p = defs.part(id)?;
            if let Some(i) = p.ifaces.iter().find(|i| i.name == name) {
                let f = defs.iface(&i.iface)?;
                let map: Vec<String> = f.signals.iter().zip(&i.pins).map(|(s, pin)| format!("`{s}` = `{pin}`")).collect();
                let owner = if segs[0].is_empty() { String::new() } else { format!("{}.", segs[0]) };
                return Some(format!("`{owner}{name}`: {} of `{}`\n\n{}", f.name, p.name, map.join(" · ")));
            }
            let g = pin_groups(&p).into_iter().find(|(l, nums, _)| l == name || nums.iter().any(|n| n == name))?;
            let owner = if segs[0].is_empty() { String::new() } else { format!("{}.", segs[0]) };
            Some(format!("`{owner}{name}`: pin {} of `{}`, *{}*", g.1.join(", "), p.name, g.2))
        }
        (Local::Comp(id), [iface]) => {
            let p = defs.part(id)?;
            let i = p.ifaces.iter().find(|i| &i.name == iface)?;
            let f = defs.iface(&i.iface)?;
            let k = f.signals.iter().position(|s| s == name)?;
            Some(format!("`{}.{iface}.{name}`: signal of {} = pin `{}` of `{}`", segs[0], f.name, i.pins[k], p.name))
        }
        (Local::Bundle(i), []) => Some(format!("`{}.{name}`: signal of {}", segs[0], defs.iface(i)?.name)),
        (Local::Mod(m), []) => {
            let m = defs.module(m)?;
            let (p, t) = m.ports.iter().find(|(p, _)| p == name)?;
            Some(format!("`{}.{p}`: port of `{}` ({})", segs[0], m.name, t.as_ref().map_or("net".into(), |t| t.join("::"))))
        }
        _ => None,
    }
}
