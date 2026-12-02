//! `weft lsp`: the language server, over stdio.
//!
//! Diagnostics: on every change, the open buffers are checked like `weft
//! check` would on disk (unsaved text included). A file reached from its
//! project's main source is checked through the whole project, so errors that
//! depend on how it is used show up too; any other file is checked on its own.
//! Nothing is written (no bom.csv, no weft.lock).

use crate::compile::{self, Options};
use crate::manifest::Project;
use crate::parse::Error;
use lsp_server::{Connection, Message, Notification};
use lsp_types::notification::{
    DidChangeTextDocument, DidCloseTextDocument, DidOpenTextDocument, DidSaveTextDocument, Notification as _,
    PublishDiagnostics,
};
use lsp_types::{
    Diagnostic, DiagnosticSeverity, InitializeParams, Position, PublishDiagnosticsParams, Range, ServerCapabilities,
    TextDocumentSyncCapability, TextDocumentSyncKind, Url,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

struct Server {
    conn: Connection,
    /// Open documents: canonical path -> text.
    docs: HashMap<PathBuf, String>,
    /// Files that currently have diagnostics, to clear them when fixed.
    flagged: BTreeSet<PathBuf>,
}

pub fn run() -> Result<(), Error> {
    let err = |e: &dyn std::fmt::Display| Error::bare(format!("lsp: {e}"));
    let (conn, io) = Connection::stdio();
    let caps = ServerCapabilities {
        text_document_sync: Some(TextDocumentSyncCapability::Kind(TextDocumentSyncKind::FULL)),
        ..Default::default()
    };
    let params = conn.initialize(serde_json::to_value(caps).unwrap()).map_err(|e| err(&e))?;
    let _: InitializeParams = serde_json::from_value(params).map_err(|e| err(&e))?;
    let mut s = Server { conn, docs: HashMap::new(), flagged: BTreeSet::new() };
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
                    let resp = lsp_server::Response::new_err(
                        req.id,
                        lsp_server::ErrorCode::MethodNotFound as i32,
                        format!("not supported: {}", req.method),
                    );
                    self.conn.sender.send(resp.into())?;
                }
                Message::Notification(n) => self.notification(n)?,
                Message::Response(_) => {}
            }
        }
        Ok(())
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
