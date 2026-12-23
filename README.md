# Zincos

**Deterministic, zero-LLM codebase graph indexer, file/symbol localization engine, and token-compression CLI in pure Rust (`std`).**

Zincos builds a compact code dependency graph and inverted index (`ZBND1` bundle) with **zero external Cargo dependencies** (~10.7k LOC, ~1.5 MB stripped release binary, ~1.4 MB with PGO) and executes hybrid lexical-structural retrieval (`ZINV3` 3-field BM25F + Personalized PageRank + git co-change memory) in milliseconds—or sub-millisecond in RAM-resident server mode.

---

## Key Results

### 1. Official SWE-bench Evaluation (exact `base_commit`, zero LLM, zero reranker)

Evaluated on the exact `base_commit` checkout of each instance (`bench_out/v240_final_full2294.jsonl`). Full methodology, 2×2 tables, and paired exact McNemar p-values are sealed in [`bench_out/audit_report.md`](bench_out/audit_report.md).

| Split | Version | n | Any@1 | Any@5 | Any@10 | MRR@10 | CLI `avg_q` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| **Full** | `e3adbe0` | 2294 | 48.56% | 77.99% | 85.48% | 0.6110 | 5.41 ms |
| **Full** | `6d8e74a` | 2294 | 53.49% | 79.21% | 86.88% | 0.6447 | 4.36 ms |
| **Full** | `dqp2` | 2294 | 55.23% | 82.82% | 88.97% | 0.6685 | 3.97 ms |
| **Full** | `v210` | 2294 | 58.81% | 84.31% | 90.54% | 0.6961 | 5.47 ms |
| **Full** | `v230` | 2294 | 59.11% | 84.22% | 90.98% | 0.6996 | 5.13 ms |
| **Full** | **`v240`** | **2294** | **59.50%** | **85.48%** | **91.33%** | **0.7043** | **4.07 ms** |
| **Verified** | `v240` | 500 | **61.00%** | **86.00%** | **92.20%** | — | — |
| **Lite** | `v240` | 300 | **53.33%** | **82.00%** | **87.67%** | — | — |

**Paired exact McNemar (`v240` vs `dqp2`, Full `n=2294`):**
- **Any@1:** `+4.27pp` (`+162/-64`, $p = 1.10 \times 10^{-10}$)
- **Any@5:** `+2.66pp` (`+100/-39`, $p = 3.60 \times 10^{-7}$)
- **Any@10:** `+2.35pp` (`+68/-14`, $p = 1.14 \times 10^{-9}$)
- **Miss@10:** `253 → 199` (`-21.3%`)
- **By tier (`v240`):** `cited` (`n=1361`): `69.51% / 94.05% / 97.13%` · `uncited` (`n=933`): `44.91% (+5.25pp, p=1.24e-07) / 72.99% / 82.85% (+3.54pp, p=8.70e-06)`
- **Recall / All (`v240`):** `Rec@1/5/10 = 49.84% / 76.89% / 84.24%` · `All@1/5/10 = 43.90% / 69.97% / 77.59%`

### 2. Out-of-Distribution Multi-Language Benchmark (`DeepSWE-113`)

113 tasks across 92 repos (35 TS / 34 Go / 34 Python / 5 Rust / 5 JS; 106/113 feature requests without tracebacks). Evaluated with `ZINV2` cached indexes:

| Version | Any@1 | Any@5 | Any@10 | Rec@10 |
| :--- | ---: | ---: | ---: | ---: |
| `dqp2+cascade` | 61.1% | 88.5% | 92.9% | 43.3% |
| `v230` (cached `ZINV2`) | **66.4%** | **91.2%** | **92.9%** | **46.4%** |

*Token budget demo (20 stratified DeepSWE tasks, seed 42):* raw gold files = `498,914` tokens vs `zincos loc + sig` = **`16,334` tokens** (**31× compression**, 3.3% of budget).

### 3. Systems & Latency Benchmarks (AMD Ryzen 5 3500X, 6c/6t Zen 2)

RAM-resident query evaluation over cached `HEAD` `ZBND1` bundles (query-only latency, excluding `git checkout` and index build):

| Mode | Django (`n=850`) | Full (`n=2294`) | Speedup vs `stdio` 1w | Binary | Max RSS (Django) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| CLI cold (`ZBND1+mmap`, `v240`) | `~3.16 ms/q` | — | — | 1.4 MB | — |
| `serve --stdio` (1 worker) | `2.056 s` | `5.18 s` (`2.17 ms/q`) | `1.00×` | 1.5 MB | `~13.4 MB` |
| `serve --stdio` (6 workers) | `2.056 s` | `2.15 s` (`2.26 ms/q`) | `2.41×` | 1.5 MB | — |
| `serve --batch --threads 6` | **`0.399 s`** | **`1.067 s`** | **`4.85×`** | 1.5 MB | `29.7 MB` |
| PGO + `serve --stdio` (1 worker) | `2.001 s` | `5.10 s` (`2.14 ms/q`) | `1.02×` | 1.4 MB | — |
| **PGO + `serve --batch --threads 6`** | **`0.364 s`** | **`1.026 s`** | **`5.05×`** | **1.4 MB** | **`29.5 MB`** |

- **Parity:** `serve --batch` (`1t` and `6t`) produces **`diff = 0 / 850`** exact matches vs `serve --stdio` on `django__django`.
- **Cache hit latency:** `~0.016 ms/q` (256-entry query cache in `serve`).

---

## Architecture

| Module | LOC | Responsibility |
| :--- | ---: | :--- |
| `src/scan.rs` | 1,049 | Multi-language lexical/structural symbol & edge extractor (Py, TS/JS, Go, Rust, etc.) |
| `src/graph.rs` | 1,660 | Code graph construction, compact binary index (`Z2C`), and Personalized PageRank (`PPR`) |
| `src/intel.rs` | 2,016 | `ZINV3` 3-field BM25F (`body` / `sym` / `path`), `NINV1`, git co-change & Repo Memory |
| `src/dsl.rs` | 507 | Graph query DSL (`?bm25`, `*ppr`, `^k-core`, `a~b` Steiner bridge, `#hubs`, `@kind`) |
| `src/tools.rs` | 3,650 | `loc`, `ctx`, `sig`, `anchor`, `x`, `f`, `g` (runtime AVX2), `trace`, `log`, `check`, `impact` |
| `src/serve.rs` | 614 | `ZBND1` atomic single-file bundle, Unix `mmap`, RAM-resident `--stdio`, `--sock`, and `--batch` |
| `src/main.rs` | 1,195 | CLI dispatcher, flags, and exit codes (`0/1/2`) |

### Retrieval Pipeline (`loc`)
1. **3-Field BM25F (`ZINV3`):** `body` (`w=1.0, b=0.75`), `sym`/errors (`w=2.2, b=0.45`), `path` (`w=2.8, b=0.30`), `K1=1.2`.
2. **Adaptive Query Processing:** full issue text (`DQP`) with head-probe consensus (`0.15`), dynamic DF stopwording (`>0.45`), adaptive q-log IDF (`q=0.85`), 5-char prefix & stem fallback, bigram phrase boost, and entity/title probes (`H161–H174`).
3. **Graph & History Fusion:** PPR propagation over call/import/define edges, Stage-2 z-norm fusion (`ALPHA=0.30`), traceback frame boosting post-znorm, and git co-change Repo Memory with exponential recency decay.

---

## Build & Install

```bash
cargo test
cargo build --release
install -m 755 target/release/zincos ~/.local/bin/zincos
```

### Optional PGO Build (profile-guided, ~2–9% faster)

```bash
mkdir -p /tmp/zincos-pgo
RUSTFLAGS="-Cprofile-generate=/tmp/zincos-pgo" cargo build --release --target-dir /tmp/zincos-pgo-target
# Run representative workload against /tmp/zincos-pgo-target/release/zincos
llvm-profdata merge -o /tmp/zincos-pgo/merged.profdata /tmp/zincos-pgo
RUSTFLAGS="-Cprofile-use=/tmp/zincos-pgo/merged.profdata -Cllvm-args=-pgo-warn-missing-function" \
  cargo build --release --target-dir /tmp/zincos-pgo-use
```

---

## Commands

```bash
# Indexing (writes .git/zincos/idx + idx.bnd bundle + idx.hist)
zincos b [dir] [-o idx]

# Localization & Context Packing
zincos loc "<goal>" [-i idx] [-n limit] [--coarse] [--conf] [--cascade K2] [--casc-thresh f] [--seen file]
zincos ctx "<task>" | --from-stdin [-i idx] [-b tok] [--seen file] [--depth 1|2|3]
zincos sim <sym|term> [-i idx] [-n limit]
zincos q "<dsl>" [-i idx]

# Structural Reading & Editing
zincos m <file|dir> [limit] [-b tokens]
zincos sig <file...> [-b tokens] [--compact]
zincos anchor <file:line|file:sym>
zincos x <spec> [--lean] [--slice v] [--hint g] [--deps] [--seen]

# Search, Diagnostics & Memory
zincos f <pat> [dir]                                                   # path match (a|b, exit 0/1/2)
zincos g [-l|-c|-w] [--code] [-C n] [--glob p] <pat> [dir|file]        # literal search (exit 0/1/2)
zincos d [args] | impact [--topo]                                      # diff / impact + UNTESTED
zincos trace [file] [-i idx] | log [file] [-n lines]
zincos check [-i idx] -- <cmd...>                                      # OK or compact folded log+trace
zincos mem [add "<err>" "<fix>" | clear | <q>]
zincos s [-i idx] | gain

# RAM-Resident Server & Batch Mode (JSONL)
zincos serve [-i idx] --stdio
zincos serve [-i idx] --sock /tmp/zincos.sock [--idle-sec N]
zincos serve [-i idx] --batch queries.jsonl [--threads 6]
```

**DSL Operators:** `?bm25[:n]` · `*query[:n]` (PPR) · `^n` (k-core) · `!id` (neighbors) · `>id[:d]` (out BFS) · `<id[:d]` (in BFS) · `a~b[~c]` (shortest path / Steiner bridge) · `#n` (PageRank hubs) · `@K[:n]` (kind filter).
**Kinds:** `F` file · `C` class/struct · `f` fn · `t` type/enum · `m` md · `v` val.
**Edges:** `>` call · `i` import · `e` extend · `d` define · `x` export.

### Optional Stage-2 Reranker Pipe
The Rust core stays strictly zero-dependency. External rerankers can be piped cleanly:
```bash
zincos loc "<goal>" -n 30 --json | python3 scripts/rerank_pipe.py [--cmd "..."] [--top 10]
```

---

## Methodology, Safety & Limitations

- **Official vs Fast A/B Evaluation:** All headline metrics above come from exact `base_commit` checkouts (`bench_out/audit_report.md`). [`bench_out/eval_full_ram.py`](bench_out/eval_full_ram.py) uses cached `HEAD` `ZBND1` indexes purely for rapid A/B hypothesis screening (~2.1 s across 2,294 cases); `103/2294` (`4.49%`) SWE-bench gold files no longer exist at `HEAD`, so `HEAD` scores must never be reported as official numbers.
- **Unsafe Code Disclosure:** This branch does **not** claim `0 unsafe`. Isolated `unsafe` blocks exist in:
  1. `src/serve.rs::MappedBuf` — Unix read-only `mmap`/`munmap` (`write_bundle` writes to a temp file and performs atomic `fs::rename()` to prevent `SIGBUS` on live mappings).
  2. `src/tools.rs` — runtime-dispatched AVX2 helpers (`find_ci_ascii_avx2`, `count_newlines_avx2`).
  3. `src/main.rs` — single localized call.
- **Hardware Note:** `RUSTFLAGS="-C target-cpu=native"` was benchmarked on Zen 2 and found **5.9% slower** (`5.48s` vs `5.17s`) due to loop unrolling on short branchy loops; default release flags are recommended.
- **Non-Goals:** No neural embeddings, no LLM calls, and no GPU requirements in the core binary.

## Reproducibility & Research Log

- Sealed audit & McNemar tables: [`bench_out/audit_report.md`](bench_out/audit_report.md)
- Hypotheses ledger (accepted & rejected): [`docs/hypotheses_150.md`](docs/hypotheses_150.md)
- Official `v240` predictions: [`bench_out/v240_final_full2294.jsonl`](bench_out/v240_final_full2294.jsonl)
- Fast RAM evaluator: [`bench_out/eval_full_ram.py`](bench_out/eval_full_ram.py)

## References & Theoretical Foundations

Zincos synthesizes deterministic techniques from Information Retrieval, Software Engineering, and recent Code Localization literature (full acceptance/rejection ledger in [`docs/hypotheses_150.md`](docs/hypotheses_150.md)):

### Classic IR & Mining Software Repositories
- **BM25F:** Robertson, Zaragoza, & Taylor (CIKM 2004) — *Simple BM25 Extension to Multiple Weighted Fields*. Basis for `ZINV3` 3-field scoring (`body`, `sym`, `path` with independent length normalization `b_f`).
- **BLUiR:** Saha, Lease, Khurshid, & Perry (ASE 2013) — *Improving Bug Localization Using Structured Information Retrieval*. Basis for AST/declaration-weighted indexing (`2×` on definitions/signatures and error literals).
- **Co-Change Graph:** Zimmermann, Weißgerber, Diehl, & Zeller (ICSE 2004) — *Mining Version Histories to Guide Software Changes*. Basis for git co-change coupling in `idx.hist` (excluding large formatting commits).

### Code Localization, Graph Propagation & Repository Memory
- **Agentless:** Xia et al. (2024) — *Agentless: Demystifying LLM-based Software Engineering Agents*. Basis for hierarchical localization (`file → ranked symbol → line`).
- **BRaIn:** (ICPC 2025) — Basis for issue sectioning (`weighted_query_tokens`: title, code/error blocks, boilerplate downweighting).
- **SASR / LLMLoc:** (2025) — Basis for issue-template stopword filtering (`H025`) and multi-language stack-trace extractors (Go `goroutine` / Rust `panicked at`).
- **IQLoc:** (arXiv, Oct 2025 / Mar 2026) — Basis for IDF-based query reduction probe (`H167`, top-10 IDF terms on long issues).
- **BoatSE / Reformulate-Retrieve-Localize:** (arXiv, Dec 2025) — Basis for code-entity-only probe (`H168`, identifiers, backticks, flags, errors separated from prose).
- **SweRank:** (ICLR 2026) — Basis for exception-literal weighting (`H008`) and local symbol-level BM25 ranking (`H088`).
- **Repo Memory:** Wang et al. (ICLR 2026) — Basis for semantic commit-message tokens, exponential recency decay `exp(-idx/250)`, and bug-fix churn multiplier (`H165`, `H166`).
- **LARGER:** (arXiv, May 2026) — Basis for confidence-gated CSR graph expansion (`H162`) and `test ↔ prod` link transfer (`H163`).
- **Adaptive $q$-log IDF & Sparse n-grams:** (2025–2026) — Basis for $q$-log RSJ-IDF deformation (`q=0.85`, `H161`) and Luxical-style character 4-gram Jaccard basename fallback (`H171`).
- **RepoFuse & Aider RepoMap:** Analogy retrieval (`sim`) and Personalized PageRank (Forward Push PPR) over flat CSR code graphs (`Z2C`, `H053`).

### Context Packing & Benchmarks
- **Lost in the Middle:** Liu et al. (TACL 2024) — Basis for U-shape context packing in `ctx` (`H122`).
- **ACON / Sawtooth Context:** (ICML 2026) — Basis for session-aware `--seen` deduplication in `ctx`/`loc` (`H128`).
- **SWE-Explore:** (2026) — Basis for line-budget evaluation (`Recall@LineBudget`) in `bench_out/error_taxonomy.py` (`H158`).
- **SWE-bench:** Jimenez et al. (ICLR 2024) — Primary evaluation suite (`Full n=2294`, `Verified n=500`, `Lite n=300`).
- **DeepSWE:** Datacurve AI (`datacurve-ai/deep-swe`) — Out-of-distribution multi-language benchmark (`DeepSWE-113`).

> *Evaluated and explicitly rejected in our benchmarks (not enabled in `v240`):* BM25+ (`Lv & Zhai, CIKM 2011`, `H006`), RM3/PRF (`Lavrenko & Croft, 2001`, `H020/H021`), CoSIL 2-phase PPR (`ASE/arXiv Oct 2025`, `H164`), and ListNet gradient re-weighting over `ZINV3`.

## Citation

```bibtex
@software{zincos2026,
  author  = {Lima, Rodrigues},
  title   = {Zincos: Deterministic Zero-LLM Codebase Graph Indexer and Localization Engine},
  year    = {2026},
  version = {1.4.0},
  url     = {https://github.com/Rodriguesmath/Zincos}
}
```

## License

MIT
