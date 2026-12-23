<div align="center">

# `zincos`

### Deterministic Codebase Graph Indexing & Hybrid Localization

**Zero LLMs · Zero GPUs · Zero External Crates · Pure Rust (`std`)**

`59.50% Any@1` · `91.33% Any@10` (SWE-bench Full) · `31×` fewer tokens · `1.03s` for all 2,294 queries (`PGO + batch 6t`)

[![Version](https://img.shields.io/badge/version-1.5.0-2563eb.svg)](Cargo.toml)
[![Dependencies](https://img.shields.io/badge/crates-0_external-0d9488.svg)](Cargo.toml)
[![SWE-bench Full](https://img.shields.io/badge/SWE--bench_Full-59.50%25_%401_%7C_91.33%25_%4010-d97706.svg)](bench_out/audit_report.md)
[![DeepSWE-113](https://img.shields.io/badge/DeepSWE--113-66.4%25_%401_%7C_92.9%25_%4010-4f46e5.svg)](bench_out/audit_report.md)
[![Binary](https://img.shields.io/badge/binary-~1.4_MB_(PGO)-64748b.svg)](#6-quickstart--usage)
[![License: MIT](https://img.shields.io/badge/License-MIT-64748b.svg)](#license)

[Abstract](#abstract) · [Architecture](#architecture) · [Results](#1-swe-bench-evaluation--progression) · [Systems](#4-systems-performance--scaling) · [Quickstart](#6-quickstart--usage) · [References](#8-references--theoretical-foundations) · [Citation](#9-citation)

</div>

```console
$ zincos b .
N288 E607 F23 16700B 15ms

$ zincos loc "atomic ZBND1 bundle mmap serve batch" -n 3
src/serve.rs -> f:bundle_path_for@16, f:write_bundle@25, C:BundleSpans@62, f:mmap@107, f:serve_batch_file@454
src/main.rs  -> f:restore_sigpipe@19, f:signal@21, f:default_build_idx@29, f:default_read_idx@37, f:main@46
src/tools.rs -> f:gain_path@18, f:log_gain@26, f:show_gain@46, f:cmd_map@110, f:is_low_entropy_comment@188
```

---

## Abstract

Coding agents spend a disproportionate fraction of their token budget and wall-clock latency simply locating the right files and symbols before editing a single line of code. Existing solutions rely on expensive iterative LLM exploration or dense neural embedding pipelines requiring GPUs, external vector databases, and non-deterministic rerankers.

**Zincos** investigates how far a **100% deterministic, zero-LLM, zero-GPU, zero-dependency** Rust engine (`std` only, ~10.7k LOC, ~1.4–1.5 MB binary) can push repository localization and context compression. By combining a 3-field BM25F inverted index (`ZINV3`), adaptive issue-level query processing (`DQP` + entity/IDF probes), confidence-gated Personalized PageRank over a flat CSR code graph (`Z2C`), and git co-change memory with exponential recency decay, Zincos achieves **59.50% Any@1 / 85.48% Any@5 / 91.33% Any@10 (MRR@10 0.7043)** on exact-`base_commit` **SWE-bench Full (`n=2294`)**—improving **+4.27pp Any@1 ($p = 1.10 \times 10^{-10}$)** and **+5.25pp on uncited issues ($p = 1.24 \times 10^{-7}$)** over our prior `dqp2` baseline. In RAM-resident shared-memory batch mode (`ZBND1` + `mmap` + `std::thread::scope`), Zincos evaluates all **2,294** SWE-bench Full queries in **1.07s** (**1.03s** with PGO) with bit-for-bit ranking parity (`diff = 0/850` on `django__django`).

### Key Contributions
1. **High-Recall Deterministic Localization:** `ZINV3` 3-field BM25F + `DQP` + `H161–H174` + Repo Memory reaches **91.33% Any@10** on SWE-bench Full and **61.00% Any@1 / 92.20% Any@10** on SWE-bench Verified without any LLM or reranker.
2. **31× Agent Token Compression:** Combining `zincos loc` and signature extraction (`sig --compact`) reduces the starting-point token budget on a stratified `DeepSWE-113` sample from **498,914** raw tokens to **16,334** tokens (3.3%).
3. **Sub-Millisecond RAM-Resident Architecture:** Atomic single-file bundle (`ZBND1`), read-only Unix `mmap`, uncompressed `FlatInv3` postings, and scoped multi-thread batch execution cut `django__django` (`n=850`) from **2.06s** (`stdio`) to **0.364s** (`PGO + batch 6t`, **5.50×** speedup on 6 physical cores).

---

## Architecture

```mermaid
flowchart LR
    subgraph Input["Repository Input"]
        SRC["Source Files\n(Py, TS/JS, Go, Rs, …)"]
        GIT["Git History\n(Commits & Co-change)"]
    end

    subgraph Build["Indexing (zincos b)"]
        SCAN["src/scan.rs\nAST-lite Symbols & Edges"]
        GRAPH["src/graph.rs\nFlat CSR Graph (Z2C)"]
        INTEL["src/intel.rs\nZINV3 BM25F + NINV1 + Hist"]
        BND[("ZBND1 Atomic Bundle\nidx.bnd (tmp+rename)")]
    end

    subgraph Runtime["Zero-Copy RAM Runtime (src/serve.rs)"]
        MMAP["Unix RO mmap\nMappedBuf"]
        RAM["OwnedFastLoc + FlatInv3\n(immutable, shared)"]
        SCRATCH["Private RamScratch\n(gen-stamped PPR)"]
    end

    subgraph Interfaces["Agent & CLI Interfaces"]
        CLI["CLI\nloc · ctx · sig · x · g · f"]
        STDIO["serve --stdio / --sock\nJSONL (~0.97ms MISS, 16µs HIT)"]
        BATCH["serve --batch --threads N\nstd::thread::scope"]
    end

    SRC --> SCAN --> GRAPH --> BND
    SRC --> INTEL --> BND
    GIT --> INTEL
    BND --> MMAP --> RAM --> SCRATCH
    SCRATCH --> CLI
    SCRATCH --> STDIO
    SCRATCH --> BATCH
```

| Module | LOC | Responsibility |
| :--- | ---: | :--- |
| [`src/scan.rs`](src/scan.rs) | 1,049 | Multi-language symbol, signature, and edge extractor (Py, TS/JS, Go, Rust, etc.) |
| [`src/graph.rs`](src/graph.rs) | 1,660 | Code graph construction, compact binary CSR (`Z2C`), and Forward Push PPR |
| [`src/intel.rs`](src/intel.rs) | 2,016 | `ZINV3` 3-field BM25F (`body` / `sym` / `path`), `NINV1`, git co-change & Repo Memory |
| [`src/dsl.rs`](src/dsl.rs) | 507 | Composable graph DSL (`?bm25`, `*ppr`, `^k-core`, `a~b` Steiner bridge, `#hubs`, `@kind`) |
| [`src/tools.rs`](src/tools.rs) | 3,650 | `loc`, `ctx`, `sig`, `anchor`, `x`, `f`, `g` (runtime AVX2), `trace`, `log`, `check`, `impact` |
| [`src/serve.rs`](src/serve.rs) | 614 | `ZBND1` atomic bundle, Unix `mmap`, RAM-resident `--stdio`, `--sock`, and `--batch` |
| [`src/main.rs`](src/main.rs) | 1,195 | CLI dispatcher, flags, and Unix exit codes (`0/1/2`) |

---

## 1. SWE-bench Evaluation & Progression

All headline numbers are measured on the **exact `base_commit` checkout** of each instance (zero LLM, zero neural reranker, zero GPU). Full 2×2 contingency tables, Wilson 95% intervals, and exact paired McNemar tests are sealed in [`bench_out/audit_report.md`](bench_out/audit_report.md).

<p align="center">
  <img src="docs/figures/fig1_progression.svg" alt="Figure 1: SWE-bench Full progression and tiered lift" width="100%"/>
</p>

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

**Statistical Significance (`v240` vs `dqp2`, Full `n=2294`, paired exact McNemar):**
- **Any@1:** `+4.27pp` (`+162 / -64`, $p = 1.101 \times 10^{-10}$) · **Any@5:** `+2.66pp` (`+100 / -39`, $p = 3.597 \times 10^{-7}$) · **Any@10:** `+2.35pp` (`+68 / -14`, $p = 1.135 \times 10^{-9}$)
- **Miss@10 reduced by 21.3%** (`253 → 199`) · **Rec@1/5/10:** `49.84% / 76.89% / 84.24%` · **All@1/5/10:** `43.90% / 69.97% / 77.59%`
- **Hard tier (`uncited`, `n=933`):** Any@1 jumps **`39.66% → 44.91%`** (`+5.25pp`, $p = 1.24 \times 10^{-7}$); Any@10 reaches **`82.85%`** (`+3.54pp`, $p = 8.70 \times 10^{-6}$).

---

## 2. Cross-Repository & Out-of-Distribution Generalization

<p align="center">
  <img src="docs/figures/fig2_repo_breakdown.svg" alt="Figure 2: Per-repository SWE-bench Full v240 breakdown" width="100%"/>
</p>

To verify that gains are not overfit to Python or SWE-bench issue templates, we evaluated on **DeepSWE-113** (`datacurve-ai/deep-swe`): 113 tasks across **92 unseen repositories** in 5 languages (35 TS / 34 Go / 34 Python / 5 Rust / 5 JS), where **106/113** tasks are feature requests without stack traces:

| Benchmark / Version | Any@1 | Any@5 | Any@10 | Rec@10 |
| :--- | ---: | ---: | ---: | ---: |
| `6d8e74a` (600-char / 24-token query) | 49.6% | 79.6% | 83.2% | 39.1% |
| `dqp2+cascade` (full-text + probe consensus) | 61.1% | 88.5% | 92.9% | 43.3% |
| **`v230` (cached `ZINV2`)** | **66.4%** | **91.2%** | **92.9%** | **46.4%** |

---

## 3. Token Compression for Coding Agents

<p align="center">
  <img src="docs/figures/fig4_token_budget.svg" alt="Figure 4: Token budget compression across 5 languages" width="100%"/>
</p>

On a deterministic stratified sample (seed=42, 4 tasks per language) from `DeepSWE-113`, replacing raw reads of the gold files with `zincos loc` + `zincos sig` shrinks the agent's initial context from **498,914** tokens to **16,334** tokens (**30.5× / ~31× compression**, median **2.4%** of raw cost). This is a conservative lower bound—it does not even count wasted reads of wrong files during unguided exploration.

### Head-to-Head vs `ripgrep` & Peer-Review Token Evaluation (`n=282`, `tiktoken/cl100k_base`)

Reproducible via `uv run --with tiktoken python3 scripts/bench_vs_rg.py --per-repo 25 --seed 42` (raw per-task log: [`bench_out/token_eval_vs_rg.jsonl`](bench_out/token_eval_vs_rg.jsonl)). Up to 25 random tasks per repo across all 12 SWE-bench repositories (`seed=42`, all gold files present at `HEAD`). `rg` receives the top-5 extracted code identifiers/keywords in a single OR query (`--glob !*.md --glob !*.rst --glob !docs/**`). **Multiple-testing correction:** Bonferroni $\alpha = 0.05 / 9 = 0.00556$ (all tests below pass by $>30$ orders of magnitude).

#### Retrieval Accuracy & Latency
| Method | Any@1 | Any@3 | Any@5 | Any@10 | MRR@10 | Mean ms | Median ms | p90 ms |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rg -l` (naive order) | 0.7% | 2.5% | 5.7% | 12.8% | 0.0319 | 10.81 | 10.31 | 17.01 |
| `rg -c` (count-ranked) | 6.0% | 23.4% | 34.4% | 47.9% | 0.1745 | 10.81 | 10.31 | 17.01 |
| **`zincos v1.5.0` (RAM)** | **59.2%** | **81.2%** | **88.3%** | **94.7%** | **0.7194** | **2.13** | **2.11** | **3.22** |

*Exact two-sided McNemar (`zincos` vs `rg -c`):* Any@1 `+152/-2` ($p = 1.05 \times 10^{-42}$) · Any@3 `+164/-1` ($p = 7.10 \times 10^{-48}$) · Any@5 `+155/-3` ($p = 3.60 \times 10^{-42}$) · Any@10 `+134/-2` ($p = 2.14 \times 10^{-37}$) · **`5.1×` faster** mean latency.

#### Equal Fixed Token Budget (`cl100k_base` hard ceiling for BOTH methods)
| Hard Budget | `rg -c` raw `Any@B` | `zincos loc+sig` `Any@B` | Delta | McNemar (+/-) | p-value |
| ---: | ---: | ---: | ---: | :---: | ---: |
| **2,000 tok** | 0.7% (`2/282`) | **62.4%** (`176/282`) | **+61.7pp** | `+174 / -0` | $8.35 \times 10^{-53}$ |
| **5,000 tok** | 2.5% (`7/282`) | **81.2%** (`229/282`) | **+78.7pp** | `+222 / -0` | $2.97 \times 10^{-67}$ |
| **10,000 tok** | 4.3% (`12/282`) | **90.1%** (`254/282`) | **+85.8pp** | `+242 / -0` | $2.83 \times 10^{-73}$ |

#### Token Economics (`tiktoken/cl100k_base`, exact BPE)
| Phase / Method | Mean | Median | IQR | p90 | Total (`n=282`) | \$/1k tasks (`$3/1M`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| Discovery: `rg -c` list | 3,735 | 1,633 | 693–5,035 | 9,940 | 1,053,379 | `$11.21` |
| Discovery: `zincos loc` | **78** | **77** | 73–85 | **96** | **22,135** | **`$0.24`** |
| Entry: `rg -c` list + top-3 raw | 75,126 | 56,398 | 32,082–118,060 | 138,128 | 21,185,539 | `$225.38` |
| Entry: **`zincos loc + sig3`** | **4,006** | **3,104** | 1,629–4,957 | **9,096** | **1,129,773** | **`$12.02`** |
| Oracle: gold raw files | 16,773 | 10,605 | 5,735–18,141 | 31,293 | 4,730,087 | `$50.32` |
| Oracle: gold `sig --compact` | **1,610** | **910** | 505–1,924 | **2,962** | **454,155** | **`$4.83`** |

- **Paired tests, Effect Size (Cliff's $\delta$) & 10,000-resample Bootstrap 95% CI:**
  - **Entry (`rg+top3` vs `zincos loc+sig3`):** **`18.8×`** (`-94.7%` total) · paired median **`94.9%`** **[95% CI: `94.2%`, `95.3%`]** · Wilcoxon $z = 14.56, p = 5.39 \times 10^{-48}$ · **Cliff's $\delta = +0.9919$ (*large*)**.
  - **Oracle (`gold raw` vs `gold sig --compact`):** **`10.4×`** (`-90.4%` total) · paired median **`90.3%`** **[95% CI: `89.4%`, `90.7%`]** · Wilcoxon $z = 14.56, p = 5.38 \times 10^{-48}$ · **Cliff's $\delta = +0.8628$ (*large*)**.
- **Effective tokens per successful `Hit@3` (`total / hits@3`):** `rg -c` **`320,993 tok/hit`** (`66/282`) vs `zincos` **`4,934 tok/hit`** (`229/282`) (**`65.1×`**).
- **Stratified by repository scale (`Entry`, `cl100k_base`):** Small (3 repos, `n=57`): **`14.9×`** (`-93.3%`, Hit@3 `91.2%` vs `38.6%`) · Medium (4 repos, `n=100`): **`15.1×`** (`-93.4%`, `76.0%` vs `15.0%`) · **Large (5 repos, `n=125`): `23.7×`** (`-95.8%`, `80.8%` vs `23.2%`).

> *Methodological caveats:* (1) `rg` is evaluated in a single automated OR query rather than an interactive multi-turn agent; (2) cached `HEAD` indexes restrict sampling to tasks whose gold files exist at `HEAD`—official exact-`base_commit` localization metrics remain in Section 1; (3) `$/1k tasks` uses an illustrative `$3.00 / 1M` input-token rate.

---

## 4. Systems Performance & Scaling

<p align="center">
  <img src="docs/figures/fig3_systems_latency.svg" alt="Figure 3: Systems latency and multi-thread scaling" width="100%"/>
</p>

Moving from cold CLI invocations to a RAM-resident `ZBND1` bundle with uncompressed `FlatInv3` postings and scoped multi-thread workers removes process-spawn, I/O, and varint-decode bottlenecks:

| Mode | Django (`n=850`) | Full (`n=2294`) | Speedup vs `stdio` 1w | Binary | Max RSS (Django) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| CLI cold (`ZBND1+mmap`) | `~3.16 ms/q` | — | — | 1.4 MB | — |
| `serve --stdio` (1 worker) | `2.056 s` | `5.18 s` (`2.17 ms/q`) | `1.00×` | 1.5 MB | `~13.4 MB` |
| `serve --stdio` (6 workers) | `2.056 s` | `2.15 s` (`2.26 ms/q`) | `2.41×` | 1.5 MB | — |
| `serve --batch --threads 6` | **`0.399 s`** | **`1.067 s`** | **`4.85×`** | 1.5 MB | `29.7 MB` |
| PGO + `serve --stdio` (1 worker) | `2.001 s` | `5.10 s` (`2.14 ms/q`) | `1.02×` | 1.4 MB | — |
| **PGO + `serve --batch --threads 6`** | **`0.364 s`** | **`1.026 s`** | **`5.05×`** | **1.4 MB** | **`29.5 MB`** |

- **Exact Parity:** `serve --batch` (`1t` and `6t`) yields **`diff = 0 / 850`** exact matches against `serve --stdio` on `django__django`.
- **Cache Hit Latency:** `~0.016 ms/q` via the 256-entry query cache inside `serve`.
- **Hardware Observation:** On Zen 2 (Ryzen 5 3500X), `RUSTFLAGS="-C target-cpu=native"` was **5.9% slower** (`5.48s` vs `5.17s`) due to aggressive loop unrolling on short branchy loops; default release flags (optionally with PGO) are strictly preferred.

---

## 5. Method & Retrieval Pipeline

1. **Three-Field BM25F (`ZINV3`):** Independent field weights and length normalization across `body` (`w=1.0, b=0.75`), `sym`/error literals (`w=2.2, b=0.45`), and `path` (`w=2.8, b=0.30`), with `K1=1.2` and no coordination factor (`coord` retained only in `ZINV2`).
2. **Adaptive Query Processing:** Full-issue query (`DQP`) with head-probe consensus (`0.15`), issue sectioning (`BRaIn`), dynamic DF stopwording (`>0.45`), $q$-log RSJ-IDF deformation (`q=0.85`), 5-char prefix and char 4-gram Jaccard basename fallback (`H171`), bigram phrase boost, and dedicated entity/IDF probes (`IQLoc` / `BoatSE`).
3. **Graph Propagation & Repo Memory:** Confidence-gated CSR expansion (`LARGER`, `top >= 0.70`), `test ↔ prod` link transfer (`+0.04`), Forward Push PPR fused via Stage-2 z-normalization (`ALPHA=0.30`), traceback frame boost post-znorm, and git co-change history with exponential recency decay (`exp(-idx/250)`) and `fix`/`bug` churn weighting (`1.6×`).

> **Negative Results (Tested & Rejected):** BM25+ (`delta=0.5`) + `log-TF` (`-3.33pp @1`), RM3/PRF (even guarded, `-0.8pp @5`), CoSIL 2-phase PPR (`0.00pp`, `+0.21ms/q`), ListNet gradient re-weighting over `ZINV3` (overfit hold-out MRR), and god-hub damping (`-1.8pp @1` on DeepSWE). Full log in [`docs/hypotheses_150.md`](docs/hypotheses_150.md).

---

## 6. Quickstart & Usage

### Build & Install

```bash
cargo test
cargo build --release
install -m 755 target/release/zincos ~/.local/bin/zincos
```

<details>
<summary><b>Optional PGO Build (profile-guided, −1.5% to −8.8% latency, ~1.4 MB)</b></summary>

```bash
mkdir -p /tmp/zincos-pgo
RUSTFLAGS="-Cprofile-generate=/tmp/zincos-pgo" cargo build --release --target-dir /tmp/zincos-pgo-target
# Run representative workload using /tmp/zincos-pgo-target/release/zincos
llvm-profdata merge -o /tmp/zincos-pgo/merged.profdata /tmp/zincos-pgo
RUSTFLAGS="-Cprofile-use=/tmp/zincos-pgo/merged.profdata -Cllvm-args=-pgo-warn-missing-function" \
  cargo build --release --target-dir /tmp/zincos-pgo-use
```

</details>

### Core Commands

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
zincos f <pat> [dir]                                             # path match (a|b, exit 0/1/2)
zincos g [-l|-c|-w] [--code] [-C n] [--glob p] <pat> [dir|file]  # literal search (exit 0/1/2)
zincos d [args] | impact [--topo]                                # diff / impact + UNTESTED
zincos trace [file] [-i idx] | log [file] [-n lines]
zincos check [-i idx] -- <cmd...>                                # OK or compact folded log+trace
zincos mem [add "<err>" "<fix>" | clear | <q>]
zincos s [-i idx] | gain

# RAM-Resident Server & Multi-Thread Batch (JSONL)
zincos serve [-i idx] --stdio
zincos serve [-i idx] --sock /tmp/zincos.sock [--idle-sec N]
zincos serve [-i idx] --batch queries.jsonl [--threads 6]

# Agent Integration (MCP stdio JSON-RPC 2.0 + instruction snippet + self-eval)
zincos mcp [-i idx]                                              # tools: loc, ctx, sig, anchor, impact, grep, find
zincos init claude|gemini [--print]                              # CLAUDE.md / GEMINI.md rule snippet
zincos eval <cases.jsonl> [-i idx]                               # local Any@K / MRR self-check
```

<details>
<summary><b>MCP Client Configuration (Claude Code / Gemini CLI / Cursor / Antigravity)</b></summary>

```json
{
  "mcpServers": {
    "zincos": {
      "command": "zincos",
      "args": ["mcp"]
    }
  }
}
```

</details>

**DSL Operators:** `?bm25[:n]` · `*query[:n]` (PPR) · `^n` (k-core) · `!id` (neighbors) · `>id[:d]` (out BFS) · `<id[:d]` (in BFS) · `a~b[~c]` (shortest path / Steiner bridge) · `#n` (PageRank hubs) · `@K[:n]` (kind filter).
**Kinds:** `F` file · `C` class/struct · `f` fn · `t` type/enum · `m` md · `v` val · **Edges:** `>` call · `i` import · `e` extend · `d` define · `x` export.

*Optional zero-dep-preserving Stage-2 reranker pipe:*
```bash
zincos loc "<goal>" -n 30 --json | python3 scripts/rerank_pipe.py [--cmd "..."] [--top 10]
```

---

## 7. Safety, Limitations & Reproducibility

- **Official vs Fast A/B Evaluation:** All headline metrics come from exact `base_commit` checkouts. [`bench_out/eval_full_ram.py`](bench_out/eval_full_ram.py) evaluates cached `HEAD` `ZBND1` indexes (~2.1 s for 2,294 cases) strictly for rapid relative A/B screening; `103/2294` (`4.49%`) gold files differ at `HEAD`, so `HEAD` scores must never be reported as official numbers.
- **Explicit `unsafe` Disclosure:** This branch does **not** claim `0 unsafe`. Isolated blocks exist in:
  1. [`src/serve.rs`](src/serve.rs) (`MappedBuf`) — Unix read-only `mmap`/`munmap`; `write_bundle` writes to a temp file and commits via atomic `fs::rename()` to prevent `SIGBUS` on live mappings.
  2. [`src/tools.rs`](src/tools.rs) — runtime-dispatched AVX2 helpers (`find_ci_ascii_avx2`, `count_newlines_avx2`).
  3. [`src/main.rs`](src/main.rs) — single localized call.
- **Reproducing Figures & Audits:**
  - Sealed audit report: [`bench_out/audit_report.md`](bench_out/audit_report.md)
  - Official `v240` predictions: [`bench_out/v240_final_full2294.jsonl`](bench_out/v240_final_full2294.jsonl)
  - Hypotheses ledger (accepted & rejected): [`docs/hypotheses_150.md`](docs/hypotheses_150.md)
  - Regenerate all SVG figures: `python3 scripts/gen_readme_figures.py`

---

## 8. References & Theoretical Foundations

### Classic IR & Mining Software Repositories
- **BM25F:** Robertson, Zaragoza, & Taylor (CIKM 2004) — *Simple BM25 Extension to Multiple Weighted Fields*.
- **BLUiR:** Saha, Lease, Khurshid, & Perry (ASE 2013) — *Improving Bug Localization Using Structured Information Retrieval*.
- **Co-Change Graph:** Zimmermann, Weißgerber, Diehl, & Zeller (ICSE 2004) — *Mining Version Histories to Guide Software Changes*.

### Code Localization, Graph Propagation & Repository Memory
- **Agentless:** Xia et al. (2024) — *Agentless: Demystifying LLM-based Software Engineering Agents*.
- **BRaIn:** (ICPC 2025) — Issue sectioning & structured query weighting.
- **SASR / LLMLoc:** (2025) — Issue-template stopword filtering and Go/Rust stack-trace extraction.
- **IQLoc:** (arXiv, Oct 2025 / Mar 2026) — IDF-based query reduction probe.
- **BoatSE / Reformulate-Retrieve-Localize:** (arXiv, Dec 2025) — Code-entity-only retrieval probe.
- **SweRank:** (ICLR 2026) — Exception-literal weighting and local symbol BM25 ranking.
- **Repo Memory:** Wang et al. (ICLR 2026) — Semantic commit-message tokens, recency decay, and bug-fix churn.
- **LARGER:** (arXiv, May 2026) — Confidence-gated CSR graph expansion and `test ↔ prod` transfer.
- **Adaptive $q$-log IDF & Sparse n-grams:** (2025–2026) — $q$-log RSJ-IDF deformation and Luxical-style 4-gram Jaccard fallback.
- **RepoFuse & Aider RepoMap:** Analogy retrieval and Forward Push PPR over code graphs.

### Context Packing & Benchmarks
- **Lost in the Middle:** Liu et al. (TACL 2024) — U-shape context packing (`ctx`).
- **ACON / Sawtooth Context:** (ICML 2026) — Session-aware `--seen` deduplication.
- **SWE-Explore:** (2026) — `Recall@LineBudget` evaluation (`bench_out/error_taxonomy.py`).
- **SWE-bench:** Jimenez et al. (ICLR 2024) — `Full n=2294`, `Verified n=500`, `Lite n=300`.
- **DeepSWE:** Datacurve AI (`datacurve-ai/deep-swe`) — `DeepSWE-113` multi-language benchmark.

---

## 9. Citation

```bibtex
@software{zincos2026,
  author  = {Lima, Rodrigues},
  title   = {Zincos: Deterministic Zero-LLM Codebase Graph Indexer and Localization Engine},
  year    = {2026},
  version = {1.5.0},
  url     = {https://github.com/Rodriguesmath/zincos}
}
```

## License

MIT
