# Zincos — Benchmark Longitudinal & Duração (Gate 5)

**Data:** 2026-12-25  
**HEAD base:** `37f36a68c45ca2a5c79191d7e4755524aba990b3` (com hardening não commitado dos Gates 1–2 em `src/session.rs` e `src/serve.rs`)  
**Script reproduzível:** [gate5_experiments.py](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/gate5_experiments.py)  
**Log bruto:** [gate5_experiments.log](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/gate5_experiments.log)  
**Tokenizer:** Nenhum instalado (`tiktoken` ausente); portanto **tokens = `NOT_MEASURED`** (apenas bytes reais medidos).  
**Definição de RAM:** Maximum Resident Set Size (`rss_pk` em KiB) reportado por `/usr/bin/time -v` do processo `zincos mcp`.

---

## 1. Auditoria da Discrepância de Hits (`4/9` vs `7/9` no Gate 3)

- **Classificação:** `METRIC_DEFINITION` (não foi ganho de recall).
- **Causa raiz comprovada:** O script anterior do Gate 3 (`bench_gate3_longitudinal.py`) avaliava `if gold in txt or env["unchanged_count"] > 0: hits += 1`. Nos turnos repetidos `T4_A`, `T5_D` e `T7_A` em `ferrum-media-center`, a consulta não recuperou o arquivo de teste esperado (`added=0, unchanged=3` referente aos arquivos não-gold `screen_inhibit.rs` / `player-engine/src/lib.rs`), mas `unchanged_count > 0` marcou falso positivo (`7/9`).
- **Recuperação real sem alteração:** `4/9` idêntico entre `A_STATELESS`, `B_FULL` e `C_DELTA` em `ferrum-media-center`, e `9/9` idêntico em `atena`.

---

## 2. Benchmark Pareado Isolado de Protocolo (`eq_full = True`)

Mesmo índice pré-construído (`zincos b`), mesmas queries (`A, B, C, A, D, E, A, B, F`), mesma sequência e reconstrução de estado no cliente (`reconstructed = (reconstructed - removed) ∪ added ∪ updated`):

| Repo | Braço | Bytes (9T) | Tokens | p50 (ms) | p95 (ms) | RAM Pico (KiB) | `tx` | Reutilizadas | Dups | Hits Reais | `eq_full` |
| :--- | :--- | ---: | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- |
| `ferrum-media-center` | `A_STATELESS` | 20,702 | `NOT_MEASURED` | 1.07 | 20.32 | 9,220 | 135 | 0 | 29 | 4/9 | `True` |
| `ferrum-media-center` | `B_FULL` | 27,779 | `NOT_MEASURED` | 1.36 | 20.79 | 9,368 | 37 | 0 | 17 | 4/9 | `True` |
| `ferrum-media-center` | `C_DELTA` | **20,329** | `NOT_MEASURED` | 1.36 | **19.55** | **9,016** | **20** | **17** | **0** | 4/9 | **`True`** |
| `atena` | `A_STATELESS` | 16,928 | `NOT_MEASURED` | 0.39 | 0.50 | 4,792 | 100 | 0 | 32 | 9/9 | `True` |
| `atena` | `B_FULL` | 26,428 | `NOT_MEASURED` | 0.48 | 0.61 | 5,112 | 45 | 0 | 21 | 9/9 | `True` |
| `atena` | `C_DELTA` | **16,207** | `NOT_MEASURED` | 0.48 | 0.60 | 4,944 | **24** | **21** | **0** | 9/9 | **`True`** |

---

## 3. Benchmark Integrado do Runtime (`plan=true`, `prefetch=true`, `CompositionalCache`, `RamPool`, `DeltaEnvelope`)

| Repo | Bytes (9T) | Tokens | p50 (ms) | p95 (ms) | RAM Pico (KiB) | Reutilizadas | `comp_cache` | Ledger (`accounted_bytes`) | Hits |
| :--- | ---: | :--- | ---: | ---: | ---: | ---: | :--- | :--- | :--- |
| `ferrum-media-center` | 20,320 | `NOT_MEASURED` | 1.40 | 40.50 | 9,044 | 17 | `4 entries / 1 hit` | `20 entries / 15,589 B` (`saved=4,857 B`) | 4/9 |
| `atena` | 16,198 | `NOT_MEASURED` | 0.49 | 16.48 | 7,140 | 21 | `6 entries / 3 hits` | `24 entries / 10,351 B` (`saved=6,469 B`) | 9/9 |

---

## 4. Auditoria de Ressincronização e Predicado `stale_ok`

- **Definição formal de `stale_ok`:** `stale_ok := (edited_path ∈ {item.path | item ∈ env.updated ∪ env.added}) ∧ (revision_after != revision_before)`.
- **Trace real de resync (`ack_seq=1` enviado quando `expected_seq=10`):**
  - `ferrum-media-center`: `reason=ack_mismatch`, `turn=11`, `recv_seq=11`, `mode=full`, `requires_resync=True`, `added=5`, `bytes=4,314`, `lat=0.75 ms`, `prior_keys=20`, `stale_ok=True`.
  - `atena`: `reason=ack_mismatch`, `turn=11`, `recv_seq=11`, `mode=full`, `requires_resync=True`, `added=5`, `bytes=3,879`, `lat=0.28 ms`, `prior_keys=24`, `stale_ok=True`.

---

## 5. Benchmark de Duração (`10`, `50`, `100` turnos em `ferrum-media-center`)

| Turnos | Cenário | Bytes | Tokens | p50 (ms) | p95 (ms) | RAM Pico (KiB) | Reutilizadas | Resyncs |
| ---: | :--- | ---: | :--- | ---: | ---: | ---: | ---: | ---: |
| 10 | `high_overlap` | 13,074 | `NOT_MEASURED` | 1.12 | 20.04 | 9,404 | 29 | 0 |
| 10 | `low_overlap` | 32,875 | `NOT_MEASURED` | 1.12 | 19.99 | 8,944 | 12 | 0 |
| 10 | `freq_edits` | 32,875 | `NOT_MEASURED` | 1.17 | 21.74 | 8,892 | 12 | 0 |
| 10 | `forced_resync` | 32,875 | `NOT_MEASURED` | 1.09 | 19.54 | 8,928 | 12 | 0 |
| 50 | `high_overlap` | 19,474 | `NOT_MEASURED` | 0.51 | 19.76 | 9,700 | 203 | 0 |
| 50 | `low_overlap` | 103,920 | `NOT_MEASURED` | 0.85 | 18.55 | 9,612 | 139 | 0 |
| 50 | `freq_edits` | 148,017 | `NOT_MEASURED` | 0.92 | 19.50 | 9,400 | 79 | 2 |
| 50 | `forced_resync` | 106,928 | `NOT_MEASURED` | 0.82 | 18.34 | 9,328 | 128 | 4 |
| 100 | `high_overlap` | 27,474 | `NOT_MEASURED` | 0.44 | 18.80 | 10,524 | 419 | 0 |
| 100 | `low_overlap` | 111,915 | `NOT_MEASURED` | 0.44 | 18.40 | 9,780 | 377 | 0 |
| 100 | `freq_edits` | 288,788 | `NOT_MEASURED` | 0.89 | 19.16 | 9,948 | 179 | 4 |
| 100 | `forced_resync` | 137,157 | `NOT_MEASURED` | 0.44 | 18.59 | 9,496 | 341 | 9 |
