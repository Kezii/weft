//! `weft lsp`: the language server, over stdio.
//!
//! Diagnostics: on every change, the open buffers are checked like `weft
//! check` would on disk (unsaved text included). A file reached from its
//! project's main source is checked through the whole project, so errors that
//! depend on how it is used show up too; any other file is checked on its own.
//! Warnings (BOM, modules nothing uses: dead code) are shown too. Nothing is
//! written (no weft.lock).
//!
//! Code actions (a missing `use`, BOM entries for parts that lack a required
//! field): see `fixes.rs`; the diagnostics carry what to fix as `data`.
//!
//! Completion, hover, go to definition, signature help: see `ide.rs` and
//! `nav.rs`. References, highlights and rename work on the project's own
//! files (not on the standard library nor on converted KiCad libraries, which
//! are generated); a rename also updates weft.lock, so that the designators
//! stay. Inlay hints show the designators the next build assigns, after each
//! part call and after each entry of the BOM file.

use crate::compile::{self, Options};
use crate::diag::{Error, Fix, LineIndex, Loc};
use crate::fixes;
use crate::ide;
use crate::manifest::Project;
use crate::nav;
use crate::parse::parse_file;
use lsp_server::{Connection, Message, Notification, Request, Response};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument, LogMessage, Notification as _,
    PublishDiagnostics,
};
use lsp_types::request::{
    CodeActionRequest, Completion, DocumentHighlightRequest, DocumentSymbolRequest, GotoDefinition, HoverRequest, InlayHintRequest,
    PrepareRenameRequest, References, Rename, Request as _, SignatureHelpRequest, WorkspaceSymbolRequest,
};
use lsp_types::{
    CodeAction, CodeActionKind, CodeActionOrCommand, CodeActionParams, CodeActionProviderCapability, CodeActionResponse, CompletionItem,
    CompletionItemKind, CompletionList, CompletionOptions, CompletionParams, CompletionResponse, CompletionTextEdit, CreateFile,
    CreateFileOptions, Diagnostic, DiagnosticSeverity, DocumentChangeOperation, DocumentChanges, DocumentHighlight, DocumentHighlightKind,
    DocumentHighlightParams, DocumentSymbol, DocumentSymbolParams, DocumentSymbolResponse, Documentation, GotoDefinitionParams,
    GotoDefinitionResponse, Hover, HoverContents, HoverParams, HoverProviderCapability, InitializeParams, InlayHint, InlayHintKind,
    InlayHintLabel, InlayHintParams, InlayHintTooltip, Location, MarkupContent, MarkupKind, MessageType, OneOf,
    OptionalVersionedTextDocumentIdentifier, ParameterInformation, ParameterLabel, Position, PrepareRenameResponse,
    PublishDiagnosticsParams, Range, ReferenceParams, RenameOptions, RenameParams, ResourceOp, ServerCapabilities, SignatureHelp,
    SignatureHelpOptions, SignatureHelpParams, SignatureInformation, SymbolInformation, SymbolKind, TextDocumentEdit,
    TextDocumentPositionParams, TextDocumentSyncCapability, TextDocumentSyncKind, TextEdit, Url, WorkspaceEdit, WorkspaceSymbolParams,
    WorkspaceSymbolResponse,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

/// Compiled state for a single `generation`, reused by hover, definition,
/// inlay hints, member types, and workspace symbols without re-loading or
/// re-elaborating.
struct Snapshot {
    generation: u64,
    main: PathBuf,
    seen: Vec<PathBuf>,
    files: Vec<crate::elab::SourceFile>,
    designs: Option<Vec<crate::elab::Design>>,
    hints: HashMap<PathBuf, Vec<nav::Hint>>,
    member_hints: HashMap<PathBuf, Vec<nav::Hint>>,
}

#[derive(Clone)]
struct ProjectInfo {
    opts: Options,
    bom: Option<PathBuf>,
    main: Option<PathBuf>,
}

struct Server {
    conn: Connection,
    /// Open documents: canonical path -> text.
    docs: HashMap<PathBuf, String>,
    /// Files that currently have diagnostics, per diagnostic scope (project
    /// main or standalone file), so removing a `use` or closing a file clears
    /// stale diagnostics.
    flagged: HashMap<PathBuf, BTreeSet<PathBuf>>,
    /// The last text of each file that loaded: completion falls back on it
    /// when the buffer does not parse.
    last_good: HashMap<PathBuf, String>,
    /// "Lib:Name" of every footprint, built on first use.
    footprints: Option<Vec<String>>,
    /// The workspace folder, for workspace symbols.
    root: Option<PathBuf>,
    /// Bumped on every change of a buffer: the snapshot and project cache
    /// below are valid for one generation.
    generation: u64,
    snapshot: Option<Snapshot>,
    projects: HashMap<PathBuf, ProjectInfo>,
    /// The BOM fixes of the last check (every group that lacks a required
    /// field), with the BOM file they belong to: for the action that adds
    /// them all.
    bom_fixes: (PathBuf, Vec<Fix>),
    /// Parsed generated files (converted libraries, std), shared by every
    /// check and request of this session.
    cache: compile::ParseCache,
}

/// A request that fails with a message for the user (rename refused, ...).
struct Failed(String);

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
        references_provider: Some(OneOf::Left(true)),
        document_highlight_provider: Some(OneOf::Left(true)),
        rename_provider: Some(OneOf::Right(RenameOptions { prepare_provider: Some(true), work_done_progress_options: Default::default() })),
        signature_help_provider: Some(SignatureHelpOptions {
            trigger_characters: Some(vec!["(".into(), ",".into()]),
            retrigger_characters: None,
            work_done_progress_options: Default::default(),
        }),
        document_symbol_provider: Some(OneOf::Left(true)),
        workspace_symbol_provider: Some(OneOf::Left(true)),
        inlay_hint_provider: Some(OneOf::Left(true)),
        code_action_provider: Some(CodeActionProviderCapability::Simple(true)),
        ..Default::default()
    };
    let params = conn.initialize(serde_json::to_value(caps).unwrap()).map_err(|e| err(&e))?;
    let init: InitializeParams = serde_json::from_value(params).map_err(|e| err(&e))?;
    #[allow(deprecated)]
    let root = init.workspace_folders.and_then(|f| f.into_iter().next().map(|f| f.uri)).or(init.root_uri).and_then(|u| path_of(&u));
    let mut s = Server {
        conn,
        docs: HashMap::new(),
        flagged: HashMap::new(),
        last_good: HashMap::new(),
        footprints: None,
        root,
        generation: 0,
        snapshot: None,
        projects: HashMap::new(),
        bom_fixes: (PathBuf::new(), Vec::new()),
        cache: Default::default(),
    };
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
        fn call<P: serde::de::DeserializeOwned, R: serde::Serialize>(
            params: serde_json::Value,
            f: impl FnOnce(P) -> Result<R, Failed>,
        ) -> Result<Result<serde_json::Value, Failed>, serde_json::Error> {
            let p: P = serde_json::from_value(params)?;
            Ok(f(p).map(|r| serde_json::to_value(r).unwrap()))
        }
        let params = req.params;
        let result = match req.method.as_str() {
            Completion::METHOD => call(params, |p| Ok(self.completion(p))),
            GotoDefinition::METHOD => call(params, |p| Ok(self.definition(p))),
            HoverRequest::METHOD => call(params, |p| Ok(self.hover(p))),
            References::METHOD => call(params, |p| Ok(self.references(p))),
            DocumentHighlightRequest::METHOD => call(params, |p| Ok(self.highlight(p))),
            PrepareRenameRequest::METHOD => call(params, |p| self.prepare_rename(p)),
            Rename::METHOD => call(params, |p| self.rename(p)),
            SignatureHelpRequest::METHOD => call(params, |p| Ok(self.signature(p))),
            DocumentSymbolRequest::METHOD => call(params, |p| Ok(self.document_symbols(p))),
            WorkspaceSymbolRequest::METHOD => call(params, |p| Ok(self.workspace_symbols(p))),
            InlayHintRequest::METHOD => call(params, |p| Ok(self.inlay_hints(p))),
            CodeActionRequest::METHOD => call(params, |p| Ok(self.code_actions(p))),
            m => {
                return Response::new_err(id, lsp_server::ErrorCode::MethodNotFound as i32, format!("not supported: {m}"));
            }
        };
        match result {
            Ok(Ok(v)) => Response::new_ok(id, v),
            Ok(Err(Failed(m))) => Response::new_err(id, lsp_server::ErrorCode::RequestFailed as i32, m),
            Err(e) => Response::new_err(id, lsp_server::ErrorCode::InvalidParams as i32, e.to_string()),
        }
    }

    /// Options for compiling `path` as the language server does (unsaved
    /// buffers; lock and BOM read, never written), and its project's main
    /// source. Cached per directory for the current generation.
    fn project(&mut self, path: &Path) -> (Options, Option<PathBuf>, Option<PathBuf>) {
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        if let Some(info) = self.projects.get(&dir) {
            return (info.opts.clone(), info.bom.clone(), info.main.clone());
        }
        let mut opts = Options { overlay: self.docs.clone(), cache: self.cache.clone(), ..Default::default() };
        let info = match path.parent().and_then(|d| Project::find_from(d.to_path_buf()).ok()) {
            None => ProjectInfo { opts, bom: None, main: None },
            Some(p) => {
                opts.libs = p.libs().unwrap_or_default();
                opts.ref_base = p.m.package.ref_base;
                opts.voltage_derating = p.m.erc.voltage_derating;
                opts.layout_hints = p.m.erc.layout_hints;
                let bom = p.bom();
                opts.bom = Some(bom.clone());
                let lock = p.path("weft.lock");
                opts.lock = Some(crate::lock::Config { path: lock.canonicalize().unwrap_or(lock), write: false });
                // the modules [sheets] writes are entry points too: what no entry
                // point reaches is dead code
                let mut sheets: Vec<String> = p.m.sheets.keys().cloned().collect();
                sheets.sort();
                let mut tops = Vec::new();
                if p.builds_top() {
                    tops.push(None);
                }
                for m in &sheets {
                    tops.push(Some(m.clone()));
                }
                opts.tops = tops;
                opts.entries = Some(sheets);
                let main = p.path(&p.m.package.source);
                let main = main.canonicalize().unwrap_or(main);
                ProjectInfo { opts, bom: Some(bom.path), main: Some(main) }
            }
        };
        let out = (info.opts.clone(), info.bom.clone(), info.main.clone());
        self.projects.insert(dir, info);
        out
    }

    /// Context for ide.rs at a position: (ctx parts) or None if the file is unknown.
    fn ide_ctx<R>(&mut self, uri: &Url, pos: Position, f: impl FnOnce(&ide::Ctx) -> R) -> Option<R> {
        let path = path_of(uri)?;
        let text = self.text(&path);
        let line = pos.line as usize;
        let col = char_col(text.lines().nth(line).unwrap_or(""), pos.character);
        let (opts, _, main) = self.project(&path);
        let snap = self.snapshot.as_ref().filter(|s| s.generation == self.generation && s.seen.iter().any(|p| p == &path));
        let loaded = snap.map(|s| s.files.as_slice());
        let designs = snap.and_then(|s| s.designs.as_deref());
        let ctx = ide::Ctx {
            path: &path,
            text: &text,
            line,
            col,
            opts: &opts,
            last_good: self.last_good.get(&path).map(String::as_str),
            main,
            loaded,
            designs,
        };
        Some(f(&ctx))
    }

    fn completion(&mut self, p: CompletionParams) -> Option<CompletionResponse> {
        let pos = p.text_document_position.position;
        let uri = p.text_document_position.text_document.uri;
        let text = path_of(&uri).map(|p| self.text(&p)).unwrap_or_default();
        let line_text = text.lines().nth(pos.line as usize).unwrap_or("").to_string();
        let cached_fps = self.footprints.clone();
        let built = std::cell::RefCell::new(None);
        let c = self.ide_ctx(&uri, pos, |ctx| {
            ide::complete(ctx, &|| {
                if let Some(fps) = &cached_fps {
                    return fps.clone();
                }
                built.borrow_mut().get_or_insert_with(|| footprint_index(&uri)).clone()
            })
        })?;
        if let Some(fps) = built.into_inner() {
            self.footprints = Some(fps);
        }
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

    fn location(&self, s: &nav::Span) -> Option<Location> {
        let text = self.text(&s.path);
        let line = text.lines().nth(s.line).unwrap_or("");
        let range =
            Range { start: Position::new(s.line as u32, utf16_col(line, s.s)), end: Position::new(s.line as u32, utf16_col(line, s.e)) };
        Some(Location { uri: Url::from_file_path(&s.path).ok()?, range })
    }

    fn references(&mut self, p: ReferenceParams) -> Option<Vec<Location>> {
        let pos = p.text_document_position.position;
        let uri = p.text_document_position.text_document.uri;
        let include = p.context.include_declaration;
        let r = self.ide_ctx(&uri, pos, |ctx| nav::references(ctx, include))??;
        Some(r.spans.iter().filter_map(|s| self.location(s)).collect())
    }

    fn highlight(&mut self, p: DocumentHighlightParams) -> Option<Vec<DocumentHighlight>> {
        let pos = p.text_document_position_params.position;
        let uri = p.text_document_position_params.text_document.uri;
        let path = path_of(&uri)?;
        let r = self.ide_ctx(&uri, pos, |ctx| nav::references(ctx, true))??;
        let v = r
            .spans
            .iter()
            .filter(|s| s.path == path)
            .filter_map(|s| self.location(s))
            .map(|l| DocumentHighlight { range: l.range, kind: Some(DocumentHighlightKind::TEXT) })
            .collect();
        Some(v)
    }

    fn prepare_rename(&mut self, p: TextDocumentPositionParams) -> Result<Option<PrepareRenameResponse>, Failed> {
        let r = self.ide_ctx(&p.text_document.uri, p.position, nav::prepare_rename);
        match r {
            None => Ok(None),
            Some(Err(m)) => Err(Failed(m)),
            Some(Ok(s)) => Ok(self.location(&s).map(|l| PrepareRenameResponse::Range(l.range))),
        }
    }

    fn rename(&mut self, p: RenameParams) -> Result<Option<WorkspaceEdit>, Failed> {
        let pos = p.text_document_position.position;
        let uri = p.text_document_position.text_document.uri;
        let edits = match self.ide_ctx(&uri, pos, |ctx| nav::rename(ctx, &p.new_name)) {
            None => return Ok(None),
            Some(Err(m)) => return Err(Failed(m)),
            Some(Ok(e)) => e,
        };
        let mut changes: HashMap<Url, Vec<TextEdit>> = HashMap::new();
        for (path, e) in edits {
            let Ok(uri) = Url::from_file_path(&path) else { continue };
            let v = match e {
                nav::FileEdit::Spans(spans, new) => {
                    spans.iter().filter_map(|s| self.location(s)).map(|l| TextEdit { range: l.range, new_text: new.clone() }).collect()
                }
                nav::FileEdit::Whole(text) => {
                    let old = self.text(&path);
                    let last = old.split('\n').count().saturating_sub(1);
                    let end = Position::new(last as u32, utf16_col(old.split('\n').next_back().unwrap_or(""), usize::MAX));
                    vec![TextEdit { range: Range { start: Position::new(0, 0), end }, new_text: text }]
                }
            };
            changes.insert(uri, v);
        }
        Ok(Some(WorkspaceEdit { changes: Some(changes), ..Default::default() }))
    }

    fn signature(&mut self, p: SignatureHelpParams) -> Option<SignatureHelp> {
        let pos = p.text_document_position_params.position;
        let uri = p.text_document_position_params.text_document.uri;
        let s = self.ide_ctx(&uri, pos, nav::signature)??;
        let params = s
            .params
            .iter()
            .map(|&(a, b)| ParameterInformation {
                label: ParameterLabel::LabelOffsets([utf16_col(&s.label, a), utf16_col(&s.label, b)]),
                documentation: None,
            })
            .collect();
        let active = s.active.map(|a| a as u32);
        let info = SignatureInformation {
            label: s.label,
            documentation: s.doc.map(|d| Documentation::MarkupContent(MarkupContent { kind: MarkupKind::Markdown, value: d })),
            parameters: Some(params),
            active_parameter: active,
        };
        Some(SignatureHelp { signatures: vec![info], active_signature: Some(0), active_parameter: active })
    }

    fn document_symbols(&mut self, p: DocumentSymbolParams) -> Option<DocumentSymbolResponse> {
        let path = path_of(&p.text_document.uri)?;
        let text = self.text(&path);
        let lines: Vec<&str> = text.lines().collect();
        #[allow(deprecated)]
        fn convert(s: nav::Symbol, lines: &[&str]) -> DocumentSymbol {
            let line = |l: usize| lines.get(l).copied().unwrap_or("");
            let sel = Range {
                start: Position::new(s.line as u32, utf16_col(line(s.line), s.s)),
                end: Position::new(s.line as u32, utf16_col(line(s.line), s.e)),
            };
            let range =
                Range { start: Position::new(s.first as u32, 0), end: Position::new(s.last as u32, utf16_col(line(s.last), usize::MAX)) };
            DocumentSymbol {
                name: s.name,
                detail: s.detail,
                kind: symbol_kind(s.kind),
                tags: None,
                deprecated: None,
                range: Range { start: range.start.min(sel.start), end: range.end.max(sel.end) },
                selection_range: sel,
                children: Some(s.children.into_iter().map(|c| convert(c, lines)).collect()),
            }
        }
        let v = nav::document_symbols(&path, &text).into_iter().map(|s| convert(s, &lines)).collect();
        Some(DocumentSymbolResponse::Nested(v))
    }

    fn workspace_symbols(&mut self, p: WorkspaceSymbolParams) -> Option<WorkspaceSymbolResponse> {
        // the projects of the workspace folder and of the open files
        let mut mains: Vec<(Options, PathBuf)> = Vec::new();
        let mut files: Vec<PathBuf> = self.root.iter().map(|r| r.join("Weft.toml")).collect();
        let mut open: Vec<PathBuf> = self.docs.keys().cloned().collect();
        open.sort();
        files.extend(open);
        for f in files {
            if let (opts, _, Some(m)) = self.project(&f)
                && !mains.iter().any(|(_, x)| *x == m)
            {
                mains.push((opts, m));
            }
        }
        let mut found: Vec<nav::WsSymbol> = Vec::new();
        let mut seen_places: std::collections::HashSet<(PathBuf, usize, usize)> = std::collections::HashSet::new();
        for (opts, main) in &mains {
            let syms = match &self.snapshot {
                Some(s) if s.generation == self.generation && s.main == *main && !s.files.is_empty() => {
                    nav::workspace_symbols_from(&s.files, &p.query)
                }
                _ => nav::workspace_symbols(main, opts, &p.query),
            };
            for s in syms {
                if seen_places.insert((s.place.path.clone(), s.place.line, s.place.col)) {
                    found.push(s);
                }
            }
        }
        // the projects' own items first, then the libraries
        found.sort_by_key(|s| nav::generated(&s.place.path));
        let mut texts: HashMap<PathBuf, (String, LineIndex)> = HashMap::new();
        let v = found
            .into_iter()
            .filter_map(|s| {
                // Generated KiCad libraries are strictly ASCII (`part Name ...`);
                // avoid reading multi-MB library files from disk just for utf16_col.
                let col_u16 = if nav::generated(&s.place.path) {
                    s.place.col as u32
                } else {
                    let (text, idx) = texts.entry(s.place.path.clone()).or_insert_with(|| {
                        let t = self.text(&s.place.path);
                        let i = LineIndex::new(&t);
                        (t, i)
                    });
                    utf16_col(idx.line_slice(text, s.place.line), s.place.col)
                };
                let at = Position::new(s.place.line as u32, col_u16);
                let end = Position::new(at.line, at.character + s.name.encode_utf16().count() as u32);
                #[allow(deprecated)]
                Some(SymbolInformation {
                    name: s.name,
                    kind: symbol_kind(s.kind),
                    tags: None,
                    deprecated: None,
                    location: Location { uri: Url::from_file_path(&s.place.path).ok()?, range: Range { start: at, end } },
                    container_name: Some(s.container),
                })
            })
            .collect();
        Some(WorkspaceSymbolResponse::Flat(v))
    }

    fn inlay_hints(&mut self, p: InlayHintParams) -> Option<Vec<InlayHint>> {
        let path = path_of(&p.text_document.uri)?;
        let (opts, _, main) = self.project(&path);
        let main = main.filter(|m| self.reaches(m, &path, &opts)).unwrap_or_else(|| path.clone());
        let snap_hit = matches!(&self.snapshot, Some(s) if s.generation == self.generation && s.main == main);
        let mut fallback_refs = None;
        if snap_hit {
            let s = self.snapshot.as_ref().unwrap();
            if s.designs.is_none() && opts.tops.len() > 1 {
                fallback_refs = Some(nav::designators(&main, &opts).remove(&path).unwrap_or_default());
            }
        } else {
            let h = nav::designators(&main, &opts);
            self.snapshot = Some(Snapshot {
                generation: self.generation,
                main: main.clone(),
                seen: vec![path.clone()],
                files: Vec::new(),
                designs: None,
                hints: h,
                member_hints: HashMap::new(),
            });
        }
        let has_types =
            self.snapshot.as_ref().is_some_and(|s| s.generation == self.generation && s.main == main && s.member_hints.contains_key(&path));
        if !has_types {
            let t = self.ide_ctx(&p.text_document.uri, Position::new(u32::MAX, 0), nav::member_types).unwrap_or_default();
            if let Some(s) = self.snapshot.as_mut().filter(|s| s.generation == self.generation && s.main == main) {
                s.member_hints.insert(path.clone(), t);
            }
        }
        let text = self.text(&path);
        let idx = LineIndex::new(&text);
        let s = self.snapshot.as_ref();
        let refs = match &fallback_refs {
            Some(v) => v.as_slice(),
            None => s.and_then(|s| s.hints.get(&path)).map(Vec::as_slice).unwrap_or(&[]),
        };
        let types = s.and_then(|s| s.member_hints.get(&path)).map(Vec::as_slice).unwrap_or(&[]);
        let v = refs
            .iter()
            .chain(types)
            .filter(|h| h.line as u32 >= p.range.start.line && h.line as u32 <= p.range.end.line)
            .map(|h| InlayHint {
                position: Position::new(h.line as u32, utf16_col(idx.line_slice(&text, h.line), h.col)),
                label: InlayHintLabel::String(h.label.clone()),
                kind: h.is_type.then_some(InlayHintKind::TYPE),
                text_edits: None,
                tooltip: h.tooltip.clone().map(InlayHintTooltip::String),
                padding_left: Some(!h.is_type),
                padding_right: Some(false),
                data: None,
            })
            .collect();
        Some(v)
    }

    /// Quick fixes for the diagnostics of the request, from the data they
    /// carry: a `use` for a name that is not defined, entries in the BOM file
    /// for parts that lack a required field.
    fn code_actions(&mut self, p: CodeActionParams) -> Option<CodeActionResponse> {
        let uri = p.text_document.uri;
        let path = path_of(&uri)?;
        let (opts, bom, main) = self.project(&path);
        let root = main.as_ref().map_or(path.clone(), |m| m.clone()).parent()?.to_path_buf();
        let bom = bom.map(|b| b.canonicalize().unwrap_or(b));
        let mut except: Vec<PathBuf> = vec![path.clone()];
        except.extend(bom.clone());
        let except: Vec<&Path> = except.iter().map(PathBuf::as_path).collect();
        let text = self.text(&path);
        let mut out: Vec<CodeActionOrCommand> = Vec::new();
        let mut bom_here: Vec<(Diagnostic, Fix)> = Vec::new();
        let action = |title: String, d: Option<&Diagnostic>, edit: WorkspaceEdit| {
            CodeActionOrCommand::CodeAction(CodeAction {
                title,
                kind: Some(CodeActionKind::QUICKFIX),
                diagnostics: d.map(|d| vec![d.clone()]),
                edit: Some(edit),
                ..Default::default()
            })
        };
        for d in &p.context.diagnostics {
            let Some(fix) = d.data.clone().and_then(|v| serde_json::from_value::<Fix>(v).ok()) else { continue };
            let (mods, item) = match &fix {
                Fix::Use { name } => (fixes::defining(&root, &except, &opts, name), Some(name.as_str())),
                Fix::Namespace { name } => (fixes::named(&root, &except, &opts, name), None),
                Fix::BomEntry { .. } => {
                    bom_here.push((d.clone(), fix.clone()));
                    continue;
                }
            };
            for m in mods {
                let ins = fixes::add_use(&text, &path, &m, item);
                let title = match item {
                    Some(i) => format!("Import `{i}` from `{}`", m.join("::")),
                    None => format!("Add `{}`", fixes::use_line(&m, None)),
                };
                let edit =
                    WorkspaceEdit { changes: Some(HashMap::from([(uri.clone(), vec![self.insert(&text, &ins)])])), ..Default::default() };
                out.push(action(title, Some(d), edit));
            }
        }
        if let Some(bom) = bom.filter(|_| !bom_here.is_empty()) {
            let exists = bom.exists() || self.docs.contains_key(&bom);
            let one = |title: String, d: Option<&Diagnostic>, fixes: &[Fix], this: &Self| {
                let bom_text = if exists { this.text(&bom) } else { String::new() };
                let edits: Vec<TextEdit> = fixes::bom_edits(&bom_text, &bom, fixes).iter().map(|i| this.insert(&bom_text, i)).collect();
                let uri = Url::from_file_path(&bom).ok()?;
                let edit = if exists {
                    WorkspaceEdit { changes: Some(HashMap::from([(uri, edits)])), ..Default::default() }
                } else {
                    let create = CreateFile {
                        uri: uri.clone(),
                        options: Some(CreateFileOptions { overwrite: Some(false), ignore_if_exists: Some(true) }),
                        annotation_id: None,
                    };
                    let fill = TextDocumentEdit {
                        text_document: OptionalVersionedTextDocumentIdentifier { uri, version: None },
                        edits: edits.into_iter().map(OneOf::Left).collect(),
                    };
                    WorkspaceEdit {
                        document_changes: Some(DocumentChanges::Operations(vec![
                            DocumentChangeOperation::Op(ResourceOp::Create(create)),
                            DocumentChangeOperation::Edit(fill),
                        ])),
                        ..Default::default()
                    }
                };
                Some(action(title, d, edit))
            };
            for (d, fix) in &bom_here {
                let Fix::BomEntry { part, value, .. } = fix else { continue };
                let name = value.as_ref().map_or(part.clone(), |v| format!("{part}({v})"));
                let file = bom.file_name().map_or("bom.weft".into(), |f| f.to_string_lossy().into_owned());
                out.extend(one(format!("Add `{name}` to {file}"), Some(d), std::slice::from_ref(fix), self));
            }
            let all = &self.bom_fixes;
            if all.0 == bom && all.1.len() > 1 {
                out.extend(one(
                    format!("Add the {} entries lacking required fields to the BOM file", all.1.len()),
                    None,
                    &all.1.clone(),
                    self,
                ));
            }
        }
        Some(out)
    }

    /// An insertion as an LSP edit, for the document `text`.
    fn insert(&self, text: &str, i: &fixes::Ins) -> TextEdit {
        let col = utf16_col(text.split('\n').nth(i.line).unwrap_or(""), i.col);
        let at = Position::new(i.line as u32, col);
        TextEdit { range: Range { start: at, end: at }, new_text: i.text.clone() }
    }

    /// Whether `main` loads `path` (so the file is checked through it).
    fn reaches(&self, main: &Path, path: &Path, opts: &Options) -> bool {
        if main == path {
            return true;
        }
        if let Some(s) = self.snapshot.as_ref().filter(|s| s.generation == self.generation && s.main == main && !s.files.is_empty()) {
            return s.seen.iter().any(|p| p == path);
        }
        compile::load(main, opts).is_ok_and(|files| {
            files.iter().any(|f| {
                let p = PathBuf::from(&f.path);
                p.canonicalize().unwrap_or(p) == path
            })
        })
    }

    fn notification(&mut self, n: Notification) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
        let mut mutated = false;
        let changed = match n.method.as_str() {
            DidOpenTextDocument::METHOD => {
                let Some(p) = self.params::<lsp_types::DidOpenTextDocumentParams>(&n) else { return Ok(()) };
                mutated = true;
                path_of(&p.text_document.uri).inspect(|path| {
                    self.docs.insert(path.clone(), p.text_document.text);
                })
            }
            DidChangeTextDocument::METHOD => {
                let Some(p) = self.params::<lsp_types::DidChangeTextDocumentParams>(&n) else { return Ok(()) };
                match (path_of(&p.text_document.uri), p.content_changes.into_iter().last()) {
                    (Some(path), Some(c)) => {
                        mutated = true;
                        self.docs.insert(path.clone(), c.text);
                        Some(path)
                    }
                    _ => None,
                }
            }
            DidSaveTextDocument::METHOD => {
                let Some(p) = self.params::<lsp_types::DidSaveTextDocumentParams>(&n) else { return Ok(()) };
                mutated = true;
                path_of(&p.text_document.uri).inspect(|path| {
                    if let Some(t) = p.text {
                        self.docs.insert(path.clone(), t);
                    }
                })
            }
            DidCloseTextDocument::METHOD => {
                let Some(p) = self.params::<lsp_types::DidCloseTextDocumentParams>(&n) else { return Ok(()) };
                if let Some(path) = path_of(&p.text_document.uri) {
                    mutated = true;
                    self.docs.remove(&path);
                    self.last_good.remove(&path);
                    if let Some(prev) = self.flagged.remove(&path) {
                        for f in prev {
                            let Ok(uri) = Url::from_file_path(&f) else { continue };
                            let params = PublishDiagnosticsParams { uri, diagnostics: Vec::new(), version: None };
                            self.conn.sender.send(Notification::new(PublishDiagnostics::METHOD.into(), params).into())?;
                        }
                    }
                }
                None
            }
            _ => None,
        };
        if mutated {
            self.generation += 1;
            self.projects.clear();
            self.snapshot = None;
        }
        if let Some(path) = changed {
            self.diagnose(&path)?;
        }
        Ok(())
    }

    /// The parameters of a notification, or None when they do not parse: a
    /// malformed notification from a buggy client is reported and dropped, so
    /// that it does not end the server with every open file without
    /// diagnostics.
    fn params<P: serde::de::DeserializeOwned>(&mut self, n: &Notification) -> Option<P> {
        match serde_json::from_value(n.params.clone()) {
            Ok(p) => Some(p),
            Err(e) => {
                let msg = format!("lsp: bad `{}` notification: {e}", n.method);
                eprintln!("{msg}");
                let report = lsp_types::LogMessageParams { typ: MessageType::LOG, message: msg };
                let _ = self.conn.sender.send(Notification::new(LogMessage::METHOD.into(), report).into());
                None
            }
        }
    }

    /// Checks `path` (through its project when it is part of it) and publishes
    /// the diagnostics of every file involved.
    fn diagnose(&mut self, path: &Path) -> Result<(), Box<dyn std::error::Error + Sync + Send>> {
        let (opts, bom, main) = self.project(path);
        let mut result = None;
        if let Some(main) = &main {
            let (seen, files, r) = compile::check_all_designs(main, &opts);
            if seen.iter().any(|s| s == path) {
                result = Some((main.clone(), seen, files, r));
            }
        }
        let (scope_key, seen, files, r) = result.unwrap_or_else(|| {
            let mut single = opts.clone();
            single.tops = vec![None];
            let (seen, files, r) = compile::check_all_designs(path, &single);
            (path.to_path_buf(), seen, files, r)
        });
        // remember the text if it parses, for completion while it does not
        // (skip the extra parse when `files` already loaded cleanly)
        if let Some(t) = self.docs.get(path)
            && ((!files.is_empty() && seen.iter().any(|s| s == path)) || parse_file(t, &path.display().to_string()).is_ok())
        {
            self.last_good.insert(path.to_path_buf(), t.clone());
        }

        // diagnostics per file (include any previously flagged files in this
        // scope so removing a `use` or deleting a file clears stale errors)
        let prev_flagged = self.flagged.remove(&scope_key).unwrap_or_default();
        let mut by_file: BTreeMap<PathBuf, Vec<Diagnostic>> = BTreeMap::new();
        for f in seen.iter().chain(&prev_flagged) {
            by_file.entry(f.clone()).or_default();
        }
        let (list, severity) = match r {
            Ok(designs) => {
                let warnings = compile::collect_warnings(&designs);
                let hints = nav::designators_from(&designs);
                self.snapshot = Some(Snapshot {
                    generation: self.generation,
                    main: scope_key.clone(),
                    seen: seen.clone(),
                    files,
                    designs: Some(designs),
                    hints,
                    member_hints: HashMap::new(),
                });
                (warnings, DiagnosticSeverity::WARNING)
            }
            Err(mut e) => {
                if !files.is_empty() {
                    self.snapshot = Some(Snapshot {
                        generation: self.generation,
                        main: scope_key.clone(),
                        seen: seen.clone(),
                        files,
                        designs: None,
                        hints: HashMap::new(),
                        member_hints: HashMap::new(),
                    });
                }
                let also = std::mem::take(&mut e.also);
                (std::iter::once(e).chain(also).collect(), DiagnosticSeverity::ERROR)
            }
        };
        self.bom_fixes = (
            bom.map(|b| b.canonicalize().unwrap_or(b)).unwrap_or_default(),
            list.iter().filter_map(|e| e.fix.as_deref().cloned()).filter(|f| matches!(f, Fix::BomEntry { .. })).collect(),
        );
        let mut texts: HashMap<PathBuf, (String, LineIndex)> = HashMap::new();
        for e in &list {
            let (file, range) = match &e.loc {
                Some(l) => {
                    let f = PathBuf::from(&*l.file);
                    let f = f.canonicalize().unwrap_or(f);
                    let (text, idx) = texts.entry(f.clone()).or_insert_with(|| {
                        let t = self.text(&f);
                        let i = LineIndex::new(&t);
                        (t, i)
                    });
                    (f, range_of(text, idx, l))
                }
                // no location: show it at the top of the file being edited
                None => (path.to_path_buf(), Range::default()),
            };
            by_file.entry(file).or_default().push(Diagnostic {
                range,
                severity: Some(severity),
                source: Some("weft".into()),
                message: e.msg.clone(),
                data: e.fix.as_ref().and_then(|f| serde_json::to_value(f).ok()),
                ..Default::default()
            });
        }
        let mut next_flagged = BTreeSet::new();
        for (file, diags) in by_file {
            // the edited file always gets a (possibly empty) list; others only
            // when they have errors or had some before
            let had = prev_flagged.contains(&file);
            if diags.is_empty() && !had && file != path {
                continue;
            }
            if !diags.is_empty() {
                next_flagged.insert(file.clone());
            }
            let Ok(uri) = Url::from_file_path(&file) else { continue };
            let params = PublishDiagnosticsParams { uri, diagnostics: diags, version: None };
            self.conn.sender.send(Notification::new(PublishDiagnostics::METHOD.into(), params).into())?;
        }
        if !next_flagged.is_empty() {
            self.flagged.insert(scope_key, next_flagged);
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
                if p.extension().is_some_and(|x| x == "kicad_mod")
                    && let Some(s) = p.file_stem()
                {
                    v.push(format!("{nick}:{}", s.to_string_lossy()));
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

/// The LSP range of `loc`: uses its exact byte span when present, falling back
/// to token-scanning at `(line, col)` only for synthetic locations.
fn range_of(text: &str, idx: &LineIndex, loc: &Loc) -> Range {
    if !loc.span.is_empty() {
        let (sl, sc) = idx.line_utf16(text, loc.span.start);
        let (el, ec) = idx.line_utf16(text, loc.span.end);
        return Range { start: Position::new(sl, sc), end: Position::new(el, ec) };
    }
    range_at(text, loc.line, loc.col)
}

/// Fallback token range at (line, col), 1-based with col in characters.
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

fn symbol_kind(k: nav::SymKind) -> SymbolKind {
    match k {
        nav::SymKind::Part => SymbolKind::CLASS,
        nav::SymKind::Interface => SymbolKind::INTERFACE,
        nav::SymKind::Module => SymbolKind::FUNCTION,
        nav::SymKind::Port => SymbolKind::FIELD,
        nav::SymKind::Net => SymbolKind::VARIABLE,
        nav::SymKind::Component => SymbolKind::OBJECT,
        nav::SymKind::Instance => SymbolKind::MODULE,
        nav::SymKind::Signal => SymbolKind::FIELD,
        nav::SymKind::Iface => SymbolKind::INTERFACE,
    }
}

// ---------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{DidCloseTextDocumentParams, TextDocumentIdentifier};
    use serde_json::json;

    /// A server over an in-memory connection: the client end receives what the
    /// server reports, so the handlers can be exercised without I/O.
    fn server() -> (Server, Connection) {
        let (conn, client) = Connection::memory();
        let s = Server {
            conn,
            docs: HashMap::new(),
            flagged: HashMap::new(),
            last_good: HashMap::new(),
            footprints: None,
            root: None,
            generation: 0,
            snapshot: None,
            projects: HashMap::new(),
            bom_fixes: (PathBuf::new(), Vec::new()),
            cache: Default::default(),
        };
        (s, client)
    }

    #[test]
    fn malformed_notifications_are_reported_not_fatal() {
        let (mut s, client) = server();
        // one malformed notification of every kind the server handles: each is
        // dropped and reported, and the server goes on (it used to end the
        // process, taking the diagnostics of every open file with it)
        for method in
            [DidOpenTextDocument::METHOD, DidChangeTextDocument::METHOD, DidSaveTextDocument::METHOD, DidCloseTextDocument::METHOD]
        {
            let bad = Notification { method: method.into(), params: json!({ "textDocument": 42 }) };
            s.notification(bad).expect("a malformed notification must not fail the loop");
        }
        assert!(s.docs.is_empty(), "a malformed notification changes nothing");
        // every one was reported to the client as window/logMessage
        let reports: Vec<_> = client.receiver.try_iter().collect();
        assert_eq!(reports.len(), 4);
        for m in reports {
            let Message::Notification(n) = m else { panic!("not a notification: {m:?}") };
            assert_eq!(n.method, "window/logMessage");
            assert!(n.params["message"].as_str().is_some_and(|m| m.contains("notification")));
        }
        // and a well-formed one still goes through
        let closed = Notification::new(
            DidCloseTextDocument::METHOD.into(),
            DidCloseTextDocumentParams {
                text_document: TextDocumentIdentifier { uri: Url::parse("file:///weft-test-not-open.weft").unwrap() },
            },
        );
        s.notification(closed).expect("a well-formed notification still works");
        assert!(client.receiver.is_empty(), "a well-formed notification reports nothing");
    }
}
