# Zincos Context Runtime

Technical reference for Zincos's opt-in stateful MCP context runtime, RAM pool, predictive tools, and CLI.

## Runtime & Session Architecture

- **`src/session.rs`** — Session lifecycle, identity, bounded ledger, and delta protocol:
  - `IndexIdentity`: `{ repo_key, generation: IndexGeneration(u64), content_fingerprint: u64 }`; invalidates stale fragments and marks `resync_required` when `(generation, content_fingerprint)` changes.
  - `SessionLimits`: `max_sessions` (`64`), `max_ledger_entries` (`4096`), `max_ledger_bytes` (`16 MiB`), `default_ttl_secs` (`3600`).
  - `SessionManager`: manages concurrent `SessionId(u64)` sessions (`open`, `get_mut`, `close`, `metrics`), enforcing TTL expiration and oldest-active eviction (`total_opened`, `total_closed`, `total_expired`, `total_evicted`).
  - `ContextLedger` & `PendingEvidence`: byte-budgeted ledger keyed by `(repo, path, symbol, line_range)` with deterministic `file_content_revision` (FNV-1a), atomic `commit_delivered`, and TSV `save_to_tsv`/`load_from_tsv`.
  - `CompositionalCache` (`512` entries / `4 MiB`) & `TaskMemoryStore` (`256` entries, persisted to `task_mem.tsv`).
- **`src/serve.rs`** — `RamPool` (LRU up to `4` `RamIndex` `mmap` `ZBND1` slots, `256`-entry query cache, mtime `check_reload`) and MCP JSON-RPC 2.0 server (`serve_mcp`, `mcp_handle_line_managed`, protocol `2024-11-05`).
- **`src/planner.rs` & `src/predict.rs`** — `plan_retrieval` (`ExactSymbol`, `BroadConceptual`, `FollowUpRefinement`, `FallbackGrep`), `assess_uncertainty`, `adapt_plan`, `prefetch_candidates`, `simulate_counterfactual`, and `temporal_profile`.

## Stateful MCP Contract (Opt-in)

Stateless calls (no `sid`, `envelope: false`) remain plain text and backward compatible. Stateful clients use `zincos_session` and envelope parameters on `zincos_brief`, `zincos_loc`, `zincos_ctx`, and `zincos_extract`:

- **`zincos_session`** (`action`, default `"status"`):
  - `"open"`: allocates isolated session (optional `ttl_secs > 0`); returns `sid=<id> ttl_secs=<n> seq=0 active_sessions=<k>`.
  - `"close"`: requires `sid > 0`; subsequent calls with that `sid` return `"unknown session: <id>"` (`"expired session: <id>"` on TTL expiry).
  - `"metrics"`: returns aggregate privacy-preserving JSON (`active_sessions`, `total_opened`, `total_closed`, `total_expired`, `total_evicted`, `total_accounted_bytes`, `total_ledger_evictions`, `total_queries`, `ram_pool_slots`, plus `SessionLimits`).
  - `"status"` | `"reset"` | `"save"` | `"load"`: accept optional `sid` (or default session), optional `repo`, and optional `session_id` (for `sessions/<id>.tsv` persistence).
- **Stateful Envelope Parameters** (`zincos_brief`, `zincos_loc`, `zincos_ctx`, `zincos_extract`):
  - `sid` (`integer`): target session opened via `zincos_session(action="open")`.
  - `envelope` (`boolean`, default `false`): emits `DeltaEnvelope` JSON (`protocol_version: 1`).
  - `ack_seq` (`integer`): last `sequence` acknowledged by client (`ResponseSeq` increments only on `Ok`).
  - `mode` (`"full"` | `"delta"`): defaults to `"full"` on `seq == 0`, otherwise `"delta"`.
  - `scope` (`string`): optional scope label; `removed` IDs are emitted only within explicit scoped contexts.
  - **Response JSON**: `{ protocol_version, generation, sequence, mode, scope, added, updated, removed, unchanged_count, requires_resync }`. Mismatched `ack_seq` or continuity breaks set `requires_resync: true` and force `mode: "full"`.

## Capability Discovery & Formal Semantics

- **Discovery (`initialize`):** MCP `initialize` advertises `capabilities.experimental.statefulContext` (`protocolVersion: 1`, `sessionTool: "zincos_session"`, `envelopeParams: ["sid","envelope","ack_seq","mode","scope"]`) alongside standard `capabilities.tools`.
- **Repository & Generation Identity:** Each repository resolves to a canonical `repo_key` (`repo_key_str`) and `IndexIdentity { repo_key, generation: IndexGeneration(u64), content_fingerprint: u64 }` (FNV-1a over index bytes). Transactional reload preserves previous snapshot/generation on failure and is idempotent on identical bytes.
- **Session Lifecycle, Sequence & Confirmation:** `zincos_session` `"open"` issues monotonic non-reusable `SessionId(u64)` (`sid`) with TTL; `ResponseSeq(u64)` advances by 1 only after successful delivery; `ack_seq` must match `session.next_seq` (`0` on initial turn), else `requires_resync: true` forces `mode: "full"`.
- **Scope, `removed` & Eviction:** `removed` IDs are emitted only within an explicit `scope` string (never inferred globally across distinct queries). `ContextLedger` enforces `max_entries` (`4096`) and `max_bytes` (`16 MiB`) via lowest-hit eviction; `SessionManager` enforces `max_sessions` (`64`) by evicting expired then oldest-active sessions.

## Tool Responsibility Classification

- **Ledger-participating (opt-in `delta`/`envelope` + `sid`):** `zincos_brief`, `zincos_loc`, `zincos_ctx`, `zincos_extract`.
- **Session & Memory management:** `zincos_session` (lifecycle/metrics/persistence), `zincos_memory` (per-repo episodic memory).
- **Stateless (do not mutate `ContextLedger`):** `zincos_sig` (uses `CompositionalCache`), `zincos_impact`, `zincos_counterfactual`, `zincos_temporal`, `zincos_grep`, `zincos_find`, `zincos_anchor`.

## Opt-in Search & Intelligence Flags

- `exact` (`boolean`; `zincos_brief`, `zincos_loc`): restricts symbol matching to exact case-sensitive identifier hits (auto-detected by `plan_retrieval` when omitted).
- `concise` (`boolean`, default `false`; `zincos_brief`): omits redundant `SIG (...)` block when a `SLICE (...)` is emitted.
- `rank` (`boolean`, default `false`) & `per_file` (`integer`, default `0`; `zincos_grep`): BM25F-ranked matches and per-file hit cap.
- `delta` (`boolean`), `plan` (`boolean`), `prefetch` (`boolean`): legacy text-mode annotations (`[delta: ...]`, `[plan=...]`, `[prefetch: ...]`) when `envelope` is `false`.
- `zincos_memory` (`add`/`recall`/`clear`), `zincos_counterfactual` (`target`, `depth` `1..=4`), `zincos_temporal` (`path`, `limit` `1..=20`).

## JSON-RPC Lifecycle Example

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"open"}}}
{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"zincos_brief","arguments":{"query":"RamPool","sid":1,"envelope":true,"mode":"full"}}}
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"zincos_brief","arguments":{"query":"RamPool","sid":1,"envelope":true,"mode":"delta","ack_seq":1}}}
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"metrics"}}}
{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"zincos_session","arguments":{"action":"close","sid":1}}}
```

## Human CLI Commands

- `zincos brief "<goal>" [-i idx] [-n 3] [-b 1500]` | `zincos loc "<goal>" [-i idx] [-n 8] [--coarse] [--conf]`
- `zincos cf <target> [-d 2] [-i idx]` | `zincos temporal <path> [-n 10] [-i idx]` | `zincos mem [-f .zincos/mem.tsv] [add|clear|<q>]`
