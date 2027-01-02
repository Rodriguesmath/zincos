# Phase 8 Protocol & Pre-Evaluation Ground Truth (F8-T2)

Status: FROZEN BEFORE BENCHMARK EXECUTION (Gate G7 approved)
Manifest: `bench_out/semantic_graph/manifests/corpora_env.json`
Baseline control: `bench_out/semantic_graph/raw/baseline_v16/`
Raw output dir: `bench_out/semantic_graph/raw/f8/`

## 1. Strict Evaluation Splits (Zero Dev→Holdout Leakage)

| Split | Language | Corpus | Role |
|---|---|---|---|
| `synthetic` | Rust + C | `bench_out/semantic_graph/fixtures/synthetic_bench/` | Annotated synthetic micro-benchmark (positive, ambiguous, negative) |
| `real_dev` | Rust | `/home/rodrigues/Zincos` | Dev corpus used during F1–F4 |
| `real_dev` | C | `/home/rodrigues/stm32f411_bmp280` | Dev corpus used during F5–F6 |
| `real_holdout` | Rust | `/home/rodrigues/ferrum-media-center` | Real Rust holdout (4 app traits, external `slint` traits) |
| `real_holdout` | C | `/home/rodrigues/nucleo_f767zi_bmp280_mpu6050` | Real C holdout (`bmp280_t` + `Mpu6050_InitWithBus`) |
| `regression_control` | Mixed | `/home/rodrigues/Documentos/mytrustyhealth` + all above | Frozen ranking regression control (§18) |

## 2. Frozen Pre-Evaluation Ground Truth (Positive & Negative Checks)

### A. Synthetic Annotated Suite (Rust + C)
- **Rust Positive (`EXACT`/`SCOPED`/`POSSIBLE_TARGET`):**
  1. `H264 --IMPLEMENTS--> Decoder` (`Exact`)
  2. `VP9 --IMPLEMENTS--> Decoder` (`Exact`)
  3. `H264::decode --IMPLEMENTS--> Decoder::decode` (`Exact`)
  4. `VP9::decode --IMPLEMENTS--> Decoder::decode` (`Exact`)
  5. `use_direct --METHOD_CALL--> H264::decode` (`Exact`)
  6. `use_default --METHOD_CALL--> Codec::name` (`Exact`, `default_trait_method_fallback`)
  7. `use_dyn --POSSIBLE_TARGET--> H264::decode` (`Ambiguous`, `TraitDispatch`)
  8. `use_dyn --POSSIBLE_TARGET--> VP9::decode` (`Ambiguous`, `TraitDispatch`)
  9. `use_gen --POSSIBLE_TARGET--> H264::decode` (`Ambiguous`, `TraitDispatch`)
  10. `use_gen --POSSIBLE_TARGET--> VP9::decode` (`Ambiguous`, `TraitDispatch`)
- **Rust Negative (forbidden as `EXACT`):**
  1. `use_dyn --METHOD_CALL--> H264::decode` (FORBIDDEN)
  2. `use_dyn --METHOD_CALL--> VP9::decode` (FORBIDDEN)
  3. `use_gen --METHOD_CALL--> H264::decode` (FORBIDDEN)
  4. `LocalType --IMPLEMENTS--> Display` (FORBIDDEN)
  5. `ext_call --METHOD_CALL--> bar` (leading `::ext::Foo::bar`, FORBIDDEN)
  6. `Dummy::name` symbol fabricated (FORBIDDEN)
- **C Positive:**
  1. `ops_t --OWNS--> on_frame` (`c.struct.fn_ptr_field`)
  2. `ops_t.on_frame --CALLBACK--> handle_frame_a` (`CallbackDispatch`)
  3. `ops_t.on_frame --CALLBACK--> handle_frame_b` (`CallbackDispatch`)
  4. `invoke_ops --POSSIBLE_TARGET--> handle_frame_a` (`Ambiguous`, `CallbackDispatch`)
  5. `invoke_ops --POSSIBLE_TARGET--> handle_frame_b` (`Ambiguous`, `CallbackDispatch`)
- **C Negative (forbidden):**
  1. `ops_t --OWNS--> id` as `c.struct.fn_ptr_*` (FORBIDDEN)
  2. `ops_t.on_frame --CALLBACK--> bad_sig_cb` (FORBIDDEN)
  3. `invoke_ops --CALL--> handle_frame_a` (FORBIDDEN)
  4. `invoke_ops --METHOD_CALL--> handle_frame_a` (FORBIDDEN)

### B. Real Dev Ground Truth
- **`zincos` (Rust):**
  - Positive: `RamPool --IMPLEMENTS--> RamStore`
  - Negative: zero `IMPLEMENTS` edges targeting std traits (`Display`, `Debug`, `Clone`, `Default`, `Drop`, `From`, `Into`, `Send`, `Sync`)
- **`stm32f411_bmp280` (C):**
  - Positive: `bmp280_t.read --CALLBACK--> stm32_spi_read`, `bmp280_t.read --CALLBACK--> stm32_i2c_read`, `bmp280_t.write --CALLBACK--> stm32_spi_write`, `bmp280_t.write --CALLBACK--> stm32_i2c_write`, `bmp280_t.delay_ms --CALLBACK--> stm32_delay_ms`
  - Negative: `bmp280_t.dev_addr` & `bmp280_t.t_fine` MUST have 0 `Callback` edges; 0 `Call`/`MethodCall` with `CallbackDispatch`

### C. Real Holdout Ground Truth (Zero Tuning Leakage)
- **`ferrum_media_center` (Rust):**
  - Positive: `MpvPlayer --IMPLEMENTS--> PlayerEngine`, `KodiBridge --IMPLEMENTS--> AddonProvider`, `GilrsDevice --IMPLEMENTS--> InputDevice`, `SyntheticDevice --IMPLEMENTS--> InputDevice`
  - Negative: zero `Exact` `IMPLEMENTS` edges targeting external `slint` traits (`Platform`, `EventLoopProxy`); zero `Exact` `MethodCall` with `TraitDispatch`
- **`nucleo_f767zi_bmp280_mpu6050` (C):**
  - Positive: `bmp280_t.read --CALLBACK--> stm32_i2c_read`, `bmp280_t.write --CALLBACK--> stm32_i2c_write`, `bmp280_t.delay_ms --CALLBACK--> stm32_delay_ms`, `Mpu6050_InitWithBus --CALLBACK--> Mpu6050_HalRead`, `Mpu6050_InitWithBus --CALLBACK--> Mpu6050_HalWrite`
  - Negative: `bmp280_t.dev_addr` MUST have 0 `Callback` edges; 0 `Call`/`MethodCall` with `CallbackDispatch`

## 3. Required Metrics & Statistical Protocol
- **Repetitions:** `>= 5` repetitions for every latency measurement; report **cold** (`.sem` missing / `--rebuild`) and **warm** (`.sem` cached) separately (`p50`, `p95`, `min`, `max`).
- **Metrics per split/language/relation/evidence:** `TP`, `FP`, `FN`, `precision`, `recall`, `F1`, `unresolved_count`, `ambiguous_count`, `false_exact`, `determinism_sha256_match`, `sem_bytes`, `rss_kb`, `binary_bytes`.
- **§18 Regression Control:**
  - Run `bench_out/semantic_graph/verify_regression.py` against scratch copy of `baseline_v16/idx/` (`ext_exact = 9/9`, `fresh_exact = 3/3`).
  - Run MCP stateful session + `DeltaEnvelope` parity check (`zincos_session` open -> `zincos_brief` full -> follow-up `ack_seq` delta -> `added: []`, `requires_resync: false`) on `Zincos` and `mytrustyhealth` (explicitly closing the G0 stateful proxy gap!).
- **Honesty rule:** Never omit negative results or `UNRESOLVED` counts. Investigate every `false_exact` and every holdout `FN`.
