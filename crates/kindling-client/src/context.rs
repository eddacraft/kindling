//! Options for the daemon's context endpoints.
//!
//! [`Client::session_start_context_with`](crate::Client::session_start_context_with)
//! and [`Client::pre_compact_context_with`](crate::Client::pre_compact_context_with)
//! take these. Fields are private and set through builder methods, so options
//! can be added later without breaking callers.

use kindling_types::ScopeIds;

/// Options for `POST /v1/context/session-start`.
///
/// The default matches [`Client::session_start_context`](crate::Client::session_start_context)
/// with `None`: the daemon's default recent-observation cap, a scope of
/// `{ repoId: <this client's project root> }`, and no SessionStart `source`.
#[derive(Debug, Clone, Default)]
pub struct SessionStartContextOptions {
    max_results: Option<u32>,
    scope_ids: Option<ScopeIds>,
    source: Option<String>,
}

impl SessionStartContextOptions {
    /// Cap the recent-observation count (the daemon's default is 10).
    pub fn max_results(mut self, max_results: u32) -> Self {
        self.max_results = Some(max_results);
        self
    }

    /// Replace the default `{ repoId: <project root> }` scope.
    /// `ScopeIds::default()` reads the whole project database.
    pub fn scope_ids(mut self, scope_ids: ScopeIds) -> Self {
        self.scope_ids = Some(scope_ids);
        self
    }

    /// The Claude Code SessionStart `source` (`startup`, `resume`, `clear`,
    /// `compact`, `fork`). `compact` and `resume` add the latest session
    /// summary; other values, including unknown ones, change nothing.
    pub fn source(mut self, source: impl Into<String>) -> Self {
        self.source = Some(source.into());
        self
    }

    pub(crate) fn max_results_value(&self) -> Option<u32> {
        self.max_results
    }

    pub(crate) fn scope_ids_value(&self) -> Option<&ScopeIds> {
        self.scope_ids.as_ref()
    }

    pub(crate) fn source_value(&self) -> Option<&str> {
        self.source.as_deref()
    }
}

/// Options for `POST /v1/context/pre-compact`.
///
/// The default matches [`Client::pre_compact_context`](crate::Client::pre_compact_context):
/// a scope of `{ repoId: <this client's project root> }`.
#[derive(Debug, Clone, Default)]
pub struct PreCompactContextOptions {
    scope_ids: Option<ScopeIds>,
}

impl PreCompactContextOptions {
    /// Replace the default `{ repoId: <project root> }` scope.
    /// `ScopeIds::default()` reads the whole project database.
    pub fn scope_ids(mut self, scope_ids: ScopeIds) -> Self {
        self.scope_ids = Some(scope_ids);
        self
    }

    pub(crate) fn scope_ids_value(&self) -> Option<&ScopeIds> {
        self.scope_ids.as_ref()
    }
}
