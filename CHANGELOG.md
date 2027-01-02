# Changelog

All notable changes to `zincos` are documented here. This project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added
- **The answer carries the probability that it is right.** `loc` now reports `p=` next to the raw score on a low-confidence answer, and it is a calibrated number rather than a threshold in disguise: `p=0.31` means the first file contains the edited lines about 31% of the time.
  The measurement that motivates it: graded against the gold patch's hunks, the delivered answer puts the edit in the **first** candidate **55.71%** of the time and in the list **85.94%** — but the *file* is right `59.35%`, so symbol ranking is already `94%` accurate once the file is right. All the loss is in the file, and the raw score does not tell a caller which case it is in. The score bands do, and so does the margin: `top_score ≥ 1.30` hits `73.7%` while `0.60–0.80` hits `15.9%`; `peak ≥ 1.50` hits `78.8%` while `peak < 1.05` hits `32.0%`.
  `policy::anchor_confidence` maps that pair onto the hit rate with a two-feature logistic (`2.7602·top + 1.7706·peak − 5.3686`), fitted on the 8 training repos and reported on the 4 held-out ones: reliability is monotone across the whole range with `ECE 2.6pp` in-sample and `4.7pp` out-of-sample — predicted `0.30` observes `21.5%` on the holdout, predicted `0.82` observes `78.4%`. It costs nothing to emit, and it is what lets a caller stop looking or decide not to trust the first file and spend a token on `zincos g` — the decision that actually drives total usage.
  Scope, stated in the code rather than implied: fitted on Python repositories, so the number is *reported* and never used to change the answer. Reproduce with `python3 bench_out/anchor_calibration.py`, which also grades the two anchor metrics above.
  The advice that rides with the number changed too, because it was measurable and wrong. On the 245 queries where the low-confidence marker fires, the edited lines are in the **first** candidate `24.08%` of the time and in the **list** `72.65%` — so the old line, a bare `try zincos g`, told a caller to abandon an answer that was already in hand three times as often as it helped. Ranks 1–3 alone reach `54.69%`, so widening before falling back is nearly free. The marker now says so: `ranks 2-10 hold the edit ~3x more often -- read them before zincos g`.
- **`FINE_SYMBOLS_PER_PATH` is a measured knee, not a constant that happened to be five.** The per-candidate symbol budget was a hard-coded `truncate(5)`; sweeping it against anchor coverage gives, per query, `2 → 49.84% / 77.56% / 192 tokens`, `3 → 53.30 / 82.25 / 248`, `5 → 55.71 / 85.94 / 357`, `10 → 57.40 / 88.03 / 612`, `20 → 58.12 / 89.26 / 1054`, `40 → 58.22 / 89.49 / 1735` (anchor in the first file / anywhere). Past five, each point of coverage costs three to four times what it did before, and the tail rows are symbol names an agent reads and discards — so more tokens do *not* buy their way out here. The value stays five and the table moved into its doc comment; the argument for it is now the curve rather than the default.
- **`loc --scores` / `"scores":true`: the score behind each candidate.** Off by default because the value is an internal unit — `1.2050` says nothing to a caller that cannot compare it against another index. What it does say is the *margin* between neighbours, which is the decision an agent actually has to make and the one a bare ranked list gives it no way to make: `requests/sessions.py 1.2050` against `requests/adapters.py 0.7215` is "read one file", while `0.88` of the top is "read both". `--json` gains a parallel `scores` array (`null` where absent), and the JSONL daemon accepts the same flag, so the two backends' scores are compared by `tests/loc_parity.rs` in three new modes (10 modes × 12 queries = 120 comparisons) rather than trusted.
  The reason to expose it was measured, not assumed: over 2197 answerable queries there is **no exact tie at rank 1/2** (0 of 2197), and when the gold file sits at rank 2 it holds a median of `0.885` of the rank-1 score — only 27% are within 5% of it. So the ordering is not being decided by the alphabetical tie-break, and the remaining `19.6pp` gap between `Any@1 59.35%` and `Any@3 78.97%` cannot be closed by rescaling or re-sorting the existing score. It needs a signal that is not already in it. That is now a measurement anyone can repeat instead of a guess.
- **Formatting is a gate.** CI now runs `cargo fmt --all --check` on both platforms before clippy. The workflow also declares `components: rustfmt, clippy` explicitly instead of relying on the action's implicit default, so the two binaries the gate depends on are pinned by the same commit that pins the compiler.
- **`.git-blame-ignore-revs`.** The reformat below is listed there; `git config blame.ignoreRevsFile .git-blame-ignore-revs` keeps `git blame` pointing at the commit that made each decision rather than at the commit that moved the line. GitHub reads the file automatically.
- **`tests/loc_parity.rs`: CLI <-> daemon parity gate.** `loc` has two implementations (`disk.rs` 861 lines, `ram.rs` 506) and no shared core; `serve` and MCP answer from the RAM copy, so a divergence reaches agents and never shows up for someone testing the CLI by hand. The test builds one index over the versioned corpus and replays 12 queries across 7 `(n, coarse, conf)` modes through both surfaces, comparing the daemon's `out` field against the CLI's stdout byte for byte — 84 comparisons in `0.12s`. Reverting the fix turns it red with the actual divergence printed. A unit test covers the MCP surface for the same reason, since that boundary is a separate code path.

### Changed
- **Repo-wide `rustfmt` reformat.** 88 of 115 source files carried 971 hunks of legacy drift, which is why the formatting gate had been left off in `[1.7.0]`. The drift was paid down first, in one isolated commit (`5c4c5d8`, `+7248` / `-3047`) that changes line breaks, argument packing and trailing commas only. Equivalence was verified rather than assumed, with the same `1.101.0` / rustfmt `1.12.0-stable` binaries the gate uses: `cargo fmt --all --check` exit 0, clippy `-D warnings` clean, `240` unit + `2` integration tests green, `scripts/check_invariants.sh` holding, and `tests/fixtures/rank_corpus/` untouched so the ranking gate still measures `Any@1 100%` against the same 23 files.
- This supersedes the `cargo fmt --check` and `rustfmt`-drift entries under `[1.7.0]`; those notes are left as written because they described the release that shipped.
- **`loc` scoring policy is defined once, in `src/tools/loc/policy.rs`.** `disk.rs` and `ram.rs` each carried their own copy of five stages (RRF fusion, stage-2 z-norm blend, traceback boost, literal-hint boost, test→prod vote) and twelve tuned constants, so any ranking change had to be made twice and could regress one surface silently. They now call the shared module.
  Duplication was measured before it was touched: 42.3% of the overlapping region was *literally* identical (`275` of `650` lines), and the rest differs because the two read the index differently (borrowed `mmap` views with varint decode vs owned arrays with no varint). Merging that part would mean a trait over the data-access layer — exactly the abstraction the duplication exists to avoid — so it stays. What is now single-source is everything that happens to a score *after* it is read: `RRF_K`, `RRF_GRAPH_DEPTH`, `PROD_VOTE`, `ALPHA`, `SHARP_PEAK_RATIO`, `W_SHARP`, `W_FLAT`, `HINT_EXACT`, `HINT_NEAR`, `HINT_JACCARD`.
  `disk.rs` `975 → 796` lines, `ram.rs` `759 → 590`, `policy.rs` `+291`: `377` duplicated lines become `30` call sites, net `−57` lines. Equivalence is empirical and checked twice per step, not assumed: the 2294-case bench is bit-identical (`Any@1 56.84% / @5 81.52% / @10 87.10% / MRR 0.6729` before and after) and `tests/loc_parity.rs` stays green — which is now a real check, because it compares the two backends against each other rather than trusting one.
  Deliberately not merged: the noise predicates and the output formatting. They look duplicated but sit closest to the two data representations, and moving them buys no protection the parity gate does not already give.
- **The framing is named: AIX (AI Experience), not DX.** The user of this tool is a language model, so the interface is optimised for what a model must do with it — parse it inside a token budget, act on it without a second round-trip, and cache it because it does not drift — rather than for a human who reads the output once. There was no `DX` claim to remove: the repository contained zero occurrences. This names a thesis the measurements already followed, and the new `README.md` section holds it to them (`Any@5k tokens` `2.5% → 81.2%`, `DeltaEnvelope` `+27.1%` tokens on the 9-task agent bench, `diff = 0/850` determinism, `E:path not found` / `0hit` + next step written for a caller). `CITATION.cff` gains the `ai-experience` keyword. No behaviour change.

### Fixed
- **The fast screen scored 97 questions whose answer was not in the corpus.** `bench_out/eval_full_ram.py` indexes each repo at `HEAD` but takes gold paths from the `a/` side of the patch, which is `base_commit`. Where a module was renamed in between, the gold string cannot be returned by any ranker: `sklearn/linear_model/ridge.py` is absent from the `HEAD` bundle, which serves `_ridge.py` — and the ranker was already putting `_ridge.py` at rank 1. scikit-learn did that rename to every public module (`ridge.py → _ridge.py`, `impute.py → impute/`), so 85 of the 97 cases are sklearn, 73 of them provably a rename because the private variant is in the bundle.
  The screen now tests presence in the bundle (plain `grep -aoF` over the `.bnd`, which has no false negatives; a false positive would only count a case as answerable, the pessimistic direction) and reports unanswerable cases separately instead of folding them into the miss column. Only 1 of the 97 had gold in a directory the indexer filters by design, so this is not the filter excusing itself.
  Corrected full-2294 numbers, n=2197 answerable, `3.54ms/q`: **`Any@1 59.35% / @5 85.12% / @10 90.94% / MRR@10 0.7026`**, against `56.84 / 81.52 / 87.10 / 0.6729` as previously measured. Figures elsewhere in this file that came from this harness are that much pessimistic; the direction of every accepted/rejected decision is unaffected, since 78 of the 97 could not have been rescued by a rule.
  The correction matters because it reverses a diagnosis: scikit-learn looked like the worst repo at `@10 57.21%` and is in fact the best among the large ones at `@10 90.97% / @1 70.14%`. The remaining loss is no longer a retrieval problem — `Any@1 59.35%` against `Any@3 78.97%` means 431 cases (`19.6%`) hold the gold at rank 2 or 3, and `39.9%` of those put a same-directory sibling at rank 1.
- **`serve`/`mcp` answered a bare `0hit` where the CLI named the next step.** `zincos loc` prints `0hit` plus ``-- no term matched the index; try `zincos g "<pattern>"` ``, but that line was added in `src/main.rs`, so the CLI was the only surface that had it: the JSONL daemon and every MCP client got `0hit` alone, which an agent reads as "the code does not exist". The text now lives in one place, `tools::with_zero_hit_hint`, applied at the three presentation boundaries (CLI, daemon response, MCP envelope).
  It is applied at the boundary and deliberately **not** in `RamIndex::loc_with_opts`: the MCP auto-rebuild path compares `out.trim() == "0hit"` to decide whether to reindex, so decorating inside the engine silently disabled the rebuild. Three existing tests caught that within a minute of the first attempt — the claim that "every consumer already skips `-- ` lines" was true of the line filters and false of the control flow.
  Engine output was already identical across surfaces, which is the good news: the 1741 duplicated lines in `loc/disk.rs` and `loc/ram.rs` had not drifted yet.

### Measured & rejected
- **Symbol-level evidence as a precision reranker — rejected twice, it is a coin flip.** With the instrument fixed, the shape of the remaining loss is precision, not recall: `Any@1 59.35%` against `Any@3 78.97%` on 2197 answerable cases, so 431 cases (`19.6%`) hold the gold at rank 2 or 3. The obvious reranker signal is the one `loc` fine mode already prints for free — the symbols each candidate defines — on the theory that the issue names the function the gold file owns. It does not survive contact:
  | rule | only gold | only top 1 | both | net @1 | precision |
  | :--- | ---: | ---: | ---: | ---: | ---: |
  | `parts` — a ≥4 char word of a defined symbol name appears in the issue | 14 | **29** | 378 | **−15** (`−3.5pp`) | 3% |
  | `rare_parts` — same, restricted to parts in ≤2% of the repo's symbol vocabulary | 42 | **44** | 27 | **−2** (`−0.5pp`) | 37% |
  The first rule fires on `378 of 426` cases *on both sides*, because symbol names are `get`, `send`, `check`, `evaluate` — the same genericness that made the anti-monolith prior lose. Restricting to rare parts fixes the firing rate and not the ratio: `42` versus `44` is the coin flip stated in the table. Reproduce with `python3 bench_out/symbol_ablation.py`, which scores both rules over every row rather than only the rows where they fire.
- **A threshold or a better tie-break cannot close the gap either — there is nothing to break.** The alphabetical tie-break at equal score looked like a suspect, so the score is now observable: **no query of the 2197 has an exact tie at rank 1/2** (`0/2197`), and a gold file sitting at rank 2 holds a median of `0.885` of the rank-1 score, with only `27%` within 5% of it. The ranker is confidently ordering these, and confidently wrong. Rescaling or re-sorting what is already computed is therefore out, by measurement rather than opinion — the next gain has to come from a field the index does not yet separate (docstrings/comments are counted as undifferentiated body text today), not from a re-weighting of the four channels that exist.
- **Anti-monolith path prior — rejected, it costs accuracy.** The plan was to push `main.rs` / `utils.py` / `__init__.py` out of the top-1, on an estimate of `+1.96pp` `Any@1`. Eight reordering rules were ablated against the full 2294-case file (`bench_out/dqp2_fullps_full2294.jsonl`, and again against a fresh run, which agree). Baseline: `Any@1 55.23%`, `Any@5 82.82%`, `Any@10 88.97%`, `MRR 0.6685`. Every rule loses. Best case is `sibling-first`, which ties `Any@1` exactly and pays `1.91pp` of `Any@5`. Demoting a generic top-1 one slot: `-3.18pp`. Demoting it only when its directory is not cited in the issue: `-0.74pp`. Promoting a file whose name the issue mentions verbatim: `-7.50pp`. Deepest-first: `-28.47pp`.
  The reason is a count, not a preference: 274 cases (`11.94%`) do have a generic-looking top-1, and **127 of those are correct**. `__init__.py`, `base.py` and `utils.py` are the answer whenever the issue is about an import surface, a base class or a helper, which is most of the time it wins. The `+1.96pp` figure counted the 147 cases the rule would fix and never the 127 it would break, and a prior that is right `46%` of the time it fires cannot be applied unconditionally.
  Also checked, since they were the next cheapest suspects: `cascade=20` and `cascade=50` return results identical to the default (confidence is already above the threshold), and `coarse=false` is fine mode (`path -> symbols`), not a competing file ranker — the `0.04%` it scores against bare gold paths is an artefact of comparing two output shapes.
  Reproduce with `python3 bench_out/prior_ablation.py --cases bench_out/dqp2_fullps_full2294.jsonl --data <swebench full.json>`. Every rule is scored over every row, so a rule cannot look good by being measured only on the subset where it fires — which is the mistake that produced the original estimate.
- The `+1.96pp` claim is withdrawn. It was arithmetic over misses, not a measurement: it never ran the rules it recommended.

## [1.7.0] — 2027-01-02

### Added
- **Experimental Conservative Semantic Graph (`src/semantic/`, `<idx>.sem`):** deterministic `ZSEM` sidecar (`SEM_MAGIC = b"ZSEM1\0"`, `SEM_SCHEMA_VER = 2`) with canonical symbol identity (`SymbolIdentity`), typed edges (`EdgeKind`, `EvidenceKind`, `ResolutionKind`), strict provenance validation, `UnresolvedRef`, and atomic writes (`tmp + sync_all + rename`).
- **Conservative Rust & C Subset:** Rust traits/impls/ownership, method calls and dispatch (`&dyn Trait` / generic bounds → `POSSIBLE_TARGET`/`AMBIGUOUS`, never promoted to `EXACT`), C `struct`/`typedef struct` fields and function pointers, direct callback assignments, simple registration calls, and indirect call candidates.
- **3 New CLI Subcommands:** `relations <sym> [--incoming] [--format json]`, `explain <sym> [--target s] [--format json]`, and `sem-impact <sym> [--depth d] [--format json]` (semantic graph blast radius — distinct from existing git-diff `impact`).
- **3 New MCP Tools (total `16`):** `zincos_relations`, `zincos_explain`, and `zincos_sem_impact` (distinct from existing git-diff `zincos_impact`), routed through the unified `src/security.rs` repo/session gate.
- **Packaging Whitelist (`Cargo.toml` `include`):** explicit whitelist preventing `bench_out/`, local indexes, `.sem` sidecars, caches, and logs from entering the crate tarball.
- **Toolchain pinned to 1.101.0 (`rust-toolchain.toml`).** The first CI run of the clippy gate went red on a lint that does not exist in the previous stable (`needless_range_loop`, promoted in 1.101): a new compiler release should not turn the pipeline red without a code change. Bump the file and the workflow together, fix the new lints, land it as a deliberate commit. `MSRV 1.88` keeps its own job, so the declared floor stays verified independently. `cargo +1.101.0 clippy --all-targets -- -D warnings` is clean; the `needless_range_loop` site was rewritten with `iter().take(n).enumerate()`, not silenced.
- **CI quality gates.** `cargo clippy --locked --all-targets -- -D warnings` on ubuntu and windows, a dedicated `MSRV 1.88` job (`cargo check --locked`), and `scripts/check_invariants.sh`, which enforces the three promises this project makes in prose: `Cargo.lock` lists exactly one package (zero external crates), production `unsafe` stays at the audited budget of 10 sites, and the release profile keeps `panic = "unwind"` so daemons can recover. `cargo fmt --check` is deliberately **not** gated: 971 pre-existing hunks are legacy drift, and enabling it would either need one mechanical repo-wide reformat or a gate that ignores its own failures.
- **Ranking regression gate in `cargo test`.** A versioned 23-file corpus (`tests/fixtures/rank_corpus/`, Rust/C/Python/TSX/Go) plus 24 golden queries (`tests/fixtures/golden_queries.jsonl`) run through `zincos eval`; the suite fails when `Any@1` or `Any@5` drops below `95.0%` against a measured `100%` / `MRR 1.0000` baseline. The corpus is deliberately fixed: indexing this repository instead moves ranks whenever source files change (adding the gate's own files already cost 2 of 35 queries), which would make the gate report IDF drift as a ranking regression. Runs in ~0.02s.

### Changed
- **Release binaries target Linux and Windows.** The macOS legs delayed the v1.7.0 publish by more than seven minutes and `aarch64-apple-darwin` failed its unit-test step, which blocked the `publish` job (it needs every build leg) and left the tag without artifacts. The matrix is now `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` and `x86_64-pc-windows-msvc`; macOS builds from source with `cargo install --path .` (Rust >= 1.88).
- **`serve`/`mcp` daemons survive a handler panic.** The release profile used `panic = "abort"`, so one panic in a single request killed the whole process and the agent's session with it. Release now unwinds and every daemon request runs behind `serve::catch_panic`: the client gets `{"ok":false,"err":"internal panic: ..."}` (JSONL) or a JSON-RPC `-32603` error that keeps the request id, and the daemon keeps serving. Cost: `2.78 MB` → `3.04 MB` binary.

### Fixed
- **`zincos impact`: a failed `git diff` no longer reads as `0chg`.** An unknown revision or pathspec (`zincos impact typo_name`) left `git`'s stdout empty and was reported as "no changes" with exit `0`. The command now surfaces git's own reason (`E:git:fatal: ambiguous argument ...`) and exits non-zero.
- **`zincos temporal`: an unknown path no longer yields an empty profile.** A path that neither exists on disk nor appears in `.hist` produced an all-empty `TEMPORAL` block with exit `0`; it now fails with `E:path not found: <path>`. Renamed and deleted files that are present in `.hist` keep working.
- **`zincos g -E`: unsupported escapes now fail loudly instead of matching nothing.** `\p{L}`, `\P{L}`, `\x41`, `\A`, `\z`, `\cA`, `\Z` and friends were compiled as bare literals (e.g. `\p` → `p`), so a valid-looking regex silently returned `0 hits`. They now return `ERR:unsupported regex escape '\X' (supported: ...)`. Escaped metacharacters (`\.`, `\*`, `\@`, `\\`, `\/`, `\-`, ...) keep their literal meaning.
- **`zincos g -E`: negated shorthands inside a character class are rejected.** `[\D]`, `[\W]`, `[\S]` were folded into a literal `D`/`W`/`S`; they now error with `negated escape '\D' is not supported inside a character class`.
- **`zincos g` (literal mode): the `-E` hint covers bare metacharacters.** The hint fired only for `\d`/`\b`/`^`/`$`/`.*`, so `a+`, `[A-Z]+`, `a{2,3}`, `(alpha|beta)`, `(?i)x` and `\p{...}` returned a bare `0 hits` with no explanation. The detector now also flags `[ ] ( ) { } + * ? ^ $` and unknown backslash escapes, while plain literal misses stay quiet.
- **Search footers report files skipped by policy.** Directory scans silently dropped `.log`, `.csv`, `.tsv`, `.out`, `.err`, `.conf` and extensionless files, so `8 hits / 8 files` looked complete when 6 files were never opened. `g`, `g -E` and `f` now append `N files skipped (unsupported extension)` / `N secret files excluded`, which also explains `0 hits / 0 files` on log directories.
- **`zincos loc`: unknown flags are rejected.** A typo such as `--cascad 50` was ignored with no signal; it now prints `ERR:unknown flag` plus usage and exits non-zero. All existing flags (`-i`, `-n`, `--cascade`, `--casc-thresh`, `--seen`, `--coarse`, `--conf`, `--exact`, `--json`) behave as before.
- **`zincos loc`: a bare `0hit` now names the next step** (`-- no term matched the index; try zincos g "<pattern>"`), matching the guidance already emitted by `serve`/`brief`.

### Compatibility & Frozen Baseline
- `Z2C`/`ZINV3`/`ZBND1` formats and ranking (`BM25`/`DQP`/`PPR`) are **untouched**; ranking integration is deferred to `v1.8`.
- **0 external crates**, **0 new `unsafe`** (`10` prod lines == G0; `0` in `src/semantic/`).

### Limitations & Honest Evaluation Framing
- Semantic Graph is **experimental, conservative, and limited**: no macro expansion, no full Rust type inference/borrow checking, no loose C typedef alias coercion (e.g., `u8`/`uint8_t`), no unexpanded `HAL_*_RegisterCallback` macros, no global typedef function pointers or file-scope initializers, and no Python/TS/Go semantic extraction yet.
- Do **not** generalize precision to 100% universally: `SemanticBench` ([`bench_out/semantic_graph/reports/semanticbench_raw.md`](bench_out/semantic_graph/reports/semanticbench_raw.md)) validated **`30` annotated positive checks and `15` negative checks** (`15` synthetic + `15` real across `zincos`, `stm32f411_bmp280`, `ferrum_media_center`, `nucleo_f767zi_bmp280_mpu6050`) with `0` false `EXACT`, **without exhaustive audit of all unannotated edges** across whole repository graphs.
- Pre-existing `cargo fmt --check` drift remains in legacy `src/` files; `src/semantic/*.rs` is `rustfmt`-clean.

### Verified (G8–G9)
- `SemanticBench` (targeted checks, 5 reps cold/warm): `0` false `EXACT`, `SHA-256` determinism `True` across all 5 corpora.
- §18 retrieval regression: `ext_exact 9/9`, `fresh_exact 3/3`; MCP stateful `DeltaEnvelope`: `2/2 PASS`.
- `scripts/audit_adversarial.py`: `364/364 passed`.

## [1.6.3] — 2026-12-26

### Fixed
- **Windows Build & Lint Parity (`src/serve/{mod,bundle,daemon}.rs`):** gated Unix-only daemon re-exports (`serve_unix`, `try_query_daemon`, `sock_path_for`) and imports (`File`, `BufReader`, `Read`) behind `#[cfg(unix)]`, resolving `E0432` and Windows `unused_imports`/`dead_code` warnings under `cargo clippy --all-targets -- -D warnings`.

### Added
- **Reproducible Consolidation & Audit Suite:**
  - `scripts/audit_adversarial.py`: zero-dep stdlib adversarial CLI/MCP security & boundary harness (`301/301 PASS`, `0.21s`).
  - `scripts/bench_agent_tasks.py`: symmetric 9-task multi-step agent economy benchmark (`tiktoken:cl100k_base`, Arm A `rg+slice` vs Arm B `zincos` CLI vs Arm B-Stateful MCP `DeltaEnvelope`: `+27.1%` tokens saved, `+34.9%` bytes saved, `-8` calls, `100%` coverage; `+96.0%` median same-query MCP delta savings).
  - `docs/audit/v1.6.2-consolidation.md`, `docs/audit/v1.6.2-consolidation-and-v1.7-roadmap.md`, `docs/audit/v1.6.2-execution-plan-by-model.md`.

### Changed
- **Documentation & Citation Sync:** updated `README.md` (fixed 14 broken pre-modularization links, synced 83 modules / 13 MCP tools / 164 tests / `unsafe` disclosure paths), `CITATION.cff`, and `docs/figures/hero_banner.svg` to `1.6.3`.

## [1.6.2] — 2026-12-26

### Added
- **Unified Security Boundary (`src/security.rs`):** single source of truth for forbidden system paths, sensitive secret exclusions (`.env`, `*.pem`, `*.key`, `.git`), symlink containment, MCP `repo` validation, and canonical `repo_root` resolution across all CLI subcommands (`b`, `f`, `g`, `sig`, `m`, `x`, `anchor`, `temporal`) and all 13 MCP tools (including `zincos_session` and `zincos_memory`).
- **Persisted Index Root (`#zincos-root=`):** `zincos b` writes canonical `#zincos-root=<path>` into `<idx>.mtimes` so external-index invocations (`brief -i`, `temporal -i`, `impact -i`, `ctx -i`, `x`, `mcp -i`) always resolve files and git history against the indexed repository instead of CWD.
- **Regex Quantifiers & Word Boundaries (`g -E`):** extended stack-only Thompson-NFA (`src/grep/regex/`) with `{m}`, `{m,}`, `{m,n}` quantifiers and `\b`/`\B` word boundaries (ReDoS-immune).
- **Search, Extraction & UX Enhancements:**
  - `f` / `zincos_find`: added `-a`/`--all` and `--glob` (usable without a positional `<pat>`).
  - Central `--help`/`-h` dispatcher (`src/cli/eval.rs`) covering all subcommands cleanly before `match cmd` (preventing stdin hang on `trace --help`/`log --help` and respecting `--`).
  - `cf` / `impact`: detects inline Rust `#[cfg(test)]`/`#[test]` modules to eliminate false `no_covering_tests` / `UNTESTED` blind spots.
  - `x --deps`: filters generic stdlib method collisions and avoids self-collision.

### Changed
- **1:1 Modular Architecture (`src/`):** decomposed 12 monolithic files (up to 8,132L) into 83 focused Rust modules (`grep/`, `tools/`, `serve/`, `session/`, `intel/`, `scan/`, `graph/`, `predict/`, `cli/`, `security.rs`) with max file size 924L (`src/main.rs`), zero external crates, and 1:1 verified performance parity (median `-1.8%` to `-13.4%` across 10 workloads, 10/10 identical outputs).
- **Zero-Warning Lint Baseline:** resolved all 146 Clippy warnings (`cargo clippy --all-targets -- -D warnings` exits `0`).

### Fixed
- **B-01 / B-03 (CLI Path Containment):** routed `sig`, `m`, `f`, `g`, `x`, `anchor`, `b`, `temporal` through `src/security.rs` (blocks `../` traversal, external/secret symlinks, `.git/<subdir>` symlink escapes, and forbidden system directories outside `.git`).
- **B-02 (MCP Session & Memory Gate):** routed `zincos_session` (`open`/`status`/`reset`/`save`/`load`) and `zincos_memory` through the unified MCP repo gate; `repo_idx_pair` only writes `.git/zincos/` when `.git` is a real directory, preventing fake `.git/` creation in non-git directories; rejects bare `/tmp` and multi-repo parents.
- **B-04 (External Index Cross-Repo Contamination):** `brief -i` and `temporal -i` resolve indexed repo root from `<idx>.mtimes` / index layout rather than CWD.
- **B-05 (Adjacent `-C` Match Markers):** unified literal and regex context rendering (`src/grep/render.rs`) so adjacent matching lines always render with `:` instead of `-`.
- **B-06 (`--help` Coverage):** all subcommands handle `-h`/`--help` deterministically.
- **TS/TSX & C/C++ Parsing Precision:** preserved union literals, adjacent `const` declarations, inline props in `sig`; preserved control guards, backward 1-hop dependencies, and real definitions over forward declarations in `brief`/`x --lean --hint`/`--slice`; 0-1 BFS intra-file `Define` hops and `export global` `.slint` support in `cf`/`scan`.

### Verified
- `cargo test`: **164/164 passed** (`0.09s`); `cargo clippy --all-targets -- -D warnings`: **0 warnings**.
- Adversarial CLI/MCP R4 suite: **61/61 passed**; Independent Blind QA R4: **9.5/10** (CLI 9.5 | MCP 9.5); Security Audit R4: **APPROVED (9.5/10)**.

## [1.6.1] — 2026-12-26

### Added
- **Reliability & Interoperability (v1.6.1 — R01–R09, R11):**
  - **Path Integrity (R01):** centralized canonical repo-relative path resolution (`resolve_search_repo_root`, `resolve_contained_target`, `repo_rel_path`) across CLI and MCP `f`/`g` with symlink containment, multi-target deduplication, and structured `matches: [{path, line, column}]` in `zincos g --json`.
  - **Qualified Symbols & Explicit Ambiguity (R02/R03):** structured `path:selector` parser (`parse_target_spec`) preserving `::`, Python `Class.method`, `\:` escapes, and `--file`/`--sym` flags; deterministic candidate errors on homonyms (Rust `impl`s, Python `@property`/`@setter`) with `[kind:]sym[@line][#occ]` disambiguation shared by `x` and `anchor`.
  - **Structural C/Python Ranges (R04/R05):** `SymbolSpan` (`declaration_start`, `name_line`, `body_start`/`body_end`, `declaration_end`, explicit `[truncated]` marker); C `typedef struct/enum/union` starts at `typedef` and ends at `;` (with legacy index rewind); C prototypes stop at `;` without pulling neighbor comments; Python multiline `def`/`async def`, decorators, nested defs, and one-liners extract full spans.
  - **MCP Parity (R07/R08):** unified `repo` precedence (`explicit repo > session.active_repo > abs-path > default > error` in multi-repo workspaces), root containment and repo-relative headers across `zincos_sig`, `zincos_anchor`, `zincos_grep`, and `zincos_find`; added `repo`/`sid` schemas plus `files_only`/`count` (mutually exclusive in CLI and MCP) on `zincos_grep` and `paths` on `zincos_find`.
  - **Safe Hidden Policy & Bounded Thompson-NFA Grouping (R06/R09):** allowlisted `.github`/`.gitlab`/`.circleci`/`.vscode`/`.devcontainer`/`.gitlab-ci.yml`/`.env.example` by default, added `--hidden` (`hidden` in MCP) while always excluding `.git` internals and secrets (`.env`, `*.key`, `*.pem`, etc.); upgraded `SimpleRegex` to a stack-only `BitSet512` Thompson-NFA supporting nested `(...)`/`(?:...)` grouping (`max_len=512`, `max_depth=8`, `max_states=512`, ReDoS-immune, ~37–39% faster regex search).
- **Stateful Context Runtime (`src/session.rs`, `src/serve.rs`):** opt-in multi-session MCP lifecycle (`zincos_session` `open`/`close`/`metrics`/`save`/`load` with `SessionManager`, `SessionLimits`, `IndexIdentity`, and `ResponseSeq`), byte-budgeted `ContextLedger` with atomic `PendingEvidence` commit and TSV persistence, and structured `DeltaEnvelope` v1 (`sid`, `envelope`, `ack_seq`, `mode`, `scope`, `requires_resync`) preserving full backward compatibility for stateless calls.
- **`RamPool` & In-Memory MCP Execution (`src/serve.rs`):** 4-repo LRU pool of `mmap`-backed `ZBND1` `RamIndex` instances with mtime auto-reload, `CompositionalCache` (`512` entries / `4 MiB`), and in-memory execution for `zincos_brief`, `zincos_ctx`, and `zincos_impact`.
- **Query Planning & Predictive Intelligence (`src/planner.rs`, `src/predict.rs`):** `plan_retrieval`, `assess_uncertainty`, `adapt_plan`, `prefetch_candidates`, `simulate_counterfactual`, and `temporal_profile`, exposed via `plan`/`prefetch` flags and `zincos_memory`, `zincos_counterfactual`, and `zincos_temporal` MCP tools (plus CLI `cf`, `temporal`, `mem`).
- **Opt-in Search & Briefing Flags:** `exact` on `zincos_brief` and `zincos_loc`, `concise` on `zincos_brief`, and `rank`/`per_file` on `zincos_grep`.
- **Longitudinal Stateful Benchmark & Certification (`docs/stateful-final-validation.md`, `docs/stateful-certification.md`, `docs/stateful-benchmark.md`, `docs/stateful-baseline.md`):** 123/123 tests covering all 20 stateful invariants; 100-turn longitudinal evaluation on `ferrum-media-center` (3 repetitions/arm) shows `C_DELTA` eliminates duplicates (`0`), preserves full state equivalence (`eq_final_keys = True`), and reduces wire bytes vs `B_FULL` (`+85.85%` `high_overlap`, `+64.21%` `low_overlap`, `+57.90%` `forced_resync`, `+16.53%` `freq_edits`).

## [1.5.1] — 2026-12-23

### Added
- **Hardened MCP & RFC 8259 JSON (`src/json.rs`):** zero-dep recursive-descent JSON parser supporting nested objects/arrays, `\uXXXX` escapes + UTF-16 surrogate pairs, depth limiting (`MAX_DEPTH=64`), and strict JSON-RPC 2.0 error codes (`-32700/-32600/-32601/-32602`).
- **Modularization (`src/grep.rs`):** extracted `grep`/`find`/`diff` and runtime AVX2 helpers from `src/tools.rs` (`3,650 → 2,528` LOC, `-30.7%`, Δ = 0.0000).
- **Cross-platform Release & CI:** added `.github/workflows/release.yml` (prebuilt Linux/macOS `x86_64`/`aarch64` `.tar.gz` + `.sha256` on tags `v*`) and `windows-latest` to `.github/workflows/ci.yml`.
- **Expanded Unit Tests (`18 → 30`):** added tests across `src/json.rs`, `src/serve.rs` (MCP fuzz + atomic `ZBND1` overwrite), `src/scan.rs` (Go/Rust/TS/Py edge cases + `ZINV3`), `src/intel.rs` (BM25F, prefix, CJK, `hist`), `src/dsl.rs`, and `src/graph.rs` (`Z2C` round-trip).
- **Peer-Review Token Evaluation (`scripts/bench_vs_rg.py`):** `n=282` stratified across 12 repos using exact `tiktoken/cl100k_base` (`Any@5k`: `81.2%` vs `2.5% rg`, `+222/-0`, Cliff's `δ=+0.9919`, Bonferroni `α=0.00556`).

### Fixed
- Fixed pre-existing UTF-8 char-boundary panic in `FlatInv3::lookup_prefix` on non-ASCII/CJK queries (`!q.is_ascii()` guard + regression test).

## [1.5.0] — 2026-12-22

### Added
- **Retrieval (`v240`):** `ZINV3` 3-field BM25F (`body`/`sym`/`path`, independent `b_f`, no `coord`), `H161–H174` (adaptive `q=0.85` q-log IDF, confidence-gated CSR expansion, `test ↔ prod` link transfer, IQLoc/BoatSE probes, Repo Memory with exponential recency decay and `1.6×` bug-fix churn, char 4-gram Jaccard basename fallback, stem substring), tuned Stage-2 `ALPHA=0.30` and `head_probe=0.15`.
- **RAM-Resident Runtime:** `ZBND1` atomic single-file bundle (`tmp + rename()`), Unix read-only `mmap` (`MappedBuf`), `OwnedFastLoc` + `FlatInv3` zero-varint postings, `serve --stdio` / `--sock` (mtime auto-reload, 256-entry cache), and shared-memory multi-thread `serve --batch --threads N`.
- **Agent Integration:** Zero-dependency MCP JSON-RPC 2.0 stdio server (`zincos mcp`) exposing `zincos_loc`, `zincos_ctx`, `zincos_sig`, `zincos_anchor`, `zincos_impact`, `zincos_grep`, and `zincos_find`.
- **Repository Standards:** Paper-grade `README.md` with Mermaid architecture diagram and 4 vector SVG figures (`scripts/gen_readme_figures.py`), MIT `LICENSE`, `CITATION.cff`, and GitHub Actions CI.

### Verified Metrics
- **SWE-bench Full (`n=2294`, exact `base_commit`):** `59.50% Any@1` (`+4.27pp`, $p=1.10\times10^{-10}$) · `85.48% Any@5` · `91.33% Any@10` · `MRR@10 0.7043` · `CLI avg_q 4.07 ms`.
- **SWE-bench Verified (`n=500`):** `61.00% / 86.00% / 92.20%` · **Lite (`n=300`):** `53.33% / 82.00% / 87.67%`.
- **Full 2,294 Batch Throughput (Ryzen 5 3500X):** `1.07s` base / **`1.03s` PGO** (`diff = 0 / 850` parity on `django__django`).

## [1.4.0] — 2026-12-21
- AVX2 32B/cycle work-stealing `g`, single-read `loc`, parallel scan (`H142`), `H062/H064/H086/H130/H133/H147/H148/H155–H157`.
- DeepSWE-113: `61.1% / 92.0% / 95.6%`, `Rec@10 46.1%`.

## [1.3.0] — 2026-12-20
- DeepSWE-113 improvements: `61.1% Any@1`, `92.0% Any@5`, `94.7% Any@10`, `45.7% Rec@10`, `2.16 ms`.

## [1.2.0] — 2026-12-20
- Full-issue `loc` protocol + probe consensus (`dqp2`, SWE-bench Full `55.23% / 82.82% / 88.97%`, `MRR 0.6685`).
- `--cascade K2` adaptive coverage, DeepSWE-113 benchmark (`92.9% Any@10`), and 31× token compression demo.

## [1.1.0] — 2026-12-20
- `Z2C + ZINV2 + NINV1`, BLUiR sub-tokens, score-aware z-norm fusion, 1-hop CSR boost (SWE-bench Full `53.5% / 79.2% / 86.9%`, `MRR 0.645`).

## [1.0.0] — 2026-12-19
- Initial release: `.gitignore`, tsconfig aliases, barrel exports, `AGG:`, `ctx --from-stdin`, `loc --coarse`.
