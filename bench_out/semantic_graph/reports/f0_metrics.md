# F0-T3 — Baseline Metrics, Determinism & Regression Query Freeze (Zincos v1.6.x)

## 1. Binary
- Path: `/home/rodrigues/Zincos/target/release/zincos`
- Size: `2146904` bytes (`2.1M`)
- SHA-256: `8cbd8ed43c2e5bd6b1fd8ce17a18ca44c0fbce0b26636a3a180baf9688e9b0c5`
- Timing tool: `/usr/bin/time -v` (available)

## 2. Corpora
| Corpus | Path | Status | Git HEAD | Files (excl. `.git`/`target`/`node_modules`) |
| --- | --- | --- | --- | ---: |
| `zincos` | `/home/rodrigues/Zincos` | FOUND | `58bdc9376241` | 180 |
| `ferrum_media_center` | `/home/rodrigues/ferrum-media-center` | FOUND | `29b762f686f4` | 190 |
| `stm32f411_bmp280` | `/home/rodrigues/stm32f411_bmp280` | FOUND | `c315975014b5` | 311 |
| `nucleo_f767zi_bmp280_mpu6050` | `/home/rodrigues/nucleo_f767zi_bmp280_mpu6050` | FOUND | `b01ae2f9deae` | 317 |
| `mytrustyhealth` | `/home/rodrigues/Documentos/mytrustyhealth` | FOUND | `1553cdd87897` | 88922 |

## 3. Index Build (`zincos b`) — 5 reps (rep 1 cold, reps 2..5 warm)
| Corpus | Cold ms | Warm p50 ms | p50 ms | p95 ms | Min ms | Max ms | Peak RSS KB | Index Bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `zincos` | 43.13 | 2.30 | 2.30 | 34.97 | 1.79 | 43.13 | 8760 | 685532 |
| `ferrum_media_center` | 24.24 | 1.62 | 1.62 | 19.74 | 1.37 | 24.24 | 6844 | 487545 |
| `stm32f411_bmp280` | 125.80 | 3.08 | 3.08 | 101.34 | 2.76 | 125.80 | 23420 | 1812007 |
| `nucleo_f767zi_bmp280_mpu6050` | 125.25 | 3.12 | 3.12 | 100.85 | 2.68 | 125.25 | 23044 | 1851276 |
| `mytrustyhealth` | 217.14 | 19.67 | 19.67 | 177.96 | 18.85 | 217.14 | 35192 | 4911762 |

## 4. Regression Queries (5 reps each, SHA-256 determinism)
| Query ID | Corpus | Class | RC | Bytes | p50 ms | p95 ms | Min ms | Max ms | Det (5/5) | SHA-256 (prefix) |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| `zincos_s` | `zincos` | `s` | 0 | 24 | 1.09 | 1.32 | 0.97 | 1.36 | True | `26579ca35bef` |
| `zincos_s_json` | `zincos` | `s` | 0 | 66 | 1.01 | 1.15 | 0.92 | 1.18 | True | `437a94de80a1` |
| `zincos_m` | `zincos` | `m` | 0 | 1954 | 4.38 | 4.48 | 4.03 | 4.49 | True | `3ad34eb27f76` |
| `zincos_ctx` | `zincos` | `ctx` | 0 | 1580 | 2.68 | 2.97 | 2.47 | 3.02 | True | `58c96490024b` |
| `zincos_brief` | `zincos` | `brief` | 0 | 3406 | 49.44 | 50.41 | 49.21 | 50.55 | True | `5e5ce874b13b` |
| `zincos_loc` | `zincos` | `loc` | 0 | 870 | 1.23 | 1.30 | 1.09 | 1.31 | True | `7876ce188f5e` |
| `zincos_cf` | `zincos` | `cf` | 0 | 550 | 0.89 | 1.01 | 0.88 | 1.04 | True | `422aa82fe23e` |
| `zincos_g` | `zincos` | `g` | 0 | 2569 | 1.26 | 1.39 | 1.14 | 1.41 | True | `691840f4312f` |
| `zincos_sig` | `zincos` | `sig` | 0 | 247 | 0.92 | 1.07 | 0.76 | 1.08 | True | `671c00813ba2` |
| `zincos_x` | `zincos` | `x` | 0 | 4164 | 1.37 | 1.39 | 1.16 | 1.39 | True | `abc8bb0a0289` |
| `zincos_mem_q` | `zincos` | `mem` | 0 | 10 | 0.60 | 0.64 | 0.59 | 0.64 | True | `d217a697ea71` |
| `ferrum_brief` | `ferrum_media_center` | `brief` | 0 | 4741 | 1.92 | 2.06 | 1.78 | 2.09 | True | `b32614f17953` |
| `ferrum_loc` | `ferrum_media_center` | `loc` | 0 | 972 | 1.09 | 1.10 | 1.05 | 1.10 | True | `cb878200ee99` |
| `ferrum_g` | `ferrum_media_center` | `g` | 1 | 21 | 1.11 | 1.24 | 1.09 | 1.26 | True | `76eb588c7b33` |
| `stm32f411_brief` | `stm32f411_bmp280` | `brief` | 0 | 3224 | 1.81 | 1.91 | 1.66 | 1.94 | True | `8cc59e9323f8` |
| `stm32f411_g` | `stm32f411_bmp280` | `g` | 0 | 1611 | 1.07 | 1.14 | 1.01 | 1.16 | True | `33f3131e2641` |
| `nucleo_brief` | `nucleo_f767zi_bmp280_mpu6050` | `brief` | 0 | 2053 | 1.30 | 1.46 | 1.17 | 1.50 | True | `35e2a39f8b64` |
| `nucleo_g` | `nucleo_f767zi_bmp280_mpu6050` | `g` | 0 | 1206 | 1.03 | 1.21 | 0.95 | 1.24 | True | `d8735ec7fa1f` |
| `mth_brief` | `mytrustyhealth` | `brief` | 0 | 2572 | 234.65 | 236.22 | 229.31 | 236.34 | True | `da441ad47939` |
| `mth_loc` | `mytrustyhealth` | `loc` | 0 | 928 | 2.11 | 2.26 | 1.82 | 2.26 | True | `2edb046ab705` |

## 5. Artifacts & Caveats
- Raw freeze dir: `/home/rodrigues/Zincos/bench_out/semantic_graph/raw/baseline_v16/`
- Manifest: `queries.json`, raw outputs: `*.out`, checksums: `sha256sums.txt`, structured metrics: `metrics.json`.
- Indexes were written with `-o` inside `raw/baseline_v16/idx/` so external repos were not dirtied.
- Caveat: `ferrum_g` (`zincos g "fn main" crates`) returned `rc=1` (no match or literal pattern miss in `crates`), frozen as-is for baseline fidelity.
- Caveat: `zincos_mem_q` returned empty/minimal (`10` bytes) since no episodic memory file was populated.
- All 20/20 frozen queries achieved 5/5 byte-identical SHA-256 determinism.
