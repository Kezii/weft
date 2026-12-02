//! Zed extension for weft: starts `weft lsp`.
//!
//! The binary is `lsp.weft.binary.path` from Zed's settings if set, otherwise
//! `weft` on the PATH.

use zed_extension_api::{self as zed, settings::LspSettings, LanguageServerId, Result, Worktree};

struct Weft;

impl zed::Extension for Weft {
    fn new() -> Self {
        Weft
    }

    fn language_server_command(&mut self, id: &LanguageServerId, worktree: &Worktree) -> Result<zed::Command> {
        let binary = LspSettings::for_worktree(id.as_ref(), worktree).ok().and_then(|s| s.binary);
        let command = binary
            .as_ref()
            .and_then(|b| b.path.clone())
            .or_else(|| worktree.which("weft"))
            .ok_or_else(|| {
                "weft not found: put it on the PATH or set lsp.weft.binary.path in Zed's settings".to_string()
            })?;
        let args = binary.and_then(|b| b.arguments).unwrap_or_else(|| vec!["lsp".into()]);
        Ok(zed::Command { command, args, env: worktree.shell_env() })
    }
}

zed::register_extension!(Weft);
