# F2-T5: Semantic Layer Overhead vs G0 & Retrieval Regression

## Hygiene & Gates
- **Frozen baseline untouched:** queries executed against scratch copy `/home/rodrigues/.gemini/antigravity-cli/brain/7ef0fee1-a11a-4cb3-b0cb-5fe2ee060550/scratch/f2_idx_sync/`.
- **External corpora untouched:** `.sem` files written exclusively to scratch `/home/rodrigues/.gemini/antigravity-cli/brain/7ef0fee1-a11a-4cb3-b0cb-5fe2ee060550/scratch/f2_sem/`.
- **Release binary size:** `2,146,904` bytes (delta `0` vs baseline `2,146,904`).
- **Cargo.lock packages:** `1` (zero external crates).
- **`unsafe` in `src/semantic/`:** `0` unsafe blocks/fns (`5` lines referencing `"unsafe"` keyword/helper in `extract_rust.rs`).
- **`cargo clippy --all-targets -- -D warnings`:** PASS (exit `0`).
- **`cargo test`:** `185 passed; 0 failed; 1 ignored` (`0.12s`).

## Semantic Layer Overhead vs G0 Baseline

Note: Phase 2 extracts `.rs` files only. Non-Rust repos (`stm32f411_bmp280`, `nucleo_f767zi_bmp280_mpu6050`, `mytrustyhealth`) report `0` `.rs` files, measuring directory walk overhead honestly. Peak RSS reports standalone `bench_f2_overhead` process peak RSS (~4.3–6.6 MB, not additive RSS on top of `zincos b`).

| Corpus | `.rs` Files | Symbols | Edges | `.sem` Bytes (% of G0) | Full ms (% of G0 cold) | Save ms | Load ms | Inc ms (% of G0 warm p50) | Det SHA-256 | Standalone Peak RSS KB (G0 `zincos b` RSS) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|:---:|---:|
| `zincos` | 90 | 1201 | 1111 | 114516 (16.7%) | 17.85 (41.39%) | 2.97 | 0.99 | 5.42 (235.65%) | EQUAL | 5992 (8760) |
| `ferrum_media_center` | 41 | 1247 | 1206 | 115317 (23.65%) | 11.66 (48.1%) | 2.85 | 1.06 | 3.74 (230.86%) | EQUAL | 6648 (6844) |
| `stm32f411_bmp280` | 0 | 0 | 0 | 48 (0.0%) | 0.18 (0.14%) | 2.16 | 0.00 | 0.15 (4.87%) | EQUAL | 4516 (23420) |
| `nucleo_f767zi_bmp280_mpu6050` | 0 | 0 | 0 | 60 (0.0%) | 0.20 (0.16%) | 2.14 | 0.00 | 0.18 (5.77%) | EQUAL | 4328 (23044) |
| `mytrustyhealth` | 0 | 0 | 0 | 46 (0.0%) | 4.12 (1.9%) | 2.30 | 0.00 | 3.88 (19.73%) | EQUAL | 4816 (35192) |

## Retrieval Regression (vs `baseline_v16`)

Executed against scratch copy (`/home/rodrigues/.gemini/antigravity-cli/brain/7ef0fee1-a11a-4cb3-b0cb-5fe2ee060550/scratch/f2_idx_sync/`) from each corpus's exact working directory (`cwd`), synced 1:1 with `bench_out/semantic_graph/raw/f2_overhead.json`.

- Fresh rebuild `ferrum-media-center` (`-f` into scratch idx): `rc=0`, `25.15 ms`; `FRESH_ferrum_brief`, `FRESH_ferrum_loc`, `FRESH_ferrum_g` = **3/3 EXACT SHA-256 MATCH**.
- External corpora regression: **9/9 EXACT SHA-256 & RC MATCH** (`Δ = 0`).
- `zincos` frozen idx queries: `2/4` exact (`zincos_cf`, `zincos_mem_q`); `zincos_s` & `zincos_s_json` reflect the documented F1-T5 in-place `brief` auto-rebuild of `baseline_v16/idx/zincos.zincos` (unchanged since F1-T5).

| Query | RC (now/base) | Bytes (now/base) | Time ms | SHA-256 (now/base) | Status |
|---|---:|---:|---:|---|:---:|
| `zincos_s` | 0/0 | 24/24 | 3.29 | `41737fbc7b30` / `26579ca35bef` | DIFF *(F1-T5 idx mutation)* |
| `zincos_s_json` | 0/0 | 66/66 | 0.98 | `4d170c8c04cf` / `437a94de80a1` | DIFF *(F1-T5 idx mutation)* |
| `zincos_cf` | 0/0 | 550/550 | 1.50 | `422aa82fe23e` / `422aa82fe23e` | **PASS** |
| `zincos_mem_q` | 0/0 | 10/10 | 0.65 | `d217a697ea71` / `d217a697ea71` | **PASS** |
| `ferrum_brief` | 0/0 | 4741/4741 | 2.61 | `b32614f17953` / `b32614f17953` | **PASS** |
| `ferrum_loc` | 0/0 | 972/972 | 1.27 | `cb878200ee99` / `cb878200ee99` | **PASS** |
| `ferrum_g` | 1/1 | 21/21 | 1.14 | `76eb588c7b33` / `76eb588c7b33` | **PASS** |
| `stm32f411_brief` | 0/0 | 3224/3224 | 3.14 | `8cc59e9323f8` / `8cc59e9323f8` | **PASS** |
| `stm32f411_g` | 0/0 | 1611/1611 | 1.13 | `33f3131e2641` / `33f3131e2641` | **PASS** |
| `nucleo_brief` | 0/0 | 2053/2053 | 3.23 | `35e2a39f8b64` / `35e2a39f8b64` | **PASS** |
| `nucleo_g` | 0/0 | 1206/1206 | 1.06 | `d8735ec7fa1f` / `d8735ec7fa1f` | **PASS** |
| `mth_brief` | 0/0 | 2572/2572 | 242.85 | `da441ad47939` / `da441ad47939` | **PASS** |
| `mth_loc` | 0/0 | 928/928 | 2.41 | `2edb046ab705` / `2edb046ab705` | **PASS** |
