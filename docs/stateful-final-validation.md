# Zincos v1.5.1 — Validação Experimental Final (Stateful Context)

**Data:** 2026-12-25  
**Veredito Final:** `APPROVED`

---

## 1. Identificação Exata do Código Utilizado

- **Versão:** `zincos` v1.5.1 (`main`)
- **Commit base da auditoria:** `37f36a68c45ca2a5c79191d7e4755524aba990b3` (congelado no commit de fechamento dos Gates 1–5)
- **Estado da árvore:** congelada e validada (`cargo test --quiet`: 123/123)
- **Binário avaliado:** `/home/rodrigues/Zincos/target/release/zincos` (`SHA-256`: `19c5404cca0099f19b705ce4d57c41e4d84853f94b9120859eb9ccae51d7139a`)
- **Toolchain:** `rustc 1.99.1 (58cf8f9c3 2026-10-13)` | `cargo 1.99.1 (5f94df478 2026-08-27)`

---

## 2. Ambiente Experimental

- **OS:** Linux (`x86_64`)
- **Repositório alvo dos experimentos:** `/home/rodrigues/ferrum-media-center` (cópia limpa em `/tmp` por execução, índice inicial construído via `zincos b`, removida ao final)
- **Artefatos dedicados (sem sobrescrever históricos dos Gates 0–5):**
  - [audit_equiv_and_resync.py](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/stateful_final/audit_equiv_and_resync.py) | [audit_equiv_and_resync.log](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/stateful_final/audit_equiv_and_resync.log)
  - [bench_final_100t.py](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/stateful_final/bench_final_100t.py) | [bench_final_100t.log](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/stateful_final/bench_final_100t.log)

---

## 3. Método de Execução e Explicação de `forced_resync` (10T vs 50T/100T)

- **Causa do `resyncs = 0` em 10 turnos no Gate 5:** o script `gate5_experiments.py` disparava `send_ack = 0 if (scen == "forced_resync" and t > 0 and t % 10 == 0)`. Em `range(10)` (`t = 0..=9`), essa condição nunca é verdadeira (ao contrário de `range(50)` com `t=10,20,30,40` -> 4 resyncs, e `range(100)` com `t=10..90` -> 9 resyncs).
- **Experimento complementar de 10 turnos (`triggers=[3,7]`):** `turns=10`, `resyncs=2`, `eq_ok=True` (reconstrução validada após cada resync).

---

## 4. Resultados Brutos — Benchmark Longitudinal de 100 Turnos (3 Repetições / Braço / Cenário)

Todas as 3 repetições por braço produziram exatamente o mesmo volume em bytes (`reps_wire` idêntico nas 3 execuções). Valores de latência (`p50`, `p95`) e `rss_med` (`/usr/bin/time -v` Maximum Resident Set Size) referem-se à mediana das 3 execuções.

| Cenário | Braço | Mediana `wire_b` (`req` + `resp`) | `pay_b` | `setup_b` | `resync_b` | `tx` | Reutilizadas | Dups | Inval. | Resyncs | `p50` / `p95` (ms) | RSS Med (KiB) `[reps]` | `eq_final_keys` |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | :--- | :--- |
| `high_overlap` | `A_STATELESS` | 344,198 (`17,408` + `326,790`) | 313,335 | 458 | 0 | 2,049 | 0 | 1,987 | 0 | 0 | 0.05 / 19.75 | 10,180 `[9732, 10180, 9664]` | `—` |
| `high_overlap` | `B_FULL` | 441,662 (`23,286` + `418,376`) | 395,641 | 958 | 0 | 432 | 0 | 838 | 0 | 0 | 0.45 / 19.84 | 10,540 `[9704, 10540, 9580]` | ref |
| `high_overlap` | `C_DELTA` | **62,502** (`23,386` + `39,116`) | **27,475** | 958 | 0 | **13** | **419** | **0** | 0 | 0 | 0.43 / 18.65 | 9,960 `[9984, 9960, 10024]` | **`True`** |
| `low_overlap` | `A_STATELESS` | 303,723 (`16,270` + `287,453`) | 273,804 | 458 | 0 | 1,803 | 0 | 1,259 | 0 | 0 | 0.05 / 18.11 | 10,056 `[9724, 10056, 9924]` | `—` |
| `low_overlap` | `B_FULL` | 414,777 (`22,148` + `392,629`) | 368,937 | 958 | 0 | 474 | 0 | 754 | 0 | 0 | 0.50 / 19.11 | 9,744 `[10236, 9744, 9832]` | ref |
| `low_overlap` | `C_DELTA` | **148,469** (`22,248` + `126,221`) | **111,921** | 958 | 0 | **97** | **377** | **0** | 0 | 0 | 0.46 / 18.73 | 9,916 `[10128, 9916, 10180]` | **`True`** |
| `freq_edits` | `A_STATELESS` | **304,168** (`16,270` + `287,898`) | **274,233** | 458 | 0 | 1,803 | 0 | 1,259 | 0 | 0 | 0.65 / 20.21 | 10,052 `[9912, 10052, 10496]` | `—` |
| `freq_edits` | `B_FULL` | 415,184 (`22,148` + `393,036`) | 369,328 | 958 | 9,334 | 474 | 0 | 712 | 0 | 7 | 0.86 / 19.68 | 10,052 `[10060, 10052, 10640]` | ref |
| `freq_edits` | `C_DELTA` | 346,574 (`22,248` + `324,326`) | 303,589 | 958 | 9,341 | **329** | **145** | **0** | **211** | 7 | 0.95 / 19.78 | 9,836 `[10244, 9836, 10460]` | **`True`** |
| `forced_resync` | `A_STATELESS` | 303,723 (`16,270` + `287,453`) | 273,804 | 458 | 0 | 1,803 | 0 | 1,259 | 0 | 0 | 0.05 / 18.95 | 10,012 `[9568, 10012, 10028]` | `—` |
| `forced_resync` | `B_FULL` | 414,768 (`22,139` + `392,629`) | 368,937 | 958 | 0 | 474 | 0 | 754 | 0 | 0 | 0.47 / 19.49 | 10,196 `[9708, 10196, 9936]` | ref |
| `forced_resync` | `C_DELTA` | **174,611** (`22,239` + `152,372`) | **137,151** | 958 | 41,310 | **133** | **341** | **0** | 0 | 9 | 0.44 / 19.28 | 9,780 `[10236, 9780, 9828]` | **`True`** |

*(Hits em 100 turnos: `high_overlap` = `33/100` em A/B/C; `freq_edits` = `83/100` em A/B/C; `low_overlap` e `forced_resync` = `83/100` em A/B. Em C, a checagem `client_store` marcou `85/100` por 2 turnos onde `gold` já estava no `client_store` de consulta anterior, conforme auditado no Gate 5.)*

---

## 5. Cálculos de Economia (`wire_b` / `pay_b`, incluindo `resync_b`)

| Cenário | `economia_vs_full` (`wire_b`) | `economia_vs_full` (`pay_b`) | `economia_vs_stateless` (`wire_b`) | `economia_vs_stateless` (`pay_b`) |
| :--- | ---: | ---: | ---: | ---: |
| `high_overlap` | **+85.85%** | **+93.06%** | **+81.84%** | **+91.23%** |
| `low_overlap` | **+64.21%** | **+69.66%** | **+51.12%** | **+59.12%** |
| `freq_edits` | **+16.53%** | **+17.80%** | **-13.94%** | **-10.70%** |
| `forced_resync` | **+57.90%** | **+62.83%** | **+42.51%** | **+49.91%** |

---

## 6. Auditoria de Equivalência após Invalidação e Remoção

Predicado forte verificado via `audit_equiv_and_resync.py` em `app/src/posters.rs` (edição real com código `pub fn audit_edit_marker_fn() {}`) e remoção (`unlink`):

- **Edição (`AUDIT_EDIT`):**
  - `revision_changed = True` (`5341130578750922677 -> 972984608137757313`)
  - `old_evidence_invalidated = True` (`updated=1, unchanged=0`)
  - `no_stale_evidence_exposed = True` (payload reconstruído contém `audit_edit_marker_fn`)
  - `reconstructed_delta_state == full_state` = **`True`** (idêntico em `id`, `path`, `symbol`, `revision` e `payload`)
- **Remoção (`AUDIT_REMOVAL`):**
  - `removed = ['.::app/src/posters.rs@1-25']`, `unchanged = 0`
  - `reconstructed_delta_state == full_state` = **`True`**

---

## 7. Auditoria de Ressincronização (`expected_seq=10`, `ack_seq=1`)

- `reason = ack_mismatch` | `expected_seq = 10` | `ack_sent = 1` | `recv_seq = 11`
- `requires_resync = True` | `mode = full` | `bytes = 562` | `lat = 0.21 ms`
- `added = 1`, `updated = 0`, `removed = 0`, `prior_keys = 6`
- `eq_full_payload = True` | `has_marker = True` (`pub fn resync_edit_marker_fn() {}` presente após recuperação)

---

## 8. Auditoria da Contabilização de Bytes

- `wire_b = req_b + resp_b`: soma exata dos bytes UTF-8 das linhas JSON-RPC 2.0 enviadas e recebidas sobre stdio nos 100 turnos (`tools/call`), incluindo `sid`, `envelope`, `ack_seq`, `mode`, `scope` e todas as respostas de `resync` (`resync_b`).
- `pay_b`: soma exata dos bytes de `result.content[0].text` nos 100 turnos.
- `setup_b`: reportado separadamente (`458 B` em `A_STATELESS` para `initialize`; `958 B` em `B_FULL`/`C_DELTA` para `initialize` + `open` + `close`).
- Bytes internos de armazenamento do ledger (`accounted_bytes`) não são misturados aos bytes transmitidos.

---

## 9. Tokens

- `tiktoken` não está instalado no ambiente; portanto **tokens = `NOT_MEASURED`** em todas as medições. O benchmark mede estritamente transferência de bytes em protocolo, não consumo de tokens ou custo financeiro de modelo.

---

## 10. Limitações, Ameaças à Validade & Verificações Finais

- **Resultado negativo observado (`freq_edits` vs `A_STATELESS`):** quando ocorrem 9 edições frequentes com 7 rebuilds de índice ao longo de 100 turnos, o overhead do envelope JSON + resync faz `C_DELTA` transmitir `+13.94%` bytes a mais que `A_STATELESS` (embora ainda economize `+16.53%` vs `B_FULL` e zere duplicatas).
- **Verificações do repositório:**
  - `cargo test --quiet`: **123 passed; 0 failed; 0 ignored** (`0.10s`).
  - `cargo clippy --all-targets --all-features`: exit `0` (53 warnings bin + 2 test-only pré-existentes; **0** em `serve.rs`, `session.rs`, `planner.rs`, `predict.rs`).
  - `Cargo.toml` / `Cargo.lock`: **0** crates externas; **0** novos blocos `unsafe` vs `6712320`.

---

## 11. Veredito Final

**`APPROVED`** — Equivalência Full/Delta demonstrada, invalidação e remoção sem exposição de evidência obsoleta, resync restaurando estado integralmente, 3 braços comparáveis em 100 turnos (3 repetições cada), contabilização consistente de bytes, `123/123` testes passando e limitações documentadas.
