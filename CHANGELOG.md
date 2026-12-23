# Changelog

All notable changes to `zincos` are documented here. This project follows [Semantic Versioning](https://semver.org/).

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
