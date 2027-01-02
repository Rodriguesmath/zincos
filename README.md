<p align="center">
  <img src="docs/figures/hero_banner.svg" alt="zincos v1.6.3 — Deterministic Graph-Lexical Code Localization" width="100%"/>
</p>

<div align="center">

[![Version](https://img.shields.io/badge/version-1.7.0-2563eb.svg)](Cargo.toml)
[![Dependencies](https://img.shields.io/badge/crates-0_external-0d9488.svg)](Cargo.toml)
[![SWE-bench Full](https://img.shields.io/badge/SWE--bench_Full-59.50%25_%401_%7C_91.33%25_%4010-d97706.svg)](bench_out/audit_report.md)
[![DeepSWE-113](https://img.shields.io/badge/DeepSWE--113-61.9%25_%401_%7C_94.7%25_%4010-4f46e5.svg)](bench_out/deepswe113/results_v151_zinv3.jsonl)
[![Token Budget](https://img.shields.io/badge/Any%405k_tok-81.2%25_vs_2.5%25_(rg)-0d9488.svg)](bench_out/token_eval_vs_rg.jsonl)
[![CI](https://github.com/Rodriguesmath/zincos/actions/workflows/ci.yml/badge.svg)](https://github.com/Rodriguesmath/zincos/actions/workflows/ci.yml)
[![License: MIT](https://img.shields.io/badge/License-MIT-64748b.svg)](LICENSE)

[Abstract](#abstract) · [AIX](#aix--ai-experience-not-developer-experience) · [Research Questions](#1-problem-statement--research-questions) · [Methodology](#2-development--experimental-methodology) · [Formulation](#3-system-architecture--algorithmic-formulation) · [Results](#4-empirical-evaluation) · [Threats to Validity](#5-threats-to-validity--limitations) · [Repository Map](#6-repository-map) · [Reproduction](#7-artifact-reproduction-guide) · [References](#9-references)

</div>

```console
$ zincos b .
N288 E607 F23 16700B 15ms

$ zincos loc "atomic ZBND1 bundle mmap serve batch" -n 3
src/serve/bundle.rs -> f:bundle_path_for@12, f:write_bundle@21, C:BundleSpans@79, f:parse_bundle_spans@86, f:mmap@124
src/serve/mod.rs
src/serve/daemon.rs -> f:json_esc_local@8, f:handle_line@13, f:serve_stdio@48, f:serve_batch_file@69, f:serve_unix@134
```

---

## Install

Linux (x86_64, aarch64) and Windows (x86_64). macOS is not supported; build from source there.

```bash
# Linux: download the release tarball, verify its SHA-256, install to ~/.local/bin
curl -fsSL https://github.com/Rodriguesmath/zincos/releases/latest/download/install.sh | sh
```

```powershell
# Windows: same contract, PowerShell 5.1 compatible
iwr -useb https://github.com/Rodriguesmath/zincos/releases/latest/download/install.ps1 | iex
```

```bash
# From source (Rust 1.88+, no external crates)
cargo install --path . --locked      # or: cargo build --release --locked
```

```bash
# Container (non-root, index under /idx)
docker build -t zincos . && docker run --rm -v "$PWD:/work" -v zincos-idx:/idx zincos loc "session token verification"
```

Then check the installation before trusting an answer:

```console
$ zincos doctor
DOCTOR
[ok  ] version  1.7.0 (index schema v1.7.0)
[ok  ] index    .git/zincos/idx -> N2119 E5606 F211, 137851B, 5h ago
...
verdict: 6 ok, 1 warn, 0 fail
next: usable now -- `zincos m` for the repo map; the [warn] lines are what a first turn pays for
```

`doctor` exits 0 when nothing failed and 1 when a check did, so a CI step or an agent can branch on it
without parsing the text; `--json` is the same report. In GitHub Actions, `uses: Rodriguesmath/zincos@v1.7.0`
installs the binary and puts it on `PATH`.

---

## Abstract

Automated software engineering agents consume substantial context budgets and latency locating relevant files and symbols before producing edits. Prevailing solutions rely on multi-turn LLM exploration or GPU-backed neural retrieval stacks, introducing non-determinism, external service dependencies, and high per-task token cost.

**Zincos** examines the upper practical boundary of **deterministic, zero-LLM, zero-GPU, zero-dependency** code localization and context compression. Implemented in pure Rust (`v1.6.3` baseline: ~23.3k LOC / 32.4k incl. tests across 83 modules, ~1.4–1.5 MB stripped binary; `v1.7.0`: 100 modules including the opt-in `src/semantic/` layer, ~2.65 MB / `2,654,888` B stripped release binary, `0` external crates), it fuses (i) a three-field BM25F inverted index (`ZINV3`) with $q$-log IDF deformation, (ii) adaptive issue-level query processing (`DQP`) with entity and IDF-reduction probes, (iii) confidence-gated Personalized PageRank (`PPR`) over a flat CSR code graph (`Z2C`), and (iv) version-history co-change and semantic commit memory (`idx.hist`).

Across exact-`base_commit` **SWE-bench Full (`n=2294`)**, `zincos v240` achieves **59.50% Any@1, 85.48% Any@5, and 91.33% Any@10 (MRR@10 0.7043)**—a statistically significant improvement of **+4.27pp Any@1 ($p = 1.10 \times 10^{-10}$)** and **+5.25pp on uncited issues ($p = 1.24 \times 10^{-7}$)** over the `dqp2` baseline, cutting `Miss@10` by **21.3%** (`253 → 199`). On a stratified **`n=282`** evaluation tokenized with **`tiktoken/cl100k_base`** against a count-ranked `ripgrep` (`rg -c`) baseline under identical hard token ceilings, `zincos` raises `Any@5k tokens` from **2.5% to 81.2%** (`+222/-0`, $p = 2.97 \times 10^{-67}$) and reduces entry token consumption by **18.8×** (paired median **94.9%**, 95% bootstrap CI `[94.2%, 95.3%]`, Cliff's $\delta = +0.9919$). Using an atomic RAM-resident bundle (`ZBND1` + Unix `mmap` + `std::thread::scope`), `zincos` executes all 2,294 SWE-bench Full queries in **1.07s** (**1.03s** with PGO) with bit-for-bit parity (`diff = 0/850` on `django__django`).

---

## AIX — AI Experience, not Developer Experience

The primary consumer of `zincos` is a language model, not a person at a keyboard. That changes what the interface is optimized for, and it is the frame every design decision here is measured against.

| DX optimizes for | AIX optimizes for |
| :--- | :--- |
| output a human reads once | output a model must parse, every time, inside a token budget |
| latency a person notices (~100 ms) | latency multiplied by tool calls per task (`3.52 ms/q` via `bench_out/eval_full_ram.py`) |
| a forgiving, guided CLI | an answer the caller can act on without a second round-trip |
| usage described in `--help` | `zincos init` writes the usage contract into the file the model actually reads (`AGENTS.md`, `CLAUDE.md`, `GEMINI.md`, `.github/copilot-instructions.md`) |
| visual richness | determinism, so the caller can cache, retry and diff |
| "learn the tool" | "do not learn the tool" |

This is not a tagline added on top of the work; it is where the measurements were already pointed:

- **Token ceilings, not only rank.** `Any@5k tokens` moves from `2.5%` (`rg -c`) to `81.2%` at the same hard budget, entry cost down `18.8×` (`§4.3`). A ranker that wins `Any@10` and blows the budget is a worse tool for a model.
- **Turns, not only tokens.** `zincos brief` collapses `loc + slice + sig` into one response, and the stateful MCP `DeltaEnvelope` sends only what changed since the previous turn: `+27.1%` tokens saved, `−8` calls, `100%` coverage on the 9-task agent-economy bench.
- **Determinism is an AIX feature.** A caller cannot cache or A/B against output that drifts. Same index plus same query yields the same bytes, checked bit-for-bit (`diff = 0/850` on `django`), with `0` external crates and `0` LLM calls in the path.
- **Errors address the caller.** `E:path not found: <path>` and `0hit` followed by the next command exist because a model handed an empty string either stops or guesses. The CLI, the daemon and MCP return the same text, and [`tests/loc_parity.rs`](tests/loc_parity.rs) fails the build when they stop agreeing.
- **Two surfaces, one contract.** The 18 MCP tools and the CLI answer identically, so a caller does not have to know which one it reached.

The rules that follows from, stated so a new surface can be checked against them. Each one was a defect that shipped, and each is now held by [`tests/aix_contract.rs`](tests/aix_contract.rs):

| rule | what it replaces |
| :--- | :--- |
| one spelling per file, the one the caller typed | `LOC:` repo-relative, the banners below it absolute |
| an address the next command accepts, unchanged | `aze:f:cse@p1/cse_main.py#400`, where `p1/` is an alias `x` cannot resolve |
| a symbol miss names what the file does define, closest first | `symbol not found` and a `sig` turn to recover |
| a range that is inside the file and names its owner | `L8-552` for a struct that closes at 14, `(510)` for a line inside `cse` |
| a token budget that is spent, or a note saying it was floored | `--budget 200` silently returning the 400-token default |
| errors that name the tool, the reason, and the next call | `E:cmd:util`, `fatal: argumento ambíguo`, a bare `0hit` |

Known limits, stated rather than implied: the `pN/` path aliases in a `q` answer are an in-answer abbreviation and only the leading base36 id is addressable; the index skips Rust `#[test]`/`#[cfg(test)]` definitions, so a test file can appear as a candidate with no ranked symbol (the answer now says so); `brief` floors its budget at 200 tokens and `ctx` at 120, both announced.

What AIX does **not** add: a chat interface, a local model, embeddings, or a GPU. The deliverable is context *for* a model, computed *without* one.

---

## 1. Problem Statement & Research Questions

**Goal:** Given a repository snapshot $R$, its commit history $H$, and a natural-language issue description $q$, return (a) a ranked list of files and symbols likely requiring modification, and (b) compact structural context (signatures, dependencies, anchors) maximizing recall per consumed token under zero external dependencies and millisecond-level latency.

This repository is organized around four explicit research questions:

- **RQ1 (Localization Effectiveness):** How far can strictly deterministic lexical, structural, and historical signals advance file-level localization on SWE-bench Full (`n=2294`) without LLMs or neural rerankers?
- **RQ2 (Cross-Language & OOD Generalization):** Do gains derived from issue-centric Python benchmarks transfer to unseen multi-language feature requests without stack traces (`DeepSWE-113`: TS, Go, Python, Rust, JS)?
- **RQ3 (Token Efficiency Under Equal Budgets):** Against a strong lexical search baseline (`rg -c`), how much exact BPE token budget (`cl100k_base`) is saved by `loc + sig --compact`, and does effectiveness hold under identical hard token ceilings (`2k / 5k / 10k`)?
- **RQ4 (Systems Latency & Parity):** Can single-file bundling (`ZBND1`), read-only `mmap`, uncompressed postings (`FlatInv3`), and scoped multi-thread execution achieve sub-millisecond/low-millisecond throughput with exact ranking parity?

### Summary of Contributions

| # | Contribution | Implementation | Primary Evidence |
| :-: | :--- | :--- | :--- |
| **C1** | **Deterministic hybrid ranker (`ZINV3` + `DQP` + `PPR` + Repo Memory)** combining 3-field BM25F, $q$-log IDF, entity/IDF probes, confidence-gated graph expansion, and commit decay memory. | [`src/intel/`](src/intel/mod.rs), [`src/graph/`](src/graph/mod.rs), [`src/tools/`](src/tools/mod.rs) | SWE-bench Full **`59.50% / 85.48% / 91.33%`**, MRR **`0.7043`**, `+4.27pp @1` ($p=1.10\times10^{-10}$). |
| **C2** | **Hypothesis-driven experimental ledger (`H001–H174`)** documenting both accepted mechanisms and falsified hypotheses (including negative ablations). | [`docs/hypotheses_150.md`](docs/hypotheses_150.md), [`bench_out/audit_report.md`](bench_out/audit_report.md) | 6 sealed Full `n=2294` checkpoints (`e3adbe0 → v240`) + paired McNemar logs. |
| **C3** | **Peer-review token evaluation protocol** with exact `tiktoken/cl100k_base` counts, equal hard token budgets, Wilcoxon signed-rank, Bonferroni correction, Cliff's $\delta$, bootstrap 95% CI, and scale stratification. | [`scripts/bench_vs_rg.py`](scripts/bench_vs_rg.py), [`bench_out/token_eval_vs_rg.jsonl`](bench_out/token_eval_vs_rg.jsonl) | `n=282`, `Any@5k`: **`81.2%` vs `2.5%`** (`+222/-0`), Entry **`18.8×`**, $\delta=+0.9919$. |
| **C4** | **Zero-dependency RAM-resident runtime & MCP server** (`ZBND1` atomic `tmp+rename()`, Unix `mmap`, `FlatInv3`, `serve --batch`, `zincos mcp`). | [`src/serve/`](src/serve/mod.rs), [`src/main.rs`](src/main.rs) | Full 2,294 batch in **`1.03s` (PGO)**; Django `0.364s` (`diff=0/850`); 18 MCP tools. |

---

## 2. Development & Experimental Methodology

Development followed a strict **hypothesis-driven, dual-tier evaluation loop** designed to prevent overfitting, silent regressions, and metric conflation:

```mermaid
flowchart TD
    LIT["Literature Review\n(SIGIR, ACL, ICSE, ICLR, arXiv)"] --> HYPO["Register Hypothesis H_i\n(docs/hypotheses_150.md)"]
    HYPO --> IMPL["Minimal Rust Implementation\n(0 external crates, Ponytail rule)"]
    IMPL --> FAST["Fast Screening Tier\ngate300 (n=300) / eval_full_ram.py (HEAD, ~2.1s)"]
    FAST -->|"Regression or neutral\n(mark [x] rejected)"| LEDGER["Record Negative Result\nin hypotheses_150.md"]
    FAST -->|"Positive signal\n(check parity & latency)"| SEAL["Official Sealing Tier\nExact base_commit checkout (Full n=2294)"]
    SEAL --> STATS["Statistical Validation\nMcNemar exact · Wilson 95% · Wilcoxon · Cliff's delta"]
    STATS --> ARTIFACT["Seal JSONL + Audit Report\n+ Regenerate SVG Figures"]
```

### Design Discipline & Anti-Overfitting Controls
1. **Strict Separation of Screening vs. Official Metrics:** Fast A/B sweeps run against cached `HEAD` `ZBND1` bundles ([`bench_out/eval_full_ram.py`](bench_out/eval_full_ram.py), ~2.1s for 2,294 cases). Because `103/2294` (`4.49%`) SWE-bench gold files are deleted or renamed by `HEAD`, **`HEAD` scores are never reported as official results**. Every headline localization metric comes from exact `base_commit` checkouts.
2. **Pre-registered Holdouts & Tier Splits:** Official audits decompose performance into `cited` (`n=1361`, filename/stem appears in the issue), `uncited` (`n=933`, vocabulary-gap cases requiring structural/historical signals), and `HoldoutRepo20` (`n=470`).
3. **Parameter Verification Over Blind Tuning:** Weight optimization attempts (ListNet gradient descent and SPSA over `ZINV3` parameters) were tested on randomized train/test splits of the 2,294 tasks; when gradient updates overfit hold-out MRR, default weights were retained.
4. **Canonical Tie-Breaking & Parity Audits:** Every systems optimization (`ZBND1`, `mmap`, `OwnedFastLoc`, `FlatInv3`, multi-thread `--batch`) is gated by output-equivalence checks against the single-threaded reference (`diff = 0/850` on `django__django`; `59/60` exact on 12-repo cross-check).
5. **Explicit Negative-Result Reporting:** Rejected hypotheses remain documented in [`docs/hypotheses_150.md`](docs/hypotheses_150.md) rather than pruned from history.

---

## 3. System Architecture & Algorithmic Formulation

```mermaid
flowchart LR
    subgraph Input["Repository Input"]
        SRC["Source Files\n(Py, TS/JS, Go, Rs, …)"]
        GIT["Git History\n(Commits & Co-change)"]
    end

    subgraph Build["Indexing (zincos b)"]
        SCAN["src/scan/\nAST-lite Symbols & Edges"]
        GRAPH["src/graph/\nFlat CSR Graph (Z2C)"]
        INTEL["src/intel/\nZINV3 BM25F + NINV1 + Hist"]
        BND[("ZBND1 Atomic Bundle\nidx.bnd (tmp+rename)")]
    end

    subgraph Runtime["Zero-Copy RAM Runtime (src/serve/)"]
        MMAP["Unix RO mmap\nMappedBuf"]
        RAM["OwnedFastLoc + FlatInv3\n(immutable, shared)"]
        SCRATCH["Private RamScratch\n(gen-stamped PPR)"]
    end

    subgraph Interfaces["Interfaces"]
        CLI["CLI\nloc · ctx · sig · x · g · f"]
        STDIO["serve --stdio / --sock\nJSONL (~0.97ms MISS, 16µs HIT)"]
        BATCH["serve --batch --threads N\nstd::thread::scope"]
        MCP["zincos mcp\nJSON-RPC 2.0 (18 tools)"]
    end

    SRC --> SCAN --> GRAPH --> BND
    SRC --> INTEL --> BND
    GIT --> INTEL
    BND --> MMAP --> RAM --> SCRATCH
    SCRATCH --> CLI
    SCRATCH --> STDIO
    SCRATCH --> BATCH
    SCRATCH --> MCP
```

### 3.1 Three-Field BM25F (`ZINV3`, `src/intel/`)

Each repository file $d$ is indexed over three separate fields $f \in \{\text{body}, \text{sym}, \text{path}\}$ with independent length normalization $b_f$ and weight $w_f$:

$$\text{Score}_{\text{BM25F}}(q, d) = \sum_{t \in q} \text{IDF}_q(t) \cdot \frac{\tilde{tf}(t, d) \cdot (k_1 + 1)}{\tilde{tf}(t, d) + k_1}, \qquad \tilde{tf}(t, d) = \sum_{f} w_f \cdot \frac{tf_f(t, d)}{1 - b_f + b_f \cdot \frac{|d|_f}{\text{avgdl}_f}}$$

- Calibrated defaults: $(w_{\text{body}}, w_{\text{sym}}, w_{\text{path}}) = (1.0, 2.2, 2.8)$, $(b_{\text{body}}, b_{\text{sym}}, b_{\text{path}}) = (0.75, 0.45, 0.30)$, $k_1 = 1.2$, without a coordination factor (`coord` retained only in legacy `ZINV2`).
- **Deformed $q$-log RSJ-IDF (`H161`):** Replaces standard $\ln$ with the $q$-logarithm ($q = 0.85$), $\ln_q(x) = \frac{x^{1-q} - 1}{1 - q}$, reducing extreme variance on rare tokens (capped at `6.5`, dynamic DF stopwording at `df/N > 0.45`).
- **Zero-hit Fallbacks:** English light stemming (`H014`), 5-character binary-searched prefix fallback (`H013`), and Luxical-style character 4-gram Jaccard ($\ge 0.45$) against file basenames (`H171`).

### 3.2 Adaptive Query Processing (`DQP`, `src/intel/` & `src/tools/`)
- **Full-issue + consensus probes:** Rather than truncating issues to 600 chars, `loc` scores the full text and fuses consensus votes from: (a) 24-token head probe (`w = 0.15`), (b) title-line probe (`H027/H174`, `0.06`), (c) code-entity-only probe (`BoatSE`, `H168`, `0.08`), and (d) top-10 IDF query-reduction probe on long issues $\ge 40$ words (`IQLoc`, `H167`, `0.04`).
- **Issue sectioning (`BRaIn`, `H022`):** Upweights title (`1.5×`) and code/error lines (`1.35×`), downweights boilerplate/template sections (`0.5×`) and environment dumps (`INSTALLED VERSIONS`, `0.2×`), and skips external `/site-packages/`/`/usr/lib/` frames.

### 3.3 Graph Propagation, Fusion & Repo Memory (`src/graph/` & `src/intel/`)
- **Confidence-gated CSR expansion (`LARGER`, `H162`):** Activates graph propagation when top lexical score exceeds threshold (`v[0].1 >= 0.70`), adding `test ↔ prod` link transfer (`+0.04`, `H163`).
- **Stage-2 z-norm fusion:** Combines lexical and Forward Push PPR signals via clamped z-score fusion (`ALPHA = 0.30`), applying parsed Python/Go/Rust stack-trace frame boosts *after* z-normalization so exact traces are not washed out by prose length.
- **Repo Memory (`H165/H166`):** Associates each file in `idx.hist` with co-changed files and top-15 commit-message tokens weighted by exponential recency decay and bug-fix churn:
  $$w(c_i) = \exp\!\left(-\frac{i}{250}\right) \cdot \begin{cases} 1.6 & \text{if } c_i \text{ matches fix/bug/regression} \\ 1.0 & \text{otherwise} \end{cases}$$

### 3.4 Zero-Copy Storage & Parallel Runtime (`src/serve/`)
- **`ZBND1` Atomic Bundle:** Packs `Z2C`, `ZINV3`, `NINV1`, and `HIST` behind a 40-byte offset header written to a temp file and committed via `fs::rename()`, preventing `SIGBUS` or UB against live read-only Unix `mmap` handles.
- **`OwnedFastLoc` + `FlatInv3`:** Materializes flat uncompressed posting slices and generation-stamped `RamScratch` buffers, eliminating varint decoding and per-query zeroing.
- **`serve --batch --threads N`:** Shares immutable `&OwnedFastLoc + &FlatInv3` across scoped workers (`std::thread::scope`) with thread-local `RamScratch`.

---

## 4. Empirical Evaluation

### 4.1 RQ1 — Official SWE-bench Evaluation (Exact `base_commit`)

All values in this section come from exact `base_commit` checkouts. Full 2×2 contingency tables, Wilson 95% intervals, and exact paired McNemar tests are sealed in [`bench_out/audit_report.md`](bench_out/audit_report.md).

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

- **Paired exact McNemar (`v240` vs `dqp2`, Full `n=2294`):** Any@1 `+162/-64` ($p = 1.101 \times 10^{-10}$) · Any@5 `+100/-39` ($p = 3.597 \times 10^{-7}$) · Any@10 `+68/-14` ($p = 1.135 \times 10^{-9}$) · `Miss@10`: `253 → 199` (`-21.3%`).
- **Secondary recall metrics (`v240`):** `Rec@1/5/10 = 49.84% / 76.89% / 84.24%` · `All@1/5/10 = 43.90% / 69.97% / 77.59%`.
- **Tier decomposition (`v240`):** `cited` (`n=1361`): `69.51% / 94.05% / 97.13%` · **`uncited` (`n=933`)**: `44.91%` (`+5.25pp @1`, $p = 1.24 \times 10^{-7}$) / `72.99%` / `82.85%` (`+3.54pp @10`, $p = 8.70 \times 10^{-6}$).

### 4.2 RQ2 — Cross-Repository & Out-of-Distribution Generalization (`DeepSWE-113`)

<p align="center">
  <img src="docs/figures/fig2_repo_breakdown.svg" alt="Figure 2: Per-repository SWE-bench Full v240 breakdown" width="100%"/>
</p>

On **DeepSWE-113** (`datacurve-ai/deep-swe`: 113 tasks, 92 unseen repos, 35 TS / 34 Go / 34 Py / 5 Rust / 5 JS, 106/113 feature requests without tracebacks), freshly cloned at each task's exact `base_commit_hash` and indexed with `ZINV3 + ZBND1` ([`bench_out/deepswe113/results_v151_zinv3.jsonl`](bench_out/deepswe113/results_v151_zinv3.jsonl)):

| Version | Any@1 | Any@5 | Any@10 | Rec@10 | MRR@10 | `avg_q` |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| `6d8e74a` (600-char / 24-token query) | 49.6% | 79.6% | 83.2% | 39.1% | 0.6260 | 1.47 ms |
| `dqp2+cascade` (full-text + probe consensus) | 61.1% | 88.5% | 92.9% | 43.3% | 0.7302 | 2.18 ms |
| **`v1.5.1` (fresh `ZINV3 + ZBND1`)** | **61.9%** | **89.4%** | **94.7%** | **46.3%** | **0.7308** | **2.85 ms** |

*Paired exact McNemar (`v1.5.1` vs `dqp2+cascade`):* Any@1 `+8/-7` ($p=1.00$), Any@5 `+3/-2` ($p=1.00$), Any@10 **`+2/-0`** ($p=0.50$). Per-language `Any@10`: **TS `100.0%`** (`@1 71.4%`), **JS `100.0%`** (`@1 100.0%`), **Rust `100.0%`** (up from `80.0%`), **Python `97.1%`** (`@5 97.1%`, `Rec@10 53.7%`), **Go `85.3%`** (up from `82.4%`, `@1 44.1%`).

*Token budget illustration (20 stratified DeepSWE tasks, seed=42):* raw gold files = `498,914` tokens vs `zincos loc + sig` = **`16,334`** tokens (**30.5× / ~31× compression**).

<p align="center">
  <img src="docs/figures/fig4_token_budget.svg" alt="Figure 4: Token budget compression across 5 languages" width="100%"/>
</p>

### 4.3 RQ3 — Token Economics vs `ripgrep` (`n=282`, `tiktoken/cl100k_base`)

Reproducible via `uv run --with tiktoken python3 scripts/bench_vs_rg.py --per-repo 25 --seed 42` (raw log: [`bench_out/token_eval_vs_rg.jsonl`](bench_out/token_eval_vs_rg.jsonl)). Up to 25 random tasks per repo across all 12 SWE-bench repos (`seed=42`, gold files verified at `HEAD`). `rg` receives the top-5 extracted code identifiers/keywords in a single OR query (`--glob !*.md --glob !*.rst --glob !docs/**`). **Multiple-testing correction:** Bonferroni $\alpha = 0.05 / 9 = 0.00556$ (every contrast passes by $>30$ orders of magnitude).

| Method | Any@1 | Any@3 | Any@5 | Any@10 | MRR@10 | Mean ms | Median ms | p90 ms |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rg -l` (naive order) | 0.7% | 2.5% | 5.7% | 12.8% | 0.0319 | 10.81 | 10.31 | 17.01 |
| `rg -c` (count-ranked) | 6.0% | 23.4% | 34.4% | 47.9% | 0.1745 | 10.81 | 10.31 | 17.01 |
| **`zincos v1.5.0` (RAM)** | **59.2%** | **81.2%** | **88.3%** | **94.7%** | **0.7194** | **2.13** | **2.11** | **3.22** |

*Exact two-sided McNemar (`zincos` vs `rg -c`):* Any@1 `+152/-2` ($p=1.05\times10^{-42}$) · Any@3 `+164/-1` ($p=7.10\times10^{-48}$) · Any@5 `+155/-3` ($p=3.60\times10^{-42}$) · Any@10 `+134/-2` ($p=2.14\times10^{-37}$).

**Equal Fixed Token Budget (`cl100k_base` hard ceiling for BOTH methods):**

| Hard Budget | `rg -c` raw `Any@B` | `zincos loc+sig` `Any@B` | Delta | McNemar (+/-) | p-value |
| ---: | ---: | ---: | ---: | :---: | ---: |
| **2,000 tok** | 0.7% (`2/282`) | **62.4%** (`176/282`) | **+61.7pp** | `+174 / -0` | $8.35 \times 10^{-53}$ |
| **5,000 tok** | 2.5% (`7/282`) | **81.2%** (`229/282`) | **+78.7pp** | `+222 / -0` | $2.97 \times 10^{-67}$ |
| **10,000 tok** | 4.3% (`12/282`) | **90.1%** (`254/282`) | **+85.8pp** | `+242 / -0` | $2.83 \times 10^{-73}$ |

**Exact BPE Token Economics (`tiktoken/cl100k_base`):**

| Phase / Method | Mean | Median | IQR | p90 | Total (`n=282`) | \$/1k tasks (`$3/1M`) |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: |
| Discovery: `rg -c` list | 3,735 | 1,633 | 693–5,035 | 9,940 | 1,053,379 | `$11.21` |
| Discovery: `zincos loc` | **78** | **77** | 73–85 | **96** | **22,135** | **`$0.24`** |
| Entry: `rg -c` list + top-3 raw | 75,126 | 56,398 | 32,082–118,060 | 138,128 | 21,185,539 | `$225.38` |
| Entry: **`zincos loc + sig3`** | **4,006** | **3,104** | 1,629–4,957 | **9,096** | **1,129,773** | **`$12.02`** |
| Oracle: gold raw files | 16,773 | 10,605 | 5,735–18,141 | 31,293 | 4,730,087 | `$50.32` |
| Oracle: gold `sig --compact` | **1,610** | **910** | 505–1,924 | **2,962** | **454,155** | **`$4.83`** |

- **Entry (`rg+top3` vs `zincos loc+sig3`):** **`18.8×`** (`-94.7%`) · paired median **`94.9%`** **[95% boot CI: `94.2%`, `95.3%`]** · Wilcoxon $z=14.56, p=5.39\times10^{-48}$ · **Cliff's $\delta = +0.9919$ (*large*)**.
- **Oracle (`gold raw` vs `gold sig --compact`):** **`10.4×`** (`-90.4%`) · paired median **`90.3%`** **[95% boot CI: `89.4%`, `90.7%`]** · Wilcoxon $z=14.56, p=5.38\times10^{-48}$ · **Cliff's $\delta = +0.8628$ (*large*)**.
- **Effective tokens per successful `Hit@3`:** `rg -c` **`320,993 tok/hit`** (`66/282`) vs `zincos` **`4,934 tok/hit`** (`229/282`) (**`65.1×`**).
- **Scale stratification (`Entry`):** Small (3 repos, `n=57`): **`14.9×`** (`-93.3%`, Hit@3 `91.2%` vs `38.6%`) · Medium (4 repos, `n=100`): **`15.1×`** (`-93.4%`, `76.0%` vs `15.0%`) · **Large (5 repos, `n=125`): `23.7×`** (`-95.8%`, `80.8%` vs `23.2%`).

#### End-to-End Reality Check: Paired Blind Agent Case Study (`n=9`, Real LLM API Tokens)

To avoid conflating **retrieval-phase token savings (`18.8×`)** with **end-to-end cached coding-agent billing**, we ran 10 stratified random tasks (1 per repo, `seed=42`) using paired, isolated read-only subagents (`Model=flash`, blind to each other and to the gold patch). Control was forbidden from calling `zincos` (`rg`/`find`/`read_file` only); Treatment was instructed to invoke `zincos` first. `T7 sympy` was terminated on both arms after 130–173 steps because `HEAD` already fixed the issue (`n=9` completed pairs, exact tokens read from `transcript.jsonl`):

| Arm (`n=9` pairs) | Uncached `in+out` | Total (incl. `cache_read`) | Tool Calls | Wall-Clock (s) | Wins (`in+out` / total) |
| :--- | ---: | ---: | ---: | ---: | :---: |
| Control (no `zincos`) | `482,687` | `3,192,278` | `141` | **`364.0`** | `2/9` / `3/9` |
| **Treatment (`zincos`)** | **`451,147`** (`-6.5%`) | **`3,188,840`** (`-0.1%`) | `143` | `500.0` | **`7/9`** / **`6/9`** |

- **Statistical note:** Paired Wilcoxon signed-rank on `in+out`: $p = 0.2863$ (favorable direction, **not statistically significant** at `n=9`). Both arms located the target files/symbols on `9/9` completed tasks.
- **Per-task highlights:** Strongest savings occurred on non-traceback / large-module tasks (`xarray-4248`: **`-56.1%`**, `astropy-14379`: **`-31.4%`**, `sklearn-14012`: **`-28.1%`**, `requests-3362`: **`-26.8%`**). The single major outlier against `zincos` (`matplotlib-21318`: `+45.6k in+out`, `+306k total`, `29` vs `19` calls) already contained an exact traceback in the prompt, so forcing `zincos` before reading the cited line added unnecessary turns.
- **Takeaway:** Retrieval-phase compression (`18.8×`) does **not** automatically translate to `18.8×` total agent billing when prompt caching replays a large fixed system prompt every turn. End-to-end savings are strongest when `zincos` eliminates exploratory turns—and negligible or negative when the prompt already gives `file:line`.

### 4.4 RQ4 — Systems Performance & Scaling (AMD Ryzen 5 3500X, 6c/6t Zen 2)

<p align="center">
  <img src="docs/figures/fig3_systems_latency.svg" alt="Figure 3: Systems latency and multi-thread scaling" width="100%"/>
</p>

| Mode | Django (`n=850`) | Full (`n=2294`) | Speedup vs `stdio` 1w | Binary | Max RSS (Django) |
| :--- | ---: | ---: | ---: | ---: | ---: |
| CLI cold (`ZBND1+mmap`) | `~3.16 ms/q` | — | — | 1.4 MB | — |
| `serve --stdio` (1 worker) | `2.056 s` | `5.18 s` (`2.17 ms/q`) | `1.00×` | 1.5 MB | `~13.4 MB` |
| `serve --stdio` (6 workers) | `2.056 s` | `2.15 s` (`2.26 ms/q`) | `2.41×` | 1.5 MB | — |
| `serve --batch --threads 6` | **`0.399 s`** | **`1.067 s`** | **`4.85×`** | 1.5 MB | `29.7 MB` |
| PGO + `serve --stdio` (1 worker) | `2.001 s` | `5.10 s` (`2.14 ms/q`) | `1.02×` | 1.4 MB | — |
| **PGO + `serve --batch --threads 6`** | **`0.364 s`** | **`1.026 s`** | **`5.05×`** | **1.4 MB** | **`29.5 MB`** |

- **Parity:** `serve --batch` (`1t`/`6t`) yields **`diff = 0/850`** exact matches vs `serve --stdio` on `django__django`. Cache HIT latency: `~0.016 ms/q`.
- **Negative Hardware Result:** `RUSTFLAGS="-C target-cpu=native"` on Zen 2 measured **5.9% slower** (`5.48s` vs `5.17s`) due to loop unrolling on short branchy loops; default release flags (optionally with PGO) are preferred.

### 4.5 Negative Results (Tested & Rejected)

- **BM25+ (`delta=0.5`) + `log-TF` (`H006/H024`):** `-3.33pp Any@1` on `gate300` (`+7/-17`).
- **RM3 / Pseudo-Relevance Feedback (`H020/H021`):** Even guarded, `-0.8pp Any@5` on `DeepSWE-113` (`+0.16ms/q`).
- **CoSIL 2-phase PPR (`H164`):** `0.00pp` delta across `@1/@5/@10/MRR` on 850 Django queries (`+0.21ms/q`).
- **ListNet gradient tuning over `ZINV3`:** Overfit hold-out MRR on randomized train/test splits; default weights retained.
- **God-hub damping (`in_deg > 25`):** `-1.8pp Any@1` on `DeepSWE-113`.

---

## 5. Threats to Validity & Limitations

- **Internal Validity:** Fast screening (`eval_full_ram.py`) and the `n=282` `ripgrep` comparison use cached `HEAD` indexes where all gold files exist (`103/2294` SWE-bench gold files are absent at `HEAD`). Official localization claims rely exclusively on exact `base_commit` evaluations (Section 4.1).
- **Construct Validity:** The `rg` baseline executes a single automated OR query rather than an interactive multi-turn LLM agent refining queries; conversely, `zincos` is also evaluated in a single shot. Token cost `$/1k tasks` assumes an illustrative `$3.00 / 1M` input-token rate.
- **External Validity:** Primary benchmarks skew toward Python (`SWE-bench`, 12 repos). Fresh `DeepSWE-113` evaluation (`v1.5.1`, `ZINV3`) verifies generalization across 92 unseen repos in 5 languages (`94.7% Any@10`, `46.3% Rec@10`), though Go (`@1 44.1%`, `@10 85.3%`) lags Python/TS/JS. Notice that `Any@1` on `DeepSWE-113` is lower under fresh `ZINV3` (`61.9%`) than an earlier cached `ZINV2` run (`66.4%`), reflecting the trade-off of dropping the coordination factor (`coord`) for SWE-bench Full gains while still improving `DeepSWE` `Any@10` (`+1.8pp`) and `Rec@10` (`+3.0pp`).
- **Semantic Graph (`v1.7.0-rc`, sidecar `<idx>.sem`):** Adds conservative typed symbol/edge queries (`relations`, `explain`, `sem-impact` / `zincos_relations`, `zincos_explain`, `zincos_sem_impact`) stored in a versioned sidecar `<idx>.sem` (`ZSEM`, `SEM_SCHEMA_VER = 2`). Legacy `Z2C`/`ZINV3`/`ZBND1` formats and ranking (`BM25`/`DQP`/`PPR`) remain frozen and untouched (ranking integration is deferred to `v1.8`), with `0` external crates and `0` new `unsafe` (`10` prod lines == G0). **Conservative limitations:** no macro expansion, no full Rust type inference or borrow checking, no loose C typedef alias coercion (e.g., `u8`/`uint8_t`), no unexpanded `HAL_*_RegisterCallback` macros, and no global typedef function pointers or file-scope initializers. `SemanticBench` evaluates small annotated real-corpus checks (zero SOTA claim).
- **Safety Disclosure (`unsafe` Rust):** This branch does **not** claim `0 unsafe`. Isolated `unsafe` blocks exist in [`src/serve/bundle.rs`](src/serve/bundle.rs) (`MappedBuf` Unix RO `mmap`/`munmap`; `write_bundle` uses atomic `tmp + fs::rename()`), [`src/grep/literal.rs`](src/grep/literal.rs) (runtime-dispatched AVX2 helpers `find_ci_ascii_avx2` and `count_newlines_avx2`), and [`src/main.rs`](src/main.rs) (single localized `SIGPIPE` call).
- **Operational Scope (`zincos` vs `ripgrep`):** `zincos` is designed as the primary **discovery, symbol-outline, and budget-bounded search** tool (`brief`, `ctx`, `loc`, `sig`, `x`, `cf`, `g`, `f`), where it outperforms `rg` on ranking and token efficiency. `zincos g` supports multiple paths, repeatable `--glob` (with `!` exclusions), `-a`/`--all`, `--no-trunc`, `-C 1..5`, `--hidden` (with `.github`/`.gitlab`/`.circleci`/`.vscode`/`.devcontainer` allowlisted by default while always excluding `.git` and secrets), and opt-in bounded Thompson-NFA regex (`-E`, including `(...)`/`(?:...)` grouping). `zincos sig` and `zincos x` support C/C++ headers (`.h`/`.hpp`), qualified symbols (`Type::method`, `Class.method`), explicit ambiguity errors with deterministic candidates, and structural ranges. Keep `rg` as a targeted fallback only for:
  1. **PCRE2-only features:** multiline regex (`rg -U`), lookaround (`(?=...)`/`(?<=...)`), or backreferences (`\1`).
  2. **Unindexed / gitignored / binary / log / secret files** excluded by `.gitignore` or the secret filter, or persistent `rc=1` / `-- low conf`.

---

## 6. Repository Map

| Path | Role |
| :--- | :--- |
| [`src/scan/`](src/scan/mod.rs) | Multi-language symbol, signature, C/TSX/Python range, and edge extractor |
| [`src/graph/`](src/graph/mod.rs) | Code graph construction, `Z2C` CSR format, Forward Push PPR, `OwnedFastLoc` |
| [`src/intel/`](src/intel/mod.rs) | `ZINV3` BM25F, `FlatInv3`, `NINV1`, `idx.hist` Repo Memory, `ctx`, `anchor` |
| [`src/dsl.rs`](src/dsl.rs) | Composable graph DSL (`?bm25`, `*ppr`, `^k-core`, `a~b`, `#hubs`, `@kind`) |
| [`src/json.rs`](src/json.rs) | Zero-dep strict RFC 8259 JSON parser (`\uXXXX` + surrogates, `MAX_DEPTH=64`) |
| [`src/grep/`](src/grep/mod.rs) | Repo-relative `g` (AVX2 + bounded Thompson-NFA `-E`), `f`, `d`, hidden/secret policy |
| [`src/tools/`](src/tools/mod.rs) | `brief`, `loc`, `sig`, `x` (qualified symbols, disambiguation, `SymbolSpan`), `trace`, `log`, `check`, `impact`, `gain` |
| [`src/semantic/`](src/semantic/mod.rs) | Conservative Semantic Graph (`<idx>.sem` / `ZSEM`, `SEM_SCHEMA_VER = 2`), Rust/C extractors, `relations`/`explain`/`sem-impact` |
| [`src/planner.rs`](src/planner.rs) · [`src/predict/`](src/predict/mod.rs) | Retrieval planner, uncertainty assessment, counterfactual blast-radius (`cf`), temporal profile |
| [`src/session/`](src/session/mod.rs) · [`src/serve/`](src/serve/mod.rs) | Stateful context runtime (`ContextLedger`, `DeltaEnvelope`), `ZBND1` mmap `RamPool`, `serve`, `zincos mcp` |
| [`src/security.rs`](src/security.rs) | Shared secret-file and hidden-directory allowlist policy for CLI and MCP |
| [`src/cli/mod.rs`](src/cli/mod.rs) | Subcommand handlers, argument parsing, and CLI output formatting |
| [`src/main.rs`](src/main.rs) | CLI dispatcher, `--json`, `init`, `eval`, `mcp`, exit codes (`0/1/2`) |
| [`docs/hypotheses_150.md`](docs/hypotheses_150.md) | Complete ledger of accepted (`[x]`), open (`[ ]`), and rejected (`[✗]`) hypotheses |
| [`docs/figures/`](docs/figures/) | Vector SVG figures (`fig1_progression.svg` – `fig4_token_budget.svg`) |
| [`bench_out/audit_report.md`](bench_out/audit_report.md) | Sealed SWE-bench audit report with 2×2 tables, Wilson 95% CIs, and McNemar tests |
| [`bench_out/v240_final_full2294.jsonl`](bench_out/v240_final_full2294.jsonl) | Official per-instance `v240` predictions on SWE-bench Full (`n=2294`) |
| [`bench_out/token_eval_vs_rg.jsonl`](bench_out/token_eval_vs_rg.jsonl) | Raw per-task `tiktoken/cl100k_base` benchmark log (`n=282`, `zincos` vs `rg`) |
| [`bench_out/eval_full_ram.py`](bench_out/eval_full_ram.py) | Parallelized `HEAD` `ZBND1` rapid A/B evaluator (~2.1s for 2,294 cases) |
| [`bench_out/deepswe113/`](bench_out/deepswe113/) | Out-of-distribution `DeepSWE-113` scripts, predictions, and token demo |
| [`scripts/bench_vs_rg.py`](scripts/bench_vs_rg.py) | Reproducible peer-review benchmark vs `ripgrep` |
| [`scripts/gen_readme_figures.py`](scripts/gen_readme_figures.py) | Pure-stdlib SVG figure generator reading directly from `bench_out/` |
| [`scripts/rerank_pipe.py`](scripts/rerank_pipe.py) | Optional external Stage-2 reranker pipe (keeps Rust core zero-dep) |
| [`CITATION.cff`](CITATION.cff) · [`CHANGELOG.md`](CHANGELOG.md) · [`LICENSE`](LICENSE) | Citation metadata, SemVer history, MIT license |

---

## 7. Artifact Reproduction Guide

```bash
# 1. Build, test, and install (pure Rust std, zero external crates)
cargo test --locked
cargo build --release --locked
install -m 755 target/release/zincos ~/.local/bin/zincos

# 2. Regenerate all vector SVG figures from sealed JSONL logs
python3 scripts/gen_readme_figures.py

# 3. Reproduce the n=282 peer-review token benchmark vs ripgrep (requires cached SWE-bench repos)
uv run --with tiktoken python3 scripts/bench_vs_rg.py --per-repo 25 --seed 42

# 4. Run rapid HEAD A/B screening across all 2,294 SWE-bench instances
python3 bench_out/eval_full_ram.py --workers 6
```

<details>
<summary><b>Optional PGO Build (−1.5% to −8.8% latency, ~1.4 MB binary)</b></summary>

```bash
mkdir -p /tmp/zincos-pgo
RUSTFLAGS="-Cprofile-generate=/tmp/zincos-pgo" cargo build --release --target-dir /tmp/zincos-pgo-target
# Run representative workload against /tmp/zincos-pgo-target/release/zincos
llvm-profdata merge -o /tmp/zincos-pgo/merged.profdata /tmp/zincos-pgo
RUSTFLAGS="-Cprofile-use=/tmp/zincos-pgo/merged.profdata -Cllvm-args=-pgo-warn-missing-function" \
  cargo build --release --target-dir /tmp/zincos-pgo-use
```

</details>

---

## 8. CLI & Agent Integration (MCP)

```bash
zincos b [dir] [-o idx] [-f|--force]                              # build .git/zincos/idx + idx.bnd + idx.hist
zincos brief "<goal>" [-i idx] [-n k] [-b tok]                    # one-shot loc + lean slice + compact sig
zincos loc "<goal>" [-i idx] [-n k] [--coarse] [--conf] [--scores] [--json]  # file -> ranked sym -> line
# loc --json: {"results": [...], "scores": [...], "p": 0.31, "low_conf": true}
#   p is the calibrated chance that the first result holds the edited lines, and null
#   when there is no margin to calibrate from (-n 1). Empty answers carry "hint".
zincos ctx "<task>" [-i idx] [-b tok] [--seen f] [--depth 1|2|3]  # U-shape dependency-packed context
zincos sig <file...> [-b tok] [--compact]                         # signatures/types without bodies (incl. .h/.hpp)
zincos anchor <file:line|file:sym>                                # minimal unique edit anchor (qualified + disambig)
zincos x <spec> [--file p --sym s] [--lean] [--slice v] [--hint g] [--deps]
zincos f [--json] [--hidden] <pat> [dir ...]                      # repo-relative path finder (a|b)
zincos g [-l|-c|-w|-s|-a|-E|--no-trunc|--code|--hidden] [-C n] [--glob p] <pat> [dir|file ...]
zincos d [args] | impact [--topo] | check -- <cmd...>             # diff / git-diff impact / folded test logs
zincos relations <sym> [--incoming] [--format json]               # semantic graph edges (<idx>.sem, ZSEM v2)
zincos explain <sym> [--target s] [--format json]                 # semantic edge provenance & rules
zincos sem-impact <sym> [--depth d] [--format json]               # semantic graph blast radius (distinct from git-diff `impact`)
zincos cf <target> [-d 2] | temporal <path> | q "<dsl>" | sim <sym> | mem | s | gain
zincos serve [-i idx] --stdio | --sock p | --batch f [--threads 6]
zincos mcp [-i idx]                                               # MCP JSON-RPC 2.0 server (stdio)
zincos init claude|gemini [--print] | eval <cases.jsonl>          # agent rules / local self-eval
```

**MCP configuration (`mcpServers`)** — exposes 18 tools (`zincos_map`, `zincos_brief`, `zincos_loc`, `zincos_ctx`, `zincos_sig`, `zincos_extract`, `zincos_anchor`, `zincos_impact`, `zincos_grep`, `zincos_find`, `zincos_memory`, `zincos_counterfactual`, `zincos_temporal`, `zincos_relations`, `zincos_explain`, `zincos_sem_impact`, `zincos_session`, `zincos_diagnose`) with unified `repo` precedence (`explicit repo > session > error`), `sid` stateful sessions, `files_only`/`count`/`hidden`/`regex` on `zincos_grep`, and `paths`/`hidden` on `zincos_find` (`zincos_sem_impact` queries the `<idx>.sem` semantic graph; `zincos_impact` remains git-diff impact):

```json
{ "mcpServers": { "zincos": { "command": "zincos", "args": ["mcp"] } } }
```

---

## 9. References

- **BM25F:** Robertson, Zaragoza, & Taylor (CIKM 2004) — *Simple BM25 Extension to Multiple Weighted Fields*.
- **BLUiR:** Saha, Lease, Khurshid, & Perry (ASE 2013) — *Improving Bug Localization Using Structured Information Retrieval*.
- **Co-Change Graph:** Zimmermann, Weißgerber, Diehl, & Zeller (ICSE 2004) — *Mining Version Histories to Guide Software Changes*.
- **Lost in the Middle:** Liu et al. (TACL 2024) — U-shape context packing (`ctx`).
- **Agentless:** Xia et al. (2024) — *Agentless: Demystifying LLM-based Software Engineering Agents*.
- **SWE-bench:** Jimenez et al. (ICLR 2024) — `Full n=2294`, `Verified n=500`, `Lite n=300`.
- **BRaIn:** (ICPC 2025) — Issue sectioning and structured query weighting.
- **SASR / LLMLoc:** (2025) — Issue-template stopword filtering and Go/Rust stack-trace extraction.
- **IQLoc:** (arXiv, Oct 2025 / Mar 2026) — IDF-based query reduction probe.
- **BoatSE / Reformulate-Retrieve-Localize:** (arXiv, Dec 2025) — Code-entity-only retrieval probe.
- **SweRank:** (ICLR 2026) — Exception-literal weighting and local symbol BM25 ranking.
- **Repo Memory:** Wang et al. (ICLR 2026) — Semantic commit-message tokens, recency decay, and bug-fix churn.
- **LARGER:** (arXiv, May 2026) — Confidence-gated CSR graph expansion and `test ↔ prod` transfer.
- **ACON / Sawtooth Context:** (ICML 2026) — Session-aware `--seen` deduplication.
- **SWE-Explore:** (2026) — `Recall@LineBudget` evaluation (`bench_out/error_taxonomy.py`).
- **DeepSWE:** Datacurve AI (`datacurve-ai/deep-swe`) — `DeepSWE-113` multi-language benchmark.

---

## Stateful Context Runtime (Opt-in)

Zincos's MCP server supports opt-in stateful sessions (`zincos_session` `open`/`close`/`metrics`/`save`/`load`), a 4-repo `RamPool` (`mmap` `ZBND1`), and structured `DeltaEnvelope` v1 delivery (`sid`, `envelope`, `ack_seq`, `mode`, `scope`, `requires_resync`), while keeping stateless calls unchanged (`v1.6.3` baseline: `164/164` tests; `v1.7.0`: `229 passed; 5 ignored`, `0` external crates).
In the 100-turn longitudinal evaluation on `ferrum-media-center` (3 repetitions per arm/scenario, `tokens = NOT_MEASURED`), `C_DELTA` eliminated duplicate deliveries (`0` dups) and reduced wire bytes vs `B_FULL` (`+85.85%` on `high_overlap`, `+64.21%` on `low_overlap`, `+57.90%` on `forced_resync` with 9 resyncs included, `+16.53%` on `freq_edits`), while preserving full state equivalence (`eq_final_keys = True`).
See [`docs/CONTEXT_RUNTIME.md`](docs/CONTEXT_RUNTIME.md), [`docs/stateful-context-roadmap.md`](docs/stateful-context-roadmap.md), [`docs/stateful-baseline.md`](docs/stateful-baseline.md), [`docs/stateful-benchmark.md`](docs/stateful-benchmark.md), [`docs/stateful-certification.md`](docs/stateful-certification.md), and [`docs/stateful-final-validation.md`](docs/stateful-final-validation.md).

---

## Experimental Semantic Graph (`v1.7.0`, Opt-in, Frozen Ranking)

`v1.7.0` adds an **experimental, conservative, opt-in** semantic graph layer (`src/semantic/`, persisted in a separate `<idx>.sem` `ZSEM` v2 sidecar) exposed via CLI (`relations`, `explain`, `sem-impact`) and MCP (`zincos_relations`, `zincos_explain`, `zincos_sem_impact`, `16` tools total). Existing `Z2C`/`ZINV3`/`ZBND1` formats, git-diff `impact`/`zincos_impact`, and `BM25`/`DQP`/`PPR` ranking remain **frozen** (ranking integration is deferred to `v1.8`).

- **Supported conservative subset:** Rust traits/impls/ownership, method calls and dispatch (`&dyn Trait` / generic bounds emit `POSSIBLE_TARGET`/`AMBIGUOUS`, never `EXACT`), C `struct`/`typedef struct` fields, function pointers, direct callback assignments, simple registration calls, and indirect call candidates.
- **Explicit limitations:** no macro expansion, no full Rust type inference/borrow checking, no loose C typedef alias coercion (`u8`/`uint8_t`), no unexpanded `HAL_*_RegisterCallback` macros, no global typedef function pointers or file-scope initializers, and no Python/TS/Go semantic extraction yet.
- **Evaluation framing (not universal 100% precision):** `SemanticBench` ([`bench_out/semantic_graph/reports/semanticbench_raw.md`](bench_out/semantic_graph/reports/semanticbench_raw.md)) validated **`30` annotated positive checks and `15` negative checks** (`15` synthetic + `15` real across `zincos`, `stm32f411_bmp280`, `ferrum_media_center`, `nucleo_f767zi_bmp280_mpu6050`) with `0` false `EXACT` and `5/5` SHA-256 determinism, **without exhaustive audit of all unannotated graph edges**.

---

## Citation

```bibtex
@software{zincos2026,
  author  = {Lima, Rodrigues},
  title   = {Zincos: Deterministic Zero-LLM Codebase Graph Indexer and Hybrid Localization Engine},
  year    = {2026},
  version = {1.7.0},
  url     = {https://github.com/Rodriguesmath/zincos}
}
```

## License

MIT — see [`LICENSE`](LICENSE).
