# Retrieval Contract

## Overview

kindling retrieval is **deterministic**, **scoped**, and **explainable**. The same query with the same context always produces the same results. All results include provenance, explaining why they were returned.

Rust is canonical: retrieval is implemented in the `kindling-provider` crate (default provider id `"local-fts"`), exposed through `kindling-service` (embedded) and `kindling-client` (daemon). Domain types come from `kindling-types` (camelCase JSON; ts-rs bindings checked for drift in CI).

Retrieval combines three sources in a tiered structure:

1. **Pins** — User-marked important items (non-evictable)
2. **Current Summary** — Latest closed-capsule summary (non-evictable)
3. **Provider Candidates** — FTS-ranked observations and summaries (evictable)

## Core Interface

### Retrieve Function

```rust
pub struct RetrieveOptions {
    pub query: String,                  // Search query
    pub scope_ids: ScopeIds,            // Isolation dimensions (camelCase: scopeIds)
    pub token_budget: Option<usize>,    // DEPRECATED — see "Token Budget and Truncation"
    pub max_candidates: Option<usize>,  // Max candidates from provider (the bounded-result knob)
    pub include_redacted: Option<bool>, // Include redacted observations (default: false)
    pub query_mode: Option<QueryMode>,  // Literal (default) or Advanced; see "Query interpretation"
    pub exclude_session_ids: Vec<String>, // Sessions left out of tier 3 (default empty); see "Excluding sessions"
}

pub struct RetrieveResult {
    pub pins: Vec<PinResult>,            // Active pins
    pub current_summary: Option<Summary>, // Latest closed-capsule summary (if any)
    pub candidates: Vec<CandidateResult>, // Provider results
    pub provenance: RetrieveProvenance,   // Explains how results were generated
}

pub struct PinResult {
    pub pin: Pin,                 // The pin itself
    pub target: RetrievalEntity,  // The pinned Observation or Summary
}

pub struct CandidateResult {
    pub entity: RetrievalEntity,      // The matched Observation or Summary
    pub score: f64,                   // Relevance score (0.0..=1.0)
    pub match_context: Option<String>, // Snippet showing the match
}

pub struct RetrieveProvenance {
    pub query: String,                    // Original query
    pub scope_ids: ScopeIds,              // Applied scope filters
    pub total_candidates: usize,          // Total candidates before bounding
    pub returned_candidates: usize,       // Actual candidates returned
    pub truncated_due_to_token_budget: bool, // Legacy flag (see note below)
    pub provider_used: String,            // Provider id (e.g., "local-fts")
}
```

All fields serialize as camelCase (`scopeIds`, `currentSummary`, `matchContext`, `totalCandidates`, `truncatedDueToTokenBudget`, `providerUsed`, …).

### Example Usage

Embedded (`kindling-service`):

```rust
use kindling_service::KindlingService;

let svc = KindlingService::open("./.kindling/kindling.db")?;
let result = svc.retrieve(retrieve_options)?; // query, scopeIds { repoId, sessionId }, max_candidates
```

Daemon (`kindling-client`):

```rust
use kindling_client::Client;

let client = Client::new()?;
let result = client.retrieve(retrieve_options).await?; // client methods are async
```

The `RetrieveResult` (serialized JSON):

```jsonc
{
  "pins": [
    {
      "pin": { "id": "pin1", "targetType": "observation", "targetId": "obs1" /* … */ },
      "target": { "id": "obs1", "kind": "file_diff", "content": "…" },
    },
  ],
  "currentSummary": {
    "id": "sum1",
    "capsuleId": "cap1",
    "content": "Worked on fixing the authentication bug…",
    "confidence": 0.85,
  },
  "candidates": [
    {
      "entity": { "id": "obs2", "kind": "tool_call", "content": "…" },
      "score": 0.92,
      "matchContext": "…authentication bug…",
    },
    { "entity": { "id": "sum2", "content": "…auth flow…" }, "score": 0.78 },
  ],
  "provenance": {
    "query": "authentication bug",
    "scopeIds": { "repoId": "/repo", "sessionId": "s1" },
    "totalCandidates": 25,
    "returnedCandidates": 15,
    "truncatedDueToTokenBudget": false,
    "providerUsed": "local-fts",
  },
}
```

## Retrieval Tiering

Retrieval results are organized in a **three-tier structure**:

### Tier 1: Pins (Non-evictable)

**Source:** Store (`pins` table)

**Filtering:**

- Active pins only (`expiresAt` is null or `> now`)
- Scoped by `scopeIds` (filterable dimensions only)
- Excludes redacted targets (unless `include_redacted = true`)

**Ordering:** By `createdAt` (most recent first)

**Characteristics:**

- **Always included** (not bounded by `max_candidates`)
- **User-curated** (explicitly marked important)
- **Provenance:** Pin reason + creation timestamp

### Tier 2: Current Summary (Non-evictable)

**Source:** Store (`summaries` table)

**Filtering:**

- The latest closed-capsule summary in scope (if any)
- Scoped by `scopeIds`

**Characteristics:**

- **At most one**
- **Always included** (not bounded by `max_candidates`)
- **Context-aware** (reflects recent work in the session)
- **Provenance:** Capsule id + evidence refs + confidence

**Closing digest.** When a capsule closes with `generateSummary` and no
`summaryContent`, the stored summary is a deterministic digest of the
capsule's unredacted observations: files touched, failed commands, errors,
recent user prompts and subagent results, in that order, cleaned as at the
service boundary (secrets, URL credentials and command variable values
masked) and bounded to 4,000 characters. Its `evidenceRefs` list the observations it
quotes and its `confidence` is always `0.5`, which marks derived text. The
Claude Code `SessionEnd` hook requests one, so a Claude Code session's digest
becomes the next session's current summary. See
[architecture](architecture.md#capsule-lifecycle).

### Tier 3: Provider Candidates (Evictable)

**Source:** Provider (`local-fts` — FTS5 + recency scoring)

**Filtering:**

- FTS query match (over `observations_fts` and `summaries_fts`), with the query interpreted per [`queryMode`](#query-interpretation)
- Scoped by `scopeIds`
- Excludes redacted observations (unless `include_redacted = true`)
- Excludes entities already in pins or current summary (deduplication)
- Excludes observations and summaries from the sessions in `excludeSessionIds` (see [Excluding Sessions](#excluding-sessions))

**Ordering:** By relevance score (highest first); ties are broken as described under [Local FTS Provider](#local-fts-provider)

**Characteristics:**

- **Ranked by provider** (FTS relevance blended with recency)
- **Bounded** by `max_candidates`
- **Explainable scoring** (score + match context)
- **Provenance:** Query + provider id + score

## Provider Contract

The retrieval search logic is implemented by a provider. The default — and only stable — provider is `local-fts` in the `kindling-provider` crate (FTS5 + recency).

Conceptually a provider is a search function: given a query, scope filters, a
result bound, a set of ids to exclude (for deduplication), a redaction flag, and
an explicit `now` clock, it returns scored entities. In Rust this is expressed as
a trait implemented by the local provider.

```rust
// Conceptual — the provider trait as implemented by the local FTS provider.
pub trait RetrievalProvider {
    fn name(&self) -> &str; // e.g., "local-fts"

    fn search(&self, options: ProviderSearchOptions) -> Result<Vec<ProviderSearchResult>>;
}

pub struct ProviderSearchOptions {
    pub query: String,
    pub scope_ids: ScopeIds,        // filterable dimensions only
    pub max_results: Option<usize>,
    pub exclude_ids: Vec<String>,   // for deduplication
    pub include_redacted: bool,
    pub query_mode: QueryMode,      // Literal (default) or Advanced
    pub exclude_session_ids: Vec<String>, // sessions to leave out (default empty)
    pub retrieve_at: i64,           // explicit "now" (epoch ms) — recency + determinism
}

pub struct ProviderSearchResult {
    pub entity: RetrievalEntity,      // matched Observation or Summary
    pub score: f64,                   // 0.0..=1.0
    pub match_context: Option<String>,
}
```

> The provider trait is an internal extension point, not a published plugin API. Treat custom providers as a conceptual/future capability — see [Extension Points](#extension-points).

### Local FTS Provider

The default provider uses SQLite FTS5 (tokenizer `porter unicode61`) blended with recency.

**Scoring formula:**

```
score = (fts_relevance * 0.7) + (recency * 0.3)

where:
  fts_relevance = BM25 score from FTS5, min-max normalized to [0, 1]
                  across every match of both observations and summaries
                  that survives scope, redaction and exclude filtering
  recency       = MAX(0, 1 - (age_ms / max_age_ms))
  max_age_ms    = 30-day window
  age_ms        = retrieve_at - entity.ts
```

**Characteristics:**

- **FTS-based:** Uses `observations_fts` and `summaries_fts`
- **Recency-weighted:** Recent entities score higher (30-day window)
- **Exact below 1,000 recent matches:** Every filtered match is scored before
  the result bound is applied, so the provider returns the true top
  `max_candidates` by score. A result's score does not depend on the bound, and
  a smaller bound always returns a prefix of a larger one. Above the threshold,
  see [Recent window](#recent-window).
- **Totally ordered:** Equal scores are ordered observations before summaries,
  then by BM25 rank (most relevant first), then by entity `id`.
- **Deterministic:** Same query + scope + data + `retrieve_at` → same results
- **Fast:** Leverages SQLite FTS5 indexes. The cost of a search grows with the
  number of matching entities (all are scored); only the returned entities are
  read in full.

The provider takes an explicit `retrieve_at` (the `now` clock) so recency scoring is testable and reproducible; nothing reads the wall clock implicitly.

#### Recent window

Scoring every match is what makes a broad query over a large store expensive.
So when a query has many matches, the provider ranks only the recent ones:

- **When it applies.** Only when the observations with `ts` at or after
  `retrieve_at` minus 30 days (future-dated rows included) hold at least
  `max(1000, max_candidates)` matches that survive scope, redaction and
  exclude filtering.
- **What it ranks.** Observation candidates are then only those observations.
  BM25 min-max normalisation runs over them plus every matching summary.
  Summaries are never windowed.
- **What it changes.** An older observation can drop out even when its BM25
  relevance would have ranked it in the top `max_candidates`. Its recency
  weight is already 0 at that age.
- **What it doesn't change.** A query with fewer matches, or a thin window, is
  ranked exactly as above. Inside the window, results stay deterministic,
  totally ordered, and prefix-stable for any `max_candidates` up to 1,000.
- **Membership is defined by `ts`, not insertion order.** Imported,
  backfilled or clock-skewed rows are in the window exactly when their `ts` is.
- **Fallback to exact.** When a window's rows sit far out of insertion order,
  the provider may rank exactly instead. That costs speed but never drops a
  match the window would have ranked. So whether the window is used can also
  depend on the order rows were written, not only on `ts`; for one database,
  results are still deterministic.

On a 220k-observation store, the broadest query (a word in half the rows) goes
from 102 ms to 41 ms, and its top 10 and top 50 match the exact ranking. See
PERF-004 in [Engineering History](../ENGINEERING-HISTORY.md).

### Query interpretation

`queryMode` decides how the query string is turned into an FTS5 `MATCH`
expression. The provider does this in one place, so the CLI, the daemon and the
editor integrations all behave the same.

| Mode              | Wire value            | Behaviour                                                                                                                                |
| ----------------- | --------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| Literal (default) | `"literal"` or absent | Plain text. The query is split on whitespace, and each word is quoted, so every word must match and punctuation is never read as syntax. |
| Advanced          | `"advanced"`          | The query is passed to FTS5 unchanged: prefix (`auth*`), `OR`, `NOT`, `NEAR`, "quoted phrases" and column filters.                       |

**Literal mode:**

- Each word is matched as typed. `src/cache.rs` matches the token sequence
  `src cache rs`, and `kindling-server` matches `kindling server`. Neither is a
  syntax error.
- A double quote inside a word is escaped, so `say "hi"` is valid.
- `NOT`, `OR`, `AND` and `*` are searched for as words. `what NOT cached` needs
  all three words.
- A query with no words (empty or whitespace only) returns no candidates.
- A query that matches nothing returns no candidates, not an error.

**Advanced mode:**

- An empty or whitespace-only query returns no candidates.
- A malformed query (for example `AND OR`, an unterminated quote, or an unknown
  column filter) is an error: `ProviderError::InvalidQuery`, which the daemon
  returns as HTTP 400. It is never silently turned into an empty result.

**Limits of literal matching.** Matching runs on the `porter unicode61` tokens,
which drop punctuation. So `C++` also matches text containing just `C`, and
`cache.rs` matches both `src/cache.rs` and `tests/cache.rs`. Quoting removes
the parse errors but does not make punctuation significant. Exact identifier
lookup is tracked separately.

## Scoping

All retrieval queries are **scoped** to prevent cross-contamination.

### Scope Dimensions

```rust
pub struct ScopeIds {
    pub session_id: Option<String>, // FILTERABLE
    pub repo_id: Option<String>,    // FILTERABLE
    pub agent_id: Option<String>,   // FILTERABLE
    pub user_id: Option<String>,    // FILTERABLE
    pub task_id: Option<String>,    // NOT filterable — provenance/grouping only
}
```

On the wire `scopeIds` is a keyed JSON object, for example `{ "sessionId": "s1", "repoId": "/repo" }`. Any field may be omitted, and `{}` means unscoped. A JSON array (`[]` or `["s1"]`) is rejected: the v1 API returns a 4xx and the Rust types fail to deserialize.

`sessionId`, `repoId`, `agentId`, and `userId` are denormalized into real columns and are matched directly. **`taskId` has no column and is never used as a filter** — supplying it in `scopeIds` does not affect the result set (it is carried for provenance/grouping only).

### Scope Filtering

**Behavior:**

- **AND semantics:** All specified filterable dimensions must match
- **Partial matching:** Unspecified dimensions are ignored
- **Exact match:** No wildcards or prefixes
- **No `taskId` filtering:** Ignored even if present

**Examples (JSON):**

```jsonc
// Session-only scope → entities WHERE session_id = 's1'
{ "sessionId": "s1" }

// Repo-only scope → entities WHERE repo_id = '/repo'
{ "repoId": "/repo" }

// Session + repo → entities WHERE BOTH columns match
{ "sessionId": "s1", "repoId": "/repo" }

// taskId is ignored for filtering (carried for provenance only)
{ "repoId": "/repo", "taskId": "t1" }  // same result set as { "repoId": "/repo" }

// Global (unscoped) → all entities, no filtering
{ }
```

### Default Scoping

The daemon applies exactly the scope a request sends; `{}` reads the whole project database. Every project has its own database (see [`CONTEXT.md`](../CONTEXT.md)), so that is already isolated from other projects.

- **Claude Code hooks.** Session-start context (including the compact/resume summary section) sends `scopeIds: {}`: the whole project database, whatever `repoId` its rows carry. Hook captures store the project root as `repoId` and the raw working directory as `provenance.cwd`. Rows stored before that change carry the raw working directory as `repoId` and are still recalled.
- **`kindling search`.** Without `--repo` it reads the whole project database. `--repo <id>` filters on exactly that `repoId`, and `--session <id>` on that session.
- **`kindling-client`.** `session_start_context` and `pre_compact_context` send `{ "repoId": "<project root>" }`. `session_start_context_with` and `pre_compact_context_with` take another scope; `ScopeIds::default()` reads the whole project database.

A caller that keeps several repositories in one database narrows to one with `repoId`:

```jsonc
{ "sessionId": "<currentSessionId>", "repoId": "<currentRepoPath>" }
```

### Excluding Sessions

`excludeSessionIds` (Rust: `exclude_session_ids`, default empty) asks for
"everything except these sessions", for example the earlier sessions' context
in the middle of the current one. On the CLI it is
`kindling search --exclude-session <id>`, repeatable.

```jsonc
// Everything in the repo except what session "current" captured
{ "query": "parser error", "scopeIds": { "repoId": "/repo" }, "excludeSessionIds": ["current"] }
```

- **Tier 3 only.** The provider drops observations whose `session_id`, and
  summaries whose capsule's `session_id`, is in the list. Pins and the
  current summary ignore it: they are user-curated and non-evictable.
- **Rows without a session id are kept.** The filter is
  `(session_id IS NULL OR session_id NOT IN (…))`.
- **In the candidate SQL.** It filters the candidate scan, so ranking stays
  exact, `max_candidates` still returns a prefix of the full ranking, and the
  recent window never returns an excluded session. BM25 is normalised over
  the filtered set, so scores of the remaining rows can differ from an
  unexcluded search.
- **Absent or empty changes nothing.** The request then runs exactly the SQL
  it ran before the field existed, and `excludeSessionIds` is not serialised.
- It combines with `scopeIds` by AND: excluding the session that `sessionId`
  selects returns no candidates.
- Each id is one SQL parameter, so a list past SQLite's parameter limit fails
  the request. `provenance` does not echo the list.

## Token Budget and Truncation

> **`token_budget` is DEPRECATED.** Token-budget assembly is a **downstream-system responsibility**, not the retrieval engine's. The engine does not pack results to a token target. Prefer **`max_candidates`** to bound result size.

### Bounding behavior (current)

1. **Pins and Current Summary:** Always returned (non-evictable, not bounded)
2. **Candidates:** Bounded to `max_candidates` from the provider, ordered by score

The engine returns the top-scoring candidates up to `max_candidates`: the bound is
applied after scoring, so it never changes which entities score highest or what
their scores are. Pinned entities and the current summary are excluded before
scoring, so they do not take part in normalization. Deciding how
many of those to actually feed into a prompt — and any token accounting — is left
to the consumer (an adapter or a downstream context-assembly system), which can
apply whatever tokenizer it prefers (e.g., `tiktoken`).

### `truncatedDueToTokenBudget` in provenance

The field **still exists** in `RetrieveProvenance` for wire/back-compat stability, but it reflects the legacy token-budget path. With `max_candidates`-based bounding it is typically `false`. Consumers should rely on `totalCandidates` vs. `returnedCandidates` to detect that more candidates were available than were returned, rather than on this flag.

## Deduplication

Retrieval automatically deduplicates across tiers:

- **Pins vs. Candidates:** A pinned entity will not appear in candidates
- **Current Summary vs. Candidates:** The current summary will not appear in candidates

The engine collects the ids already present in pins and the current summary and passes them as `exclude_ids` to the provider:

```rust
// Conceptual
let mut exclude_ids: Vec<String> =
    result.pins.iter().map(|p| p.target.id().to_string()).collect();
if let Some(summary) = &result.current_summary {
    exclude_ids.push(summary.id.clone());
}

let candidates = provider.search(ProviderSearchOptions {
    query,
    scope_ids,
    max_results: max_candidates,
    exclude_ids,            // provider omits these
    include_redacted,
    retrieve_at,
})?;
```

## Redaction Handling

By default, **redacted observations are excluded** from retrieval.

**Behavior:**

- `redacted = true` observations are filtered out of all tiers
- Redaction is performed via `forget`: content is moved to a redacted state, the entity is removed from FTS, and provenance/references are preserved
- Set `include_redacted = true` to include them (content appears as `[redacted]`)

**Override (JSON options):**

```jsonc
{
  "query": "auth",
  "scopeIds": { "repoId": "/repo" },
  "includeRedacted": true,
}
```

**Use case:** Debugging or auditing (to confirm redacted content existed).

### Summaries of forgotten observations

A summary can restate the observations of its capsule, so `forget` also
redacts summaries (schema revision 10, [#365](https://github.com/eddacraft/kindling/issues/365)).
A summary is redacted when its capsule holds a redacted observation, whichever
comes first: the summary is redacted when the observation is forgotten, when
the summary is written for a capsule that already holds a forgotten
observation, and when a forgotten observation is linked into the capsule (an
import can do that). Database triggers do this, so writers that predate
revision 10 redact summaries too. Its content is overwritten with
`[redacted]` and it is removed from the summary FTS index. The public
`Summary` type and the wire format are unchanged; a summary carries no
redaction flag.

- **Current summary (tier 2):** a redacted summary is skipped and the tier
  falls back to the newest unredacted closed-capsule summary in scope. The
  exception is a pinned one: when the newest closed-capsule summary in scope
  is redacted and pinned, the tier is empty, as it is for any pinned current
  summary ([#351](https://github.com/eddacraft/kindling/issues/351)). The tier
  is also empty when the fallback summary is itself pinned.
- **Pins (tier 1):** a pin on a redacted summary resolves to nothing, so it
  is left out of the pins tier and of hook injection (session start,
  pre-compact), even with `include_redacted`.
- **Candidates (tier 3):** redacted summaries are never candidates, even with
  `include_redacted`. Redacted observations still follow `include_redacted`.
- **Latest summary** (pre-compact, resume and session-start context): a
  redacted summary is skipped in favour of the next newest one.
- **Raw accessors** (`get_summary_by_id`, `get_latest_summary_for_capsule`, and
  the service methods over them) still return a redacted summary, with
  `[redacted]` content.
- **Export and import:** redacted summaries are treated like redacted
  observations. Export leaves them out unless `include_redacted`, and then
  writes them with their `[redacted]` content. Import writes summaries
  unchanged, and the triggers redact any whose capsule holds a redacted
  observation once it is imported.

**Limits.** The rule follows capsule membership only. A summary of a
different capsule that restates the forgotten content (cross-capsule
restatement) is not redacted, and neither is an observation that repeats it.
Once a summary is redacted there is no way to restore it: forgetting is
one-way, as for observations. A database below revision 10 opened read-only
(so not migrated) has no redaction column; reads there apply the same rule at
query time, which is slower, and raw accessors return the original text.

## Provenance

All retrieval results include **provenance** explaining how they were generated.

### Provenance Structure

```rust
pub struct RetrieveProvenance {
    pub query: String,                       // Original query
    pub scope_ids: ScopeIds,                 // Applied scope filters
    pub total_candidates: usize,             // Total candidates before bounding
    pub returned_candidates: usize,          // Actual candidates returned
    pub truncated_due_to_token_budget: bool, // Legacy flag (see Token Budget section)
    pub provider_used: String,               // Provider id (e.g., "local-fts")
}
```

### Entity-Level Provenance

Each result type carries its own provenance:

- **Pins:** `pin.reason` + `pin.createdAt`
- **Summary:** `summary.evidenceRefs` + `summary.confidence` + `summary.capsuleId`
- **Observation:** `observation.provenance` + `observation.ts`

### Example Provenance

```jsonc
{
  "query": "authentication",
  "scopeIds": { "sessionId": "s1", "repoId": "/repo" },
  "totalCandidates": 25,
  "returnedCandidates": 10,
  "truncatedDueToTokenBudget": false,
  "providerUsed": "local-fts",
}
```

**Interpretation:**

- Query was "authentication"
- Scoped to session `s1` in repo `/repo`
- Provider found 25 candidates, returned 10 (bounded by `max_candidates`)
- Used the local FTS provider

## Determinism Guarantees

kindling retrieval is **deterministic** under these conditions:

1. **Same query** — Identical query string
2. **Same scope** — Identical `scopeIds` (filterable dimensions)
3. **Same data** — No new observations, capsules, summaries, or pins
4. **Same clock** — Same `retrieve_at` (the explicit `now`; pin expiry and recency depend on it)
5. **Same provider** — Same provider with the same configuration

**Violation examples:**

- Time-based pins expire → results change
- New observations added → FTS index updated → results change
- Provider scoring updated → results change

Because the provider takes an explicit `retrieve_at`, tests can pin the clock and assert byte-for-byte stable results.

## Performance Considerations

### Query Optimization

- **FTS indexes:** `observations_fts` and `summaries_fts` (tokenizer `porter unicode61`)
- **Scope indexes:** Indexes over the denormalized `session_id` / `repo_id` columns (e.g., `idx_obs_session_ts`, `idx_obs_repo_ts`)
- **Pin filtering:** `expires_at` is checked against `retrieve_at`

### Caching

kindling does **not cache retrieval results** by default (to preserve determinism). A consumer may cache only if the cache key includes all determinism inputs (query, scope, `retrieve_at`) and is invalidated on data changes.

### Latency Targets

- **FTS query:** < 50ms (typical dataset < 100k observations)
- **Pin lookup:** < 10ms
- **End-to-end retrieval:** < 100ms

## Extension Points

### Custom Providers (conceptual / future)

The `RetrievalProvider` trait is an internal seam, not a stable, published plugin API. A future custom provider (e.g., embeddings + vector search) would implement the same trait, returning scored entities for a query+scope:

```rust
// Conceptual sketch — NOT a stable API.
struct SemanticProvider;

impl RetrievalProvider for SemanticProvider {
    fn name(&self) -> &str { "custom-semantic" }

    fn search(&self, options: ProviderSearchOptions) -> Result<Vec<ProviderSearchResult>> {
        // embeddings + vector search, then return scored results
        todo!()
    }
}
```

**Requirements for any provider:**

- Must return scores in `[0.0, 1.0]`
- Must respect scope filters (filterable dimensions only)
- Should be deterministic given the same inputs + `retrieve_at` (or document non-determinism)

### Future Enhancements

- **Hybrid search** — FTS + semantic embeddings
- **Re-ranking** — LLM-based relevance scoring
- **Faceted retrieval** — Filter by observation kind, time range
- **Personalization** — User-specific ranking heuristics

## Testing Retrieval

Examples use `kindling-service`; the same assertions hold via `kindling-client`. A pinned `retrieve_at` makes results reproducible.

### Determinism Test

```rust
#[test]
fn retrieval_is_deterministic() -> anyhow::Result<()> {
    let svc = KindlingService::open(":memory:")?;
    // … seed identical data …

    let r1 = svc.retrieve(opts.clone())?; // same query + scope + retrieve_at
    let r2 = svc.retrieve(opts.clone())?;

    assert_eq!(r1, r2); // exact match
    Ok(())
}
```

### Scoping Test

```rust
#[test]
fn retrieval_respects_scope_isolation() -> anyhow::Result<()> {
    let svc = KindlingService::open(":memory:")?;
    // … seed s1 and s2 with distinct data …

    let r1 = svc.retrieve(opts_for_session("s1"))?;
    let r2 = svc.retrieve(opts_for_session("s2"))?;

    let ids1: Vec<_> = r1.candidates.iter().map(|c| c.entity.id().to_string()).collect();
    let ids2: Vec<_> = r2.candidates.iter().map(|c| c.entity.id().to_string()).collect();
    assert!(ids1.iter().all(|id| !ids2.contains(id))); // no overlap
    Ok(())
}
```

### Bounding Test

```rust
#[test]
fn retrieval_respects_max_candidates() -> anyhow::Result<()> {
    let svc = KindlingService::open(":memory:")?;
    // … seed > 5 matching observations …

    let result = svc.retrieve(opts_with_max_candidates(5))?;

    assert!(result.candidates.len() <= 5);
    assert!(result.provenance.total_candidates >= result.provenance.returned_candidates);
    Ok(())
}
```

## Contract Summary

| Property          | Requirement                                                        |
| ----------------- | ------------------------------------------------------------------ |
| **Determinism**   | Same query + scope + data + `retrieve_at` → same results           |
| **Scoping**       | All results respect filterable `scopeIds` (`taskId` ignored)       |
| **Tiering**       | Pins → Current Summary → Candidates (in that order)                |
| **Non-eviction**  | Pins and current summary always returned                           |
| **Bounding**      | Candidates bounded by `max_candidates` (`token_budget` deprecated) |
| **Provenance**    | All results include explanation                                    |
| **Redaction**     | Redacted observations excluded by default                          |
| **Deduplication** | No entity appears in multiple tiers                                |
| **Performance**   | < 100ms for typical queries                                        |
