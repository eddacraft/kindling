//! Project-root resolution for the hooks and the CLI.
//!
//! The rule lives in [`kindling_client::resolve_project_root`], shared by every
//! Rust integration: `KINDLING_REPO_ROOT` when cwd is inside it, else
//! `git rev-parse --show-toplevel`, else the canonical (symlink-resolved) cwd,
//! or the lexical path when it cannot be resolved. See that function's module
//! docs for the details.
//!
//! The resolved root becomes `ClientConfig.project_root`, which the daemon
//! hashes to choose the per-project database, and the observation's
//! `scopeIds.repoId`. The plugin's memory commands
//! (`plugins/kindling-claude-code/scripts/lib/kindling.js`) mirror the rule so
//! they open the database the hooks write.

/// Resolve the project root for `cwd` with
/// [`kindling_client::resolve_project_root`].
pub fn project_root(cwd: &str) -> String {
    kindling_client::resolve_project_root(cwd)
}
