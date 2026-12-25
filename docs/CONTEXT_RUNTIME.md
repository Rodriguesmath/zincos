# Zincos Context Runtime

Technical reference for Zincos's session-aware MCP runtime, predictive intelligence, and CLI commands.

## Architecture Overview

- **`src/session.rs`** — Session state, delta tracking, compositional cache, and episodic memory:
  - `SessionState`: tracks `session_id`, `generation`, `index_state` (`IndexState::{Empty, Ready, Failed}`), `repo_gens`, `ledger` (`ContextLedger`), `comp_cache` (`CompositionalCache`), `memory` (`TaskMemoryStore`), and `low_conf_streak`.
  - `ContextLedger`: records delivered slices keyed by `(repo, path, symbol, line_range)` up to `MAX_LEDGER_ENTRIES` (`4096`), returning `DeltaStatus::{New, Cached, StaleIndexGen, StaleFileMtime}` and aggregating `LedgerSummary` (`entries`, `bytes_delivered`, `bytes_saved`, `queries_count`). Supports `invalidate_repo(&repo)`.
  - `CompositionalCache`: caches normalized `brief` / `ctx` / prefetched `sig` outputs keyed by `(repo, tool, norm_key)` up to `MAX_COMP_CACHE_ENTRIES` (`512`) and `MAX_COMP_CACHE_BYTES` (`4 * 1024 * 1024`). Invalidates stale entries on `index_gen` or `file_mtime_ns` mismatch, or via `invalidate_repo(&repo)`.
  - `TaskMemoryStore`: per-repo isolated episodic memory (`MAX_MEMORY_ENTRIES` = `256`) persisted atomically to `task_mem.tsv` alongside the repo index (`add`, `recall`, `clear`).
- **`src/planner.rs`** — Query normalization, planning, and uncertainty diagnostics:
  - `normalize_query_tokens` / `normalized_cache_key`: deterministic lowercase tokenization (preserving `_`), sorting, and deduplication.
  - `plan_retrieval`: selects `QueryStrategy::{ExactSymbol, BroadConceptual, FollowUpRefinement, FallbackGrep}` and builds a `RetrievalPlan`.
  - `assess_uncertainty`: inspects tool output and `zconf=` lines to emit `UncertaintyReport` (`ConfidenceLevel::{High, Medium, Low, Empty}`, `recommended_action`, and `[conf=... score=... peak=... ties=... | next=...]`).
- **`src/predict.rs`** — Predictive graph/history engine:
  - `prefetch_candidates`: ranks up to `limit` unseen neighbor files from `OwnedFastLoc` graph edges, `.hist` co-change records (`parse_hist_cochanges`), and matching test files.
  - `simulate_counterfactual`: reverse-dependency BFS (`MAX_BFS_VISITED` = `256`) collecting `direct_callers`, `transitive_callers`, `tests`, `cochange_peers`, and `RiskLevel::{Low, Medium, High, Critical}` (`CounterfactualReport`).
  - `temporal_profile`: combines `.hist` co-change peers and `MSG` tokens with recent `git log` commits for a path (`TemporalProfile`).
  - `adapt_plan`: adapts `plan_retrieval` using `low_conf_streak` (forcing `FallbackGrep` when `low_conf_streak >= 2`) and `top_prefetch` hints.
- **`src/serve.rs`** — RAM-resident index server (`RamIndex`, `ZBND1` bundle via `write_bundle`, `MappedBuf` `mmap`) and JSON-RPC 2.0 MCP server (`serve_mcp`, `mcp_handle_line`, `mcp_tools_list_json`, protocol `2024-11-05`).

## MCP Tools & Flags

All MCP tools resolve `repo` (defaulting to server cwd / index root) via `resolve_mcp_idx` and track queries in `SessionState`.

- **Opt-in flags on retrieval tools**:
  - `delta` (`boolean`, default `false`; on `zincos_brief`, `zincos_loc`, `zincos_ctx`, `zincos_extract`): filters out unchanged cached slices via `ContextLedger` and appends `[delta: <new> new, <cached> cached, <stale> stale | gen=<gen> | saved=<bytes>B]`.
  - `plan` (`boolean`, default `false`; on `zincos_brief`, `zincos_loc`, `zincos_ctx`): runs `adapt_plan` and `assess_uncertainty`, updates `session.low_conf_streak` via `record_confidence`, and appends `[plan=<strategy> next=<tool> delta=<bool>]` plus `[conf=...]`.
  - `prefetch` (`boolean`, default `false`; on `zincos_brief`, `zincos_loc`): computes `prefetch_candidates`, pre-warms up to 2 `sig` fragments in `CompositionalCache`, and appends `[prefetch: ...]` (or `[prefetch: none]`).
- **`zincos_memory`**: per-repo episodic memory persisted to `task_mem.tsv`.
  - `action` (required): `"add"` (`goal`, `summary`, optional `paths`), `"recall"` (optional `query`/`goal`, `limit` default `5`), `"clear"`. Optional `repo`.
- **`zincos_counterfactual`**: reverse-dependency blast radius for `target` (file path or symbol).
  - `target` (required), `depth` (`1..=4`, default `2`), optional `repo`.
- **`zincos_temporal`**: temporal structural profile for repository-relative `path`.
  - `path` (required), `limit` (`1..=20`, default `10`), optional `repo`.
- **`zincos_session`**: runtime session inspection and reset.
  - `action` (optional, default `"status"`):
    - `"status"`: reports `runtime_version`, `protocol_version` (`2024-11-05`), active `generation` (repo generation if `repo` given, else `session.generation`), `ledger` (`entries`, `bytes_delivered`, `bytes_saved`, `queries`), `comp_cache` (`entries`, `bytes`, `hits`), and `low_conf_streak`.
    - `"reset"`: if `repo` is provided, calls `session.ledger.invalidate_repo(&repo_key)` and `session.comp_cache.invalidate_repo(&repo_key)`; if `repo` is omitted, resets `session.ledger`, `session.comp_cache`, and `session.low_conf_streak = 0`.

## Human CLI Commands

Selected commands in `src/main.rs`:

- `zincos brief "<goal>" [-i idx] [-n limit] [-b tokens]` — one-shot briefing (`tools::cmd_brief`; defaults: `-n 3`, `-b 1500`).
- `zincos loc "<goal>" [-i idx] [-n limit] [--coarse] [--json] [--conf] [--cascade N] [--casc-thresh F] [--seen PATH]` — symbol/file locator (`tools::cmd_loc`; default `-n 8`).
- `zincos cf <target> [-d depth] [-i idx]` — counterfactual blast radius (`predict::simulate_counterfactual`; depth clamped `1..=4`, default `2`).
- `zincos temporal <path> [-n limit] [-i idx]` — temporal structural profile (`predict::temporal_profile`; limit clamped `1..=20`, default `10`).
- `zincos mem [-f path] [add "<err>" "<fix>" | clear | <query>]` — file-backed episodic memory (`intel::cmd_mem`; default path `.zincos/mem.tsv`).
