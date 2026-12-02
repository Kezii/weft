//! `weft lsp`: the language server, over stdio.
//!
//! Diagnostics: on every change, the open buffers are checked like `weft
//! check` would on disk (unsaved text included). A file reached from its
//! project's main source is checked through the whole project, so errors that
//! depend on how it is used show up too; any other file is checked on its own.
//! Nothing is written (no bom.csv, no weft.lock).
//!
//! Completion and hover: see `ide.rs`.

use crate::compile::{self, Options};
use crate::manifest::Project;
use crate::parse::Error;
use crate::ide;
use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument, Notification as _,
    PublishDiagnostics,
};
use lsp_types::request::{Completion, GotoDefinition, HoverRequest, Request as _};
use lsp_types::{
    CompletionItem, CompletionItemKind, CompletionList, CompletionOptions, CompletionParams, CompletionResponse,
    CompletionTextEdit, Diagnostic, GotoDefinitionParams, GotoDefinitionResponse, Location, OneOf, DiagnosticSeverity, Hover, HoverContents, HoverParams, HoverProviderCapability,
    InitializeParams, MarkupContent, MarkupKind, Position, PublishDiagnosticsParams, Range, ServerCapabilities,
    TextDocumentSyncCapability, TextDocumentSyncKind, TextEdit, Url,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

struct Server {
    conn: Connection,
    /// Open documents: canonical path -> text.
    docs: HashMap<PathBuf, String>,
    /// Files that currently have diagnostics, to clear them when fixed.
    flagged: BTreeSet<PathBuf>,
    /// The last text of each file that loaded: completion falls back on it
    /// when the buffer does not parse.
    last_good: HashMap<PathBuf, String>,
    /// "Lib:Name" of every footprint, built on first use.
    footprints: Option<Vec<String>>,
}

pub fn run() -> Result<(), Error> {
    let err = |e: &dyn std::fmt::Display| Error::bare(format!("lsp: {e}"));
    let (conn, io) = Connection::stdio();
    let caps = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        completion_provider: Some(CompletionOptions {
            trigger_characters: Some([".", ":", "\"", "(", ",", "{"].iter().map(|s| s.to_string()).collect()),
            ..Default::default()
        }),
        hover_provider: Some(HoverProviderCapability::Simple(true)),
        definition_provider: Some(OneOf::Left(true)),
        ..Default::default()
    };
    let params = conn.initialize(serde_json::to_value(caps).unwrap()).map_err(|e| err(&e))?;
    let _: InitializeParams = serde_json::from_value(params).map_err(|e| err(&e))?;
    let mut s = Server { conn, docs: HashMap::new(), flagged: BTreeSet::new(), last_good: HashMap::new(), footprints: None };
    s.main_loop().map_err(|e| err(&e))?;
    drop(s); // closes the connection, so that the I/O threads can end
    io.join().map_err(|e| err(&e))?;
    Ok(())
}

fn path_of(uri: &Url) -> Option<PathBuf> {
    let p = uri.to_file_path().ok()?;
    Some(p.canonicalize().unwrap_or(p))
}

impl Server {
    fn main_loop(&mut self) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
        while let Ok(msg) = self.conn.receiver.recv() {
            match msg {
                Message::Request(req) => {
                    if self.conn.handle_shutdown(&req)? {
                        return Ok(());
                    }
                    let resp = self.request(req);
                    self.conn.sender.send(resp.into())?;
                }
                Message::Notification(n) => self.notification(n)?,
                Message::Response(_) => {}
            }
        }
        Ok(())
    }

    fn request(&mut self, req: Request) -> Response {
        let id = req.id.clone();
        let result = match req.method.as_str() {
            Completion::METHOD => serde_json::from_value::<CompletionParams>(req.params)
                .map(|p| serde_json::to_value(self.completion(p)).unwrap()),
            GotoDefinition::METHOD => serde_json::from_value::<GotoDefinitionParams>(req.params)
                .map(|p| serde_json::to_value(self.definition(p)).unwrap()),
            HoverRequest::METHOD => {
                serde_json::from_value::<HoverParams>(req.params).map(|p| serde_json::to_value(self.hover(p)).unwrap())
            }
            m => {
                return Response::new_err(id, lsp_server::ErrorCode::MethodNotFound as i32, format!("not supported: {m}"));
            }
        };
        match result {
            Ok(v) => Response::new_ok(id, v),
            Err(e) => Response::new_err(id, lsp_server::ErrorCode::InvalidParams as i32, e.to_string()),
        }
    }

    /// Context for ide.rs at a position: (ctx parts) or None if the file is unknown.
    fn ide_ctx<R>(&self, uri: &Url, pos: Position, f: impl FnOnce(&ide::Ctx) -> R) -> Option<R> {
        let path = path_of(uri)?;
        let text = self.text(&path);
        let line = pos.line as usize;
        let col = char_col(text.lines().nth(line).unwrap_or(""), pos.character);
        let project = path.parent().and_then(|d| Project::find_from(d.to_path_buf()).ok());
        let mut opts = Options { overlay: self.docs.clone(), ..Default::default() };
        let mut bom = None;
        if let Some(p) = &project {
            opts.libs = p.libs().unwrap_or_default();
            bom = Some(p.path(&p.m.bom.file));
        }
        let ctx = ide::Ctx {
            path: &path,
            text: &text,
            line,
            col,
            opts: &opts,
            last_good: self.last_good.get(&path).map(String::as_str),
            bom,
        };
        Some(f(&ctx))
    }

    fn completion(&mut self, p: CompletionParams) -> Option<CompletionResponse> {
        let pos = p.text_document_position.position;
        let uri = p.text_document_position.text_document.uri;
        if self.footprints.is_none() {
            self.footprints = Some(footprint_index(&uri));
        }
        let fps = self.footprints.clone().unwrap_or_default();
        let text = path_of(&uri).map(|p| self.text(&p)).unwrap_or_default();
        let line_text = text.lines().nth(pos.line as usize).unwrap_or("").to_string();
        let c = self.ide_ctx(&uri, pos, |ctx| ide::complete(ctx, &|| fps.clone()))?;
        let items = c
            .items
            .into_iter()
            .map(|i| {
                let text = i.insert.clone().unwrap_or_else(|| i.label.clone());
                let text_edit = i.replace_from.map(|from| {
                    let start = Position::new(pos.line, utf16_col(&line_text, from));
                    CompletionTextEdit::Edit(TextEdit { range: Range { start, end: pos }, new_text: text.clone() })
                });
                CompletionItem {
                    label: i.label,
                    kind: Some(match i.kind {
                        ide::CKind::Keyword => CompletionItemKind::KEYWORD,
                        ide::CKind::Module => CompletionItemKind::FUNCTION,
                        ide::CKind::Part => CompletionItemKind::CLASS,
                        ide::CKind::Interface => CompletionItemKind::INTERFACE,
                        ide::CKind::Namespace => CompletionItemKind::MODULE,
                        ide::CKind::Net => CompletionItemKind::VARIABLE,
                        ide::CKind::Field => CompletionItemKind::PROPERTY,
                        ide::CKind::Pin => CompletionItemKind::FIELD,
                        ide::CKind::File => CompletionItemKind::FILE,
                        ide::CKind::Footprint => CompletionItemKind::VALUE,
                    }),
                    detail: i.detail,
                    filter_text: i.filter.or_else(|| text_edit.as_ref().map(|_| text.clone())),
                    insert_text: if text_edit.is_none() { Some(text) } else { None },
                    text_edit,
                    ..Default::default()
                }
            })
            .collect();
        Some(CompletionResponse::List(CompletionList { is_incomplete: c.incomplete, items }))
    }

    fn definition(&mut self, p: GotoDefinitionParams) -> Option<GotoDefinitionResponse> {
        let pos = p.text_document_position_params.position;
        let uri = p.text_document_position_params.text_document.uri;
        let place = self.ide_ctx(&uri, pos, ide::definition)??;
        let text = self.text(&place.path);
        let line = text.lines().nth(place.line).unwrap_or("");
        let at = Position::new(place.line as u32, utf16_col(line, place.col));
        let uri = Url::from_file_path(&place.path).ok()?;
        Some(GotoDefinitionResponse::Scalar(Location { uri, range: Range { start: at, end: at } }))
    }

    fn hover(&mut self, p: HoverParams) -> Option<Hover> {
        let pos = p.text_document_position_params.position;
        let uri = p.text_document_position_params.text_document.uri;
        let md = self.ide_ctx(&uri, pos, ide::hover)??;
        Some(Hover { contents: HoverContents::Markup(MarkupContent { kind: MarkupKind::Markdown, value: md }), range: None })
    }

    fn notification(&mut self, n: Notification) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
        let changed = match n.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let p: lsp_types::DidOpenTextDocumentParams = serde_json::from_value(n.params)?;
                path_of(&p.text_document.uri).map(|path| {
                    self.docs.insert(path.clone(), p.text_document.text);
                    path
                })
            }
            DidChangeTextDocument::METHOD => {
                let p: lsp_types::DidChangeTextDocumentParams = serde_json::from_value(n.params)?;
                match (path_of(&p.text_document.uri), p.content_changes.into_iter().last()) {
                    (Some(path), Some(c)) => {
                        self.docs.insert(path.clone(), c.text);
                        Some(path)
                    }
                    _ => None,
                }
            }
            DidSaveTextDocument::METHOD => {
                let p: lsp_types::DidSaveTextDocumentParams = serde_json::from_value(n.params)?;
                path_of(&p.text_document.uri)
            }
            DidCloseTextDocument::METHOD => {
                let p: lsp_types::DidCloseTextDocumentParams = serde_json::from_value(n.params)?;
                if let Some(path) = path_of(&p.text_document.uri) {
                    self.docs.remove(&path);
                }
                None
            }
            _ => None,
        };
        if let Some(path) = changed {
            self.diagnose(&path)?;
        }
        Ok(())
    }

    /// Checks `path` (through its project when it is part of it) and publishes
    /// the diagnostics of every file involved.
    fn diagnose(&mut self, path: &Path) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
        let mut opts = Options { overlay: self.docs.clone(), ..Default::default() };
        let project = path.parent().and_then(|d| Project::find_from(d.to_path_buf()).ok());
        let mut result = None;
        if let Some(p) = &project {
            opts.libs = p.libs().unwrap_or_default();
            opts.ref_base = p.m.package.ref_base;
            let main = p.path(&p.m.package.source);
            let (seen, r) = compile::check(&main, p.m.package.top.as_deref(), &opts);
            if seen.iter().any(|s| s == path) {
                result = Some((seen, r));
            }
        }
        let (seen, r) = result.unwrap_or_else(|| compile::check(path, None, &opts));
        // remember the text if it loads, for completion while it does not
        if let Some(t) = self.docs.get(path) {
            if compile::load(path, &opts).is_ok() {
                self.last_good.insert(path.to_path_buf(), t.clone());
            }
        }

        // diagnostics per file
        let mut by_file: BTreeMap<PathBuf, Vec<Diagnostic>> = BTreeMap::new();
        for f in &seen {
            by_file.entry(f.clone()).or_default();
        }
        if let Err(e) = r {
            for e in std::iter::once(&e).chain(e.also.iter()) {
                let (file, range) = match &e.loc {
                    Some(l) => {
                        let f = PathBuf::from(&l.file);
                        let f = f.canonicalize().unwrap_or(f);
                        let text = self.text(&f);
                        (f, range_at(&text, l.line, l.col))
                    }
                    // no location: show it at the top of the file being edited
                    None => (path.to_path_buf(), Range::default()),
                };
                by_file.entry(file).or_default().push(Diagnostic {
                    range,
                    severity: Some(DiagnosticSeverity::ERROR),
                    source: Some("weft".into()),
                    message: e.msg.clone(),
                    ..Default::default()
                });
            }
        }
        for (file, diags) in by_file {
            // the edited file always gets a (possibly empty) list; others only
            // when they have errors or had some before
            let had = self.flagged.remove(&file);
            if diags.is_empty() && !had && file != path {
                continue;
            }
            if !diags.is_empty() {
                self.flagged.insert(file.clone());
            }
            let Ok(uri) = Url::from_file_path(&file) else { continue };
            let params = PublishDiagnosticsParams { uri, diagnostics: diags, version: None };
            self.conn.sender.send(Notification::new(PublishDiagnostics::METHOD.into(), params).into())?;
        }
        Ok(())
    }

    fn text(&self, f: &Path) -> String {
        self.docs.get(f).cloned().unwrap_or_else(|| std::fs::read_to_string(f).unwrap_or_default())
    }
}

/// "Lib:Name" of every footprint: stock libraries and the project's fp-lib-table.
fn footprint_index(uri: &Url) -> Vec<String> {
    let mut libs = crate::home::stock_footprint_libs();
    if let Some(p) = path_of(uri).and_then(|p| p.parent().and_then(|d| Project::find_from(d.to_path_buf()).ok())) {
        libs.extend(p.fp_libs());
    }
    let mut v = Vec::new();
    for (nick, dir) in libs {
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().is_some_and(|x| x == "kicad_mod") {
                    if let Some(s) = p.file_stem() {
                        v.push(format!("{nick}:{}", s.to_string_lossy()));
                    }
                }
            }
        }
    }
    v.sort();
    v
}

/// LSP column (UTF-16 units) -> character index.
fn char_col(line: &str, utf16: u32) -> usize {
    let mut n = 0u32;
    for (i, c) in line.chars().enumerate() {
        if n >= utf16 {
            return i;
        }
        n += c.len_utf16() as u32;
    }
    line.chars().count()
}

/// Character index -> LSP column (UTF-16 units).
fn utf16_col(line: &str, chars: usize) -> u32 {
    line.chars().take(chars).map(|c| c.len_utf16() as u32).sum()
}

/// The LSP range of the token at (line, col), 1-based with col in characters.
/// LSP columns count UTF-16 units.
fn range_at(text: &str, line: usize, col: usize) -> Range {
    let l = line.saturating_sub(1);
    let src = text.lines().nth(l).unwrap_or("");
    let chars: Vec<char> = src.chars().collect();
    let start = (col.saturating_sub(1)).min(chars.len());
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let mut end = start;
    if chars.get(start).is_some_and(|&c| word(c)) {
        while chars.get(end).is_some_and(|&c| word(c)) {
            end += 1;
        }
    } else if start < chars.len() {
        end = start + 1;
    }
    let u16 = |n: usize| chars[..n].iter().map(|c| c.len_utf16()).sum::<usize>() as u32;
    Range { start: Position::new(l as u32, u16(start)), end: Position::new(l as u32, u16(end)) }
}
