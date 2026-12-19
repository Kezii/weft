//! Context-aware completion providers for `.weft` source and BOM files.

use super::hover::module_signature;
use super::resolve::{Local, comp_or_mod_segs, container_shape, inner_iface, is_wire_array, module_def, module_locals};
use super::scan::{enclosing, file_items, is_word, member_chain, module_port_type_prefix, open_call_context, prefix, string_after};
use super::{CItem, CKind, Completion, Ctx, Footprints, is_ident, pin_groups, with_defs};
use crate::elab::{self, DefId, Defs, Kind, Shape, SourceFile};
use crate::home;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub fn complete(ctx: &Ctx, footprints: &dyn Fn() -> Footprints) -> Completion {
    let pre = prefix(ctx);
    let done = |items| Completion { items, incomplete: false };

    // ---- inside strings
    if let Some((typed, start)) = string_after(&pre, "footprint") {
        return complete_footprint(&typed, start, &footprints());
    }
    if let Some((typed, start)) = string_after(&pre, "kicad") {
        return done(complete_symbol(&typed, start));
    }
    if pre.chars().filter(|&c| c == '"').count() % 2 == 1 {
        return done(Vec::new());
    }

    // ---- use
    let t = pre.trim_start();
    if let Some(rest) = t.strip_prefix("use ") {
        return done(complete_use(ctx, rest.trim_start()));
    }

    let (depth, item) = enclosing(ctx);
    if depth == 0 {
        if let Some(rest) = t.strip_prefix("part ").and_then(|r| r.split_once('=')).map(|(_, b)| b.trim_start()) {
            let mut v = with_defs(ctx, |defs, _| callables(defs, rest, &[Kind::Part])).unwrap_or_default();
            if !rest.contains("::") {
                v.push(CItem::new("kicad", CKind::Keyword).detail("a KiCad symbol: kicad \"Lib:Symbol\"").insert("kicad \""));
            }
            return done(v);
        }
        // Inside `module Foo(a: |)` or `module Foo(a: Ns::|)` (single- or multi-line)
        if let Some(tp) = module_port_type_prefix(ctx) {
            let v = with_defs(ctx, |defs, _| callables(defs, &tp, &[Kind::Interface, Kind::Part])).unwrap_or_default();
            return done(v);
        }
        return done(["use", "part", "interface", "module", "netclass", "bom"].iter().map(|k| CItem::new(*k, CKind::Keyword)).collect());
    }
    let Some((kw, name)) = item else { return done(Vec::new()) };

    // ---- after a single `:`: a type (`port: T`, `net x: T`, `net x: Ns::T`,
    // `iface x: T`, `name: Part(...)`) or, in a pin declaration, a direction
    let before_word = pre.trim_end_matches(is_word).trim_end();
    if before_word.ends_with('@') {
        let mut v = with_defs(ctx, |defs, _| callables(defs, "", &[Kind::Netclass])).unwrap_or_default();
        v.extend(
            [
                ("90ohm", "differential impedance"),
                ("100ohm", "differential impedance"),
                ("50ohm", "single-ended impedance"),
                ("3.3V", "rail voltage"),
                ("0V", "ground voltage"),
            ]
            .into_iter()
            .map(|(lbl, det)| CItem::new(lbl, CKind::Keyword).detail(det)),
        );
        return done(v);
    }
    let type_prefix = if before_word.ends_with(':') && !before_word.ends_with("::") {
        Some("")
    } else if before_word.ends_with("::") {
        // Check whether this qualified path follows a single `:` type annotation
        let head = before_word.trim_end_matches(|c: char| is_word(c) || c == ':').trim_end();
        let raw_path = before_word.strip_prefix(head).unwrap_or("").trim_start();
        let colon_pos = before_word.rfind("::").unwrap_or(0);
        let before_ns = before_word[..colon_pos].trim_end_matches(is_word).trim_end();
        (before_ns.ends_with(':') && !before_ns.ends_with("::")).then_some(raw_path.trim_start_matches(':').trim_start())
    } else {
        None
    };
    let type_pos = type_prefix.is_some();
    if type_pos && kw == "part" && (t.starts_with("pin ") || t.starts_with("pins ") || t.starts_with("alias ") || t.starts_with("dir ")) {
        return done(elab::DIRS.iter().map(|d| CItem::new(*d, CKind::Keyword).detail("pin direction")).collect());
    }

    let r = with_defs(ctx, |defs, files| {
        if let Some(tp) = type_prefix {
            if kw == "part" && t.starts_with("domain ") {
                let Some(p) = defs.part(&(0, name.clone())) else { return Vec::new() };
                let mut v = Vec::new();
                for (label, _, dir) in super::pin_groups(&p) {
                    if crate::lex::is_ident(&label) {
                        v.push(CItem::new(label, CKind::Field).detail(dir));
                    }
                }
                for i in &p.ifaces {
                    v.push(CItem::new(i.name.clone(), CKind::Interface).detail(defs.shape_name(&i.shape)));
                }
                return v;
            }
            if kw == "interface" {
                let mut v = callables(defs, tp, &[Kind::Interface]);
                if !tp.contains("::") {
                    v.extend(elab::DIRS.iter().map(|d| CItem::new(*d, CKind::Keyword).detail("pin direction")));
                }
                return v;
            }
            let kinds: &[Kind] = if kw == "part" { &[Kind::Interface] } else { &[Kind::Interface, Kind::Part] };
            return callables(defs, tp, kinds);
        }
        match kw.as_str() {
            "part" => part_body(defs, files, &name),
            "netclass" => elab::NETCLASS_FIELDS
                .iter()
                .map(|f| CItem::new(*f, CKind::Field).detail("netclass rule").insert(format!("{f} = ")))
                .collect(),
            // BOM file: parts, then their fields
            "bom" if depth == 1 => callables(defs, &pre, &[Kind::Part]),
            "bom" => {
                let required = ctx.opts.bom.as_ref().map(|b| b.required.clone()).unwrap_or_default();
                let mut fields: Vec<String> = vec!["footprint".into(), "datasheet".into(), "fitted".into(), "bom".into()];
                for r in required {
                    if !fields.contains(&r) {
                        fields.push(r);
                    }
                }
                fields.into_iter().map(|f| CItem::new(f.clone(), CKind::Field).insert(format!("{f} = "))).collect()
            }
            "module" => {
                let Some(m) = module_def(files, 0, &name) else { return callables(defs, &pre, &[Kind::Part, Kind::Module]) };
                let locals = module_locals(defs, 0, m);
                if let Some((segs, _, dot)) = member_chain(&pre) {
                    return members(defs, files, &locals, &segs, dot);
                }
                in_module(ctx, defs, &locals, &pre)
            }
            _ => Vec::new(),
        }
    });
    done(r.unwrap_or_default())
}

fn complete_footprint(typed: &str, start: usize, all: &[String]) -> Completion {
    const MAX: usize = 300;
    let lower = typed.to_lowercase();
    let mut items = Vec::new();
    let mut incomplete = false;
    if !typed.contains(':') && typed.len() < 3 {
        let mut libs: Vec<&str> = all.iter().filter_map(|f| f.split(':').next()).collect();
        libs.dedup();
        for l in libs.into_iter().filter(|l| l.to_lowercase().starts_with(&lower)) {
            items.push(CItem::new(format!("{l}:"), CKind::Footprint).detail("footprint library").replace_from(start));
        }
        return Completion { items, incomplete: true };
    }
    for f in all.iter().filter(|f| f.to_lowercase().contains(&lower)) {
        if items.len() == MAX {
            incomplete = true;
            break;
        }
        items.push(CItem::new(f.clone(), CKind::Footprint).replace_from(start));
    }
    Completion { items, incomplete: incomplete || !typed.contains(':') }
}

/// `kicad "Lib:Symbol"`: libraries, then the symbols of the chosen one.
fn complete_symbol(typed: &str, start: usize) -> Vec<CItem> {
    match typed.split_once(':') {
        None => home::stock_symbol_libs()
            .into_iter()
            .map(|l| CItem::new(format!("{l}:"), CKind::Namespace).detail("KiCad symbol library").replace_from(start))
            .collect(),
        Some((lib, _)) => {
            stock_symbols(lib).into_iter().map(|s| CItem::new(format!("{lib}:{s}"), CKind::Part).replace_from(start)).collect()
        }
    }
}

/// Top-level symbol names of a stock .kicad_sym (without converting it).
fn stock_symbols(lib: &str) -> Vec<String> {
    for d in ["/usr/share/kicad/symbols", "/usr/local/share/kicad/symbols"] {
        if let Ok(text) = std::fs::read_to_string(Path::new(d).join(format!("{lib}.kicad_sym"))) {
            return text
                .lines()
                .filter_map(|l| l.strip_prefix("\t(symbol \"").or_else(|| l.strip_prefix("  (symbol \"")))
                .filter_map(|r| r.split('"').next())
                .map(str::to_string)
                .collect();
        }
    }
    Vec::new()
}

fn item_kind(kw: &str) -> CKind {
    match kw {
        "part" => CKind::Part,
        "interface" | "netclass" => CKind::Interface,
        _ => CKind::Module,
    }
}

fn complete_use(ctx: &Ctx, rest: &str) -> Vec<CItem> {
    // the path up to the segment being typed; inside `{...}` the path before `{`
    let head = match rest.rfind('{') {
        Some(b) => &rest[..b],
        None => &rest[..rest.rfind("::").map_or(0, |i| i + 2)],
    };
    let segs: Vec<String> = head.split("::").map(|s| s.trim().trim_matches('"').to_string()).filter(|s| !s.is_empty()).collect();
    let dir = ctx.path.parent().unwrap_or(Path::new("."));
    let segs_ref: Vec<&str> = segs.iter().map(String::as_str).collect();
    match segs_ref.as_slice() {
        [] => {
            let mut v = vec![
                CItem::new("kicad", CKind::Namespace).detail("KiCad symbol libraries"),
                CItem::new("std", CKind::Namespace).detail("weft standard library"),
            ];
            if let Ok(rd) = std::fs::read_dir(dir) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.extension().is_some_and(|x| x == "weft")
                        && p != ctx.path
                        && let Some(s) = p.file_stem()
                    {
                        v.push(CItem::new(s.to_string_lossy(), CKind::File).detail("file in this directory"));
                    }
                }
            }
            v
        }
        ["kicad"] => {
            let mut libs: Vec<(String, &str)> = ctx.opts.libs.keys().map(|k| (k.clone(), "project library")).collect();
            for l in home::stock_symbol_libs() {
                if !libs.iter().any(|(n, _)| *n == l) {
                    libs.push((l, "KiCad library"));
                }
            }
            libs.into_iter()
                .map(|(l, d)| {
                    let label = if is_ident(&l) { l.clone() } else { format!("\"{l}\"") };
                    CItem::new(label, CKind::Namespace).detail(d)
                })
                .collect()
        }
        ["kicad", lib] => {
            let file = match ctx.opts.libs.get(*lib) {
                Some(sym) => home::local_lib(lib, sym),
                None => home::kicad_lib(lib, false),
            };
            file.map(|f| {
                file_items(&f).into_iter().map(|(k, n)| CItem::new(n, item_kind(&k)).detail(format!("{k} in kicad::{lib}"))).collect()
            })
            .unwrap_or_default()
        }
        ["std"] => home::std_names().into_iter().map(|n| CItem::new(n, CKind::Namespace)).collect(),
        ["std", name] => home::std_file(name)
            .map(|f| file_items(&f).into_iter().map(|(k, n)| CItem::new(n, item_kind(&k)).detail(format!("{k} in std::{name}"))).collect())
            .unwrap_or_default(),
        local => {
            let f = local.iter().collect::<PathBuf>().with_extension("weft");
            file_items(&dir.join(f)).into_iter().map(|(k, n)| CItem::new(n, item_kind(&k)).detail(k)).collect()
        }
    }
}

/// Parts / modules / interfaces visible here; after `Ns::`, the ones of that namespace.
fn callables(defs: &Defs, pre: &str, kinds: &[Kind]) -> Vec<CItem> {
    let word_start: String = pre.chars().rev().take_while(|c| is_word(*c) || *c == ':').collect::<Vec<_>>().into_iter().rev().collect();
    if let Some((ns, _)) = word_start.rsplit_once("::") {
        return defs
            .namespaces(0)
            .into_iter()
            .filter(|(a, _)| a == ns)
            .flat_map(|(_, f)| defs.items_of(f).into_iter().map(move |(n, k)| (n, k, f)))
            .filter(|(_, k, _)| kinds.contains(k))
            .map(|(n, k, f)| def_item(defs, &(f, n.clone()), &n, k))
            .collect();
    }
    let mut v: Vec<CItem> =
        defs.visible(0).into_iter().filter(|(_, k, _)| kinds.contains(k)).map(|(n, k, id)| def_item(defs, &id, &n, k)).collect();
    for (a, f) in defs.namespaces(0) {
        v.push(CItem::new(format!("{a}::"), CKind::Namespace).detail(defs.file_label(f).to_string()));
    }
    v
}

fn def_item(defs: &Defs, id: &DefId, name: &str, k: Kind) -> CItem {
    let detail = match k {
        Kind::Part => defs.part(id).map(|p| p.lib_id.clone()).unwrap_or_default(),
        Kind::Module => defs.module(id).map(module_signature).unwrap_or_default(),
        Kind::Interface => defs
            .iface(id)
            .map(|i| format!("{{ {} }}", i.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", ")))
            .unwrap_or_default(),
        Kind::Netclass => "netclass".into(),
    };
    let kind = match k {
        Kind::Part => CKind::Part,
        Kind::Module => CKind::Module,
        Kind::Interface | Kind::Netclass => CKind::Interface,
    };
    CItem::new(name, kind).detail(detail)
}

fn part_body(defs: &Defs, _files: &[SourceFile], name: &str) -> Vec<CItem> {
    let mut v: Vec<CItem> = ["pin", "pins", "alias", "dir", "domain", "swappable", "iface", "ends", "polarized"]
        .iter()
        .map(|k| CItem::new(*k, CKind::Keyword))
        .collect();
    let mut fields: Vec<String> = elab::INSTANCE_FIELDS.iter().filter(|&&f| f != "ref" && f != "near").map(|s| s.to_string()).collect();
    if let Some(p) = defs.part(&(0, name.to_string())) {
        for (f, _) in &p.fields {
            if !fields.contains(f) && f != "prefix" {
                fields.push(f.clone());
            }
        }
    }
    v.extend(fields.into_iter().map(|f| CItem::new(f.clone(), CKind::Field).insert(format!("{f} = "))));
    v
}

/// Statement or argument position inside a module.
fn in_module(ctx: &Ctx, defs: &Defs, locals: &BTreeMap<String, Local>, pre: &str) -> Vec<CItem> {
    // inside the arguments of a call (single- or multi-line): fields of a part, ports of a module
    if let Some((callee, _)) = open_call_context(ctx) {
        let path: Vec<String> = callee.split("::").map(str::to_string).collect();
        match defs.lookup(0, &path) {
            Some((id, Kind::Part)) => {
                let p = defs.part(&id);
                let mut fields: Vec<String> = elab::INSTANCE_FIELDS.iter().map(|s| s.to_string()).collect();
                if let Some(p) = p {
                    for (f, _) in &p.fields {
                        if !fields.contains(f) && f != "prefix" {
                            fields.push(f.clone());
                        }
                    }
                }
                let mut v: Vec<CItem> = fields.into_iter().map(|f| CItem::new(f.clone(), CKind::Field).insert(format!("{f} = "))).collect();
                for (n, l) in locals {
                    if let Local::Val(def) = l {
                        let d = def.as_ref().map_or_else(|| "const".into(), |x| format!("const = {x}"));
                        v.push(CItem::new(n.clone(), CKind::Field).detail(d));
                    }
                }
                return v;
            }
            Some((id, Kind::Module)) => {
                let mut v = local_items(defs, locals);
                if let Some(m) = defs.module(&id) {
                    for pd in &m.ports {
                        let kind_label = if pd.is_const() { "param" } else { "port" };
                        v.push(
                            CItem::new(format!("{} =", pd.name), CKind::Field)
                                .detail(format!("{kind_label}: {}", pd.detail()))
                                .insert(format!("{} = ", pd.name)),
                        );
                    }
                }
                return v;
            }
            None if path.len() == 1 && elab::LAYOUT_BUILTINS.contains(&path[0].as_str()) => {
                let mut v = local_items(defs, locals);
                let extra: &[&str] = match path[0].as_str() {
                    "near" => &["max"],
                    "match" => &["tol", "name"],
                    "keep_away" => &["gap"],
                    "flow" | "swappable" => &["name"],
                    _ => &[],
                };
                for k in extra {
                    v.push(CItem::new(format!("{k} ="), CKind::Field).detail("layout parameter").insert(format!("{k} = ")));
                }
                return v;
            }
            _ => {}
        }
    }
    let mut v = local_items(defs, locals);
    v.extend(callables(defs, pre, &[Kind::Part, Kind::Module]));
    v.extend(["net", "nc"].iter().map(|k| CItem::new(*k, CKind::Keyword)));
    v.extend(elab::LAYOUT_BUILTINS.iter().map(|k| CItem::new(*k, CKind::Keyword).detail("layout directive")));
    v
}

fn local_items(defs: &Defs, locals: &BTreeMap<String, Local>) -> Vec<CItem> {
    locals
        .iter()
        .map(|(n, l)| match l {
            Local::Net => CItem::new(n.clone(), CKind::Net).detail("net"),
            Local::Bundle(sh) => CItem::new(n.clone(), CKind::Net).detail(defs.shape_name(sh)),
            Local::Comp(p) => CItem::new(n.clone(), CKind::Net).detail(defs.part(p).map_or(String::new(), |p| p.name.clone())),
            Local::CompArray(p, len) => {
                CItem::new(n.clone(), CKind::Net).detail(defs.part(p).map_or(String::new(), |p| format!("{}[{len}]", p.name)))
            }
            Local::Mod(m) => CItem::new(n.clone(), CKind::Net).detail(defs.module(m).map_or(String::new(), |m| m.name.to_string())),
            Local::ModArray(m, len) => {
                CItem::new(n.clone(), CKind::Net).detail(defs.module(m).map_or(String::new(), |m| format!("{}[{len}]", m.name)))
            }
            Local::Val(def) => {
                let d = def.as_ref().map_or_else(|| "const".into(), |x| format!("const = {x}"));
                CItem::new(n.clone(), CKind::Field).detail(d)
            }
        })
        .collect()
}

/// After `u.`: pins and interfaces of a part / component array, `.pins` on a
/// multi-pad pin, `.join` / `.chunks(...)` on arrays, projected signals of an
/// interface or array of interfaces, or ports of a module / module array.
fn members(defs: &Defs, files: &[SourceFile], locals: &BTreeMap<String, Local>, segs: &[String], dot: usize) -> Vec<CItem> {
    let pin_item = |label: &str, detail: String| {
        if is_ident(label) {
            CItem::new(label, CKind::Pin).detail(detail)
        } else {
            // replaces the `.` just typed: the editor matches `.NAME` against it
            let mut i = CItem::new(format!("[\"{label}\"]"), CKind::Pin).detail(detail).insert(format!("[\"{label}\"]")).replace_from(dot);
            i.filter = Some(format!(".{label}"));
            i
        }
    };
    let signals = |i: &DefId| -> Vec<CItem> {
        defs.iface(i).map_or(Vec::new(), |f| {
            f.fields
                .iter()
                .map(|fld| {
                    let ty = match &fld.shape {
                        Shape::Net => format!("signal of {}", f.name),
                        other => format!("{} in {}", defs.shape_name(other), f.name),
                    };
                    CItem::new(fld.name.clone(), CKind::Pin).detail(ty)
                })
                .collect()
        })
    };
    let Some(base_local) = locals.get(&segs[0]) else { return Vec::new() };
    let (opt_id, is_comp, eff_segs) = comp_or_mod_segs(base_local, &segs[1..]);
    if let Some(id) = opt_id
        && eff_segs.is_empty()
    {
        if is_comp {
            let Some(p) = defs.part(id) else { return Vec::new() };
            let mut v: Vec<CItem> = pin_groups(&p)
                .into_iter()
                .map(|(l, nums, dir)| {
                    pin_item(
                        &l,
                        format!("{} {dir}", if nums.len() > 1 { format!("pins {}", nums.join(", ")) } else { format!("pin {}", nums[0]) }),
                    )
                })
                .collect();
            for (aname, nums) in &p.aliases {
                let orig = p
                    .pins
                    .iter()
                    .find(|pin| nums.first() == Some(&pin.number))
                    .map(|pin| (pin.name.as_deref().unwrap_or(&pin.number), pin.dir.as_str()));
                let detail = match orig {
                    Some((oname, dir)) => format!("alias of {oname} ({dir})"),
                    None => format!("alias ({})", nums.join(", ")),
                };
                v.push(pin_item(aname, detail));
            }
            for i in &p.ifaces {
                let ty = defs.shape_name(&i.shape);
                v.push(CItem::new(i.name.clone(), CKind::Interface).detail(format!("{ty} ({})", i.pins.join(", "))));
            }
            return v;
        } else {
            return defs.module(id).map_or(Vec::new(), |m| {
                m.ports.iter().filter(|p| !p.is_const()).map(|p| CItem::new(p.name.as_str(), CKind::Net).detail(p.detail())).collect()
            });
        }
    }
    let mut out = Vec::new();
    if let Some(id) = opt_id
        && is_comp
        && let [pin_name] = eff_segs
        && let Some(p) = defs.part(id)
        && p.ifaces.iter().all(|i| i.name != *pin_name)
    {
        let nums = p.lookup(pin_name);
        if !nums.is_empty() {
            out.push(CItem::new("pins", CKind::Keyword).detail(format!("{} physical pad(s): {}", nums.len(), nums.join(", "))));
        }
    }
    if let Some(cshape) = container_shape(defs, files, base_local, &segs[1..]) {
        if let Some(iid) = inner_iface(&cshape) {
            out.extend(signals(iid));
        }
        if matches!(cshape, Shape::Array(..)) {
            out.push(CItem::new("chunks", CKind::Keyword).detail("split array into chunks of K").insert("chunks("));
        }
        if is_wire_array(&cshape) {
            out.push(CItem::new("join", CKind::Keyword).detail("tie all wires of this array onto one net"));
        }
    }
    out
}
