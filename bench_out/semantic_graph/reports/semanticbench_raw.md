# SemanticBench Raw Report (Phase 8)

- Binary: `/home/rodrigues/Zincos/target/release/zincos` (2654888 bytes, sha256 `d3170ede9514f73b...`)
- Reps: `5`
- Timestamp UTC: `2026-12-27T02:09:31Z`

## Split: `synthetic`

| Corpus | TP | FP | FN | Precision | Recall | F1 | false_exact | unresolved | ambiguous | .sem B | Cold p50/p95 ms | Warm p50/p95 ms | Cold RSS KB | SHA-256 det |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `synthetic_bench` | 15 | 0 | 0 | 1.0000 | 1.0000 | 1.0000 | 0 | 4 | 6 | 6029 | 10.20/10.93 | 1.38/1.88 | 4272 | True |

## Split: `real_dev`

| Corpus | TP | FP | FN | Precision | Recall | F1 | false_exact | unresolved | ambiguous | .sem B | Cold p50/p95 ms | Warm p50/p95 ms | Cold RSS KB | SHA-256 det |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `zincos` | 1 | 0 | 0 | 1.0000 | 1.0000 | 1.0000 | 0 | 1 | 0 | 735620 | 51.34/52.51 | 5.40/5.76 | 12108 | True |
| `stm32f411_bmp280` | 5 | 0 | 0 | 1.0000 | 1.0000 | 1.0000 | 0 | 0 | 0 | 989450 | 116.26/116.81 | 15.38/16.30 | 22472 | True |

## Split: `real_holdout`

| Corpus | TP | FP | FN | Precision | Recall | F1 | false_exact | unresolved | ambiguous | .sem B | Cold p50/p95 ms | Warm p50/p95 ms | Cold RSS KB | SHA-256 det |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| `ferrum_media_center` | 4 | 0 | 0 | 1.0000 | 1.0000 | 1.0000 | 0 | 2 | 0 | 423554 | 32.95/34.30 | 4.12/4.36 | 8976 | True |
| `nucleo_f767zi_bmp280_mpu6050` | 5 | 0 | 0 | 1.0000 | 1.0000 | 1.0000 | 0 | 0 | 0 | 958536 | 109.34/110.48 | 14.68/15.26 | 21892 | True |

## §18 Retrieval Regression Control

- Exit code: `0`
- `ext_exact`: `9/9`
- `fresh_exact`: `3/3`

## MCP Stateful `DeltaEnvelope` Check

| Corpus | Query | full_mode | full_seq | delta_mode | added_len | requires_resync | Pass |
|---|---|---|---|---|---:|---|---|
| `zincos` | `semantic graph` | `full` | `1` | `delta` | 0 | `False` | `True` |
| `mytrustyhealth` | `auth login` | `full` | `1` | `delta` | 0 | `False` | `True` |

