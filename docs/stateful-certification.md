# Zincos v1.5.1 — Relatório Final de Certificação & Gate 5

**HEAD base:** `37f36a68c45ca2a5c79191d7e4755524aba990b3` (`main`)  
**Estado da árvore:** congelada após Gates 1–5 (`src/serve.rs`, `src/session.rs` e `docs/`)  
**Toolchain:** `rustc 1.99.1 (58cf8f9c3 2026-10-13)` | `cargo 1.99.1 (5f94df478 2026-08-27)`  
**Veredito Gate 5:** `APPROVED`

---

## 1. Matriz de 20 Invariantes (Verificados por Testes Reais)

Comando executado: `cargo test --quiet` (**123 passed; 0 failed; 0 ignored**, `0.09s`).

| ID | Invariante | Arquivo | Teste Nominal | Resultado |
| :---: | :--- | :--- | :--- | :--- |
| 01 | Reload válido | `src/serve.rs` | `serve::tests::ram_index_generation_increments_on_reload_and_rebuild` | `PASS` |
| 02 | Reload inválido | `src/serve.rs` | `serve::tests::ram_index_failed_reload_preserves_previous_snapshot` | `PASS` |
| 03 | Preservação integral do snapshot anterior | `src/serve.rs` | `serve::tests::ram_index_failed_reload_preserves_previous_snapshot` | `PASS` |
| 04 | Reload idempotente | `src/serve.rs` | `serve::tests::ram_index_idempotent_reload_preserves_generation_and_cache` | `PASS` |
| 05 | Identidade de geração e fingerprint | `src/session.rs`, `src/serve.rs` | `session::tests::fnv1a64_bytes_is_deterministic_and_delimited`, `serve::tests::ram_pool_cross_repo_index_identity_isolation` | `PASS` |
| 06 | Falha durante reconstrução automática | `src/serve.rs` | `serve::tests::gate2_adversarial_auto_rebuild_failure_and_ack_variants` | `PASS` |
| 07 | Isolamento entre sessões | `src/session.rs`, `src/serve.rs` | `session::tests::session_manager_isolates_state_and_response_seq`, `serve::tests::mcp_managed_session_lifecycle_isolates_delta_and_seq` | `PASS` |
| 08 | Isolamento entre repositórios | `src/session.rs`, `src/serve.rs` | `session::tests::session_state_per_repo_generation_isolation`, `serve::tests::ram_pool_cross_repo_index_identity_isolation` | `PASS` |
| 09 | ACK correto, atrasado, inválido e ausente | `src/session.rs`, `src/serve.rs` | `session::tests::gate2_adversarial_eviction_replay_and_overlapping_scopes`, `serve::tests::gate2_adversarial_auto_rebuild_failure_and_ack_variants` | `PASS` |
| 10 | Perda de resposta | `src/serve.rs` | `serve::tests::gate2_adversarial_auto_rebuild_failure_and_ack_variants` | `PASS` |
| 11 | Replay de requisição | `src/serve.rs` | `serve::tests::gate2_adversarial_auto_rebuild_failure_and_ack_variants` | `PASS` |
| 12 | Sequência duplicada (não ocorre) | `src/serve.rs` | `serve::tests::gate2_adversarial_auto_rebuild_failure_and_ack_variants` | `PASS` |
| 13 | Evicção do ledger (sem falso `unchanged`) | `src/session.rs` | `session::tests::gate2_adversarial_eviction_replay_and_overlapping_scopes` | `PASS` |
| 14 | Limite de entradas (`max_entries`) | `src/session.rs` | `session::tests::ledger_evicts_lowest_hit_when_at_max_entries` | `PASS` |
| 15 | Limite de bytes (`max_bytes`) | `src/session.rs` | `session::tests::ledger_with_limits_byte_budget_eviction_and_oversized_item` | `PASS` |
| 16 | TTL e encerramento | `src/session.rs`, `src/serve.rs` | `session::tests::session_manager_expiration_tracks_metrics_and_explicit_error`, `serve::tests::mcp_managed_session_lifecycle_isolates_delta_and_seq` | `PASS` |
| 17 | Alteração e remoção de evidências | `src/session.rs`, `src/serve.rs` | `session::tests::ledger_same_mtime_edit_with_changed_content_revision_invalidates_cached`, `session::tests::ledger_missing_file_mtime_none_never_cached`, `serve::tests::mcp_file_modification_and_deletion_invalidates_cached_evidence_deterministically` | `PASS` |
| 18 | Escopos sobrepostos | `src/session.rs` | `session::tests::gate2_adversarial_eviction_replay_and_overlapping_scopes` | `PASS` |
| 19 | Equivalência semântica Full vs Delta | `src/session.rs` | `session::tests::context_delta_full_to_delta_and_state_equivalence` | `PASS` |
| 20 | Compatibilidade stateless | `src/serve.rs` | `serve::tests::mcp_stateful_end_to_end_lifecycle_and_stateless_compat` | `PASS` |

---

## 2. Auditoria de Dependências & `unsafe`

- `Cargo.toml` / `Cargo.lock`: **0 crates externas**; **0 dependências transitivas** (Rust `std` puro).
- `git diff 6712320 -- src/ | grep -n "^[+-].*unsafe"`: **0 alterações de `unsafe`** em relação ao commit-base `6712320`.
- `git diff 37f36a68c45ca2a5c79191d7e4755524aba990b3 -- src/ | grep -n "^[+-].*unsafe"`: **0 alterações de `unsafe`** em relação ao commit-base Stateful `37f36a6`.

---

## 3. Fechamento Metodológico & Limitações

- **Discrepância de hits do Gate 3 (`4/9` vs `7/9`):** auditada e classificada como **`METRIC_DEFINITION`** (falso positivo do script anterior ao checar `unchanged_count > 0`). Com reconstrução de estado real no cliente (`eq_full=True`), `A_STATELESS`, `B_FULL` e `C_DELTA` possuem exatamente a mesma taxa de acerto (`4/9` em `ferrum-media-center`, `9/9` em `atena`).
- **Tokens:** `tiktoken` não instalado no ambiente; todas as medições de volume no Gate 5 reportam **bytes exatos** e marcam tokens como **`NOT_MEASURED`** (sem estimativa `bytes/4`).
- **Limitações conhecidas:** `IndexGeneration` reside em RAM/TSV (não em cabeçalhos `Z2C`/`ZBND1`); `zincos_extract` com ID `b36` sem path usa `Graph::load`; 1 aviso pré-existente de `dead_code` em `src/intel.rs:1987`.

---

## 4. Documentos Relacionados

- [stateful-context-roadmap.md](stateful-context-roadmap.md)
- [stateful-baseline.md](stateful-baseline.md)
- [CONTEXT_RUNTIME.md](CONTEXT_RUNTIME.md)
- [stateful-benchmark.md](stateful-benchmark.md)
