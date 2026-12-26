# Zincos Stateful Context — Gate 0: Baseline e Reconciliação Arquitetural

**Data:** 2026-12-25  
**HEAD congelado:** `37f36a68c45ca2a5c79191d7e4755524aba990b3`  
**Branch:** `main` (`git status -s` limpo antes da atualização deste documento)  
**Toolchain:** `rustc 1.99.1 (58cf8f9c3 2026-10-13)` | `cargo 1.99.1 (5f94df478 2026-08-27)`  
**Dependências externas:** `0` (`Cargo.toml` e `Cargo.lock` sem crates externas nem transitivas)

---

## 1. Estado do Repositório e Commits Relacionados

- **Commit-base pré-runtime:** `6712320` (`feat(grep): add -a/--all flag and auto-uncap single-file searches`)
- **Commits relacionados (11 commits sobre `6712320`):**
  - `e5dff21` — Fase 1: `src/session.rs` (`SessionState`, `ContextLedger`, `IndexState`), geração monotônica, `atomic_write`, MCP `delta`.
  - `b692fce` — Fase 2: `src/planner.rs`, `CompositionalCache`, `TaskMemoryStore`, MCP `plan` e `zincos_memory`.
  - `f9268ce` — Fase 3: `src/predict.rs` (`prefetch`, `simulate_counterfactual`, `temporal_profile`, `adapt_plan`).
  - `e73b837` — Fase 4: CLI `cf`/`temporal`, MCP `zincos_session`, `docs/CONTEXT_RUNTIME.md`.
  - `fd2822f` — Fix de escopo por query em `apply_delta_loc`.
  - `9b6d440` — `zincos_brief` em `RamIndex`, `zincos_sig` em `CompositionalCache`, `is_non_test_noise`.
  - `432aabd` — Flags opt-in `exact` (`loc`) e `rank`/`per_file` (`grep`).
  - `5cced16` — Flag opt-in `exact` em `zincos_brief`.
  - `cee3660` — `concise` em `brief`, auto-`exact` via `Planner`, `SKIP_DIRS` worktrees, `RamPool` LRU (4 repos), TSV `save_to_tsv`/`load_from_tsv`.
  - `6eb36e6` — `zincos_ctx` e `zincos_impact` via `RamIndex::idx_bytes` + `hist_str`.
  - `37f36a6` — Etapas 00–08 Stateful Context (`IndexIdentity`, `SessionManager`, `inspect_delta`/`commit_delivered` + `MAX_LEDGER_BYTES`, `DeltaEnvelope` + `ack_seq`, `file_content_revision` + `resync_required`, `SessionLimits` + `metrics`, docs).
- **Documentação vs. Implementação:**
  - `docs/stateful-context-roadmap.md` **não existe** no repositório (`docs/` contém `CONTEXT_RUNTIME.md`, `stateful-baseline.md`, `stateful-benchmark.md`, `hypotheses_150.md`, `figures/`). A especificação usada foi `/home/rodrigues/Downloads/zincos-stateful-context-spec.md`.
  - Implementação efetiva reside em `src/session.rs` (3.395L diff líquido), `src/serve.rs`, `src/planner.rs`, `src/predict.rs`, `src/tools.rs`, `src/graph.rs`, `src/intel.rs`, `src/grep.rs`, `src/scan.rs`, `src/main.rs`.

---

## 2. Inventário do Runtime Residente & Reload Transacional (`src/serve.rs`)

- **`RamIndex` (`src/serve.rs:201`):** mantém `idx_path`, `bnd_path`, `mtime`, `bundle: Option<(MappedBuf, BundleSpans)>`, `ram_fg: Option<OwnedFastLoc>`, `ram_inv: Option<FlatInv3>`, `ram_scratch: Option<RamScratch>`, buffers fallback (`idx_fallback`, `inv_fallback`, `ninv_fallback`, `hist_fallback`), `cache: FxHashMap<String, String>` (256 entradas), `reloads`, `generation: u64` e `fingerprint: u64`.
- **`RamPool` (`src/serve.rs:952`):** pool LRU de até `4` `RamIndex` simultâneos (`RamStore` trait), evitando descarte ao alternar repositórios no `serve_mcp`.
- **`MappedBuf` (`src/serve.rs:128-195`):** `mmap` read-only (`MAP_PRIVATE`) sobre `ZBND1` (únicos `unsafe` de `serve.rs`, pré-existentes desde `6712320`).
- **Publicação do bundle (`write_bundle`, `src/serve.rs:31`) e `Graph::save` (`src/graph.rs`):** escrita atômica via `OpenOptions::create_new(true)` (`.tmp.<pid>.<ns>`) + `rename` + limpeza em erro.
- **Reload transacional (`RamIndex::reload`, `src/serve.rs:269` & `check_reload`, `L259`):**
  - Valida `OwnedFastLoc::from_bytes` e `FlatInv3::from_zinv3_bytes` e calcula `fingerprint` FNV-1a em variáveis locais **antes** de mutar `self`.
  - Em falha de leitura/parsing, retorna `Err(...)` preservando integralmente `generation`, `fingerprint`, `bundle`, `ram_fg`, `ram_inv` e `cache` anteriores, e `serve.rs` marca `session.mark_resync_required(&repo_key)`.
  - Em reload com bytes idênticos (`new_fingerprint == self.fingerprint`), apenas atualiza `mtime` sem incrementar `generation` nem limpar `cache` (idempotente).
  - `mtime` atua apenas como gatilho de verificação; a identidade é `(IndexGeneration, content_fingerprint)`.

---

## 3. Mapa das Ferramentas MCP (`mcp_tools_list_json`, `src/serve.rs:730`)

| Tool | Usa `RamIndex`/`RamPool` | Abre/Reconstrói Índice | Acesso Direto a Disco | Usa Cache | Saída | Participa do Ledger |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `zincos_brief` | Sim (`RamIndex::loc_with_opts`) | Sim (`ensure_mcp_idx` + auto-rebuild) | Sim (`SLICE`/`SIG` + `file_content_revision`) | `RamIndex::cache` + `CompositionalCache` | Texto ou `DeltaEnvelope` JSON | Sim (`delta`/`envelope`) |
| `zincos_loc` | Sim (`RamIndex::loc_with_opts`) | Sim (`ensure_mcp_idx` + auto-rebuild) | `file_mtime_ns` / `file_content_revision` | `RamIndex::cache` | Texto ou `DeltaEnvelope` JSON | Sim (`delta`/`envelope`) |
| `zincos_ctx` | Sim (`idx_bytes` + `hist_str`) | Sim (`ensure_mcp_idx`) | `file_mtime_ns` / `file_content_revision` | `CompositionalCache` | Texto ou `DeltaEnvelope` JSON | Sim (`delta`/`envelope`) |
| `zincos_extract` | Não (lê arquivo alvo; `b36` via `Graph::load`) | Não | Sim (`tools::cmd_extract`) | Não (pula se `Cached` em `delta=true`) | Texto ou `DeltaEnvelope` JSON | Sim (`delta`/`envelope`) |
| `zincos_sig` | Não | Não | Sim (`tools::cmd_sig_opts`) | `CompositionalCache` (`compact=true`) | Texto | Não |
| `zincos_impact` | Sim (`idx_bytes` + `hist_str`) | Não | Sim (`git diff`) | Não | Estrutural | Não |
| `zincos_counterfactual` | Sim (`fast_loc` + `hist_str`) | Fallback `load_fast_loc` | Não (em RAM) | Não | Estrutural | Não |
| `zincos_temporal` | Sim (`hist_str`) | Fallback `.hist` | Sim (`git log -- <path>`) | Não | Temporal | Não |
| `zincos_memory` | Não | Não | Sim (`task_mem.tsv` atômico) | Memória em RAM | Texto | Não (memória isolada) |
| `zincos_session` | Consulta `slot_count` | Não | Opcional (`save`/`load` TSV) | Não | Ciclo de vida / métricas | Gerencia sessão/ledger |
| `zincos_grep` | Não | Não | Sim (`cmd_grep_opts`) | Não | Texto | Não |
| `zincos_find` | Não | Não | Sim (`cmd_find`) | Não | Texto | Não |
| `zincos_anchor` | Não | Não | Sim (`cmd_anchor`) | Não | Estrutural | Não |

- **Troca de repositórios (`mcp_handle_line_managed`, `src/serve.rs:1963`):** utiliza `RamPool` (LRU até 4 repos), sem sobrescrever o `RamIndex` anterior ao alternar entre até 4 projetos.

---

## 4. Máquinas de Estado e Equivalentes Stateful (`src/session.rs`, `src/serve.rs`)

- **Identidade & Geração:** `IndexGeneration(u64)`, `IndexIdentity { repo_key, generation, content_fingerprint }`, `IndexState::{Empty, Loading, Ready, Failed}`.
- **Sessão & Ciclo de Vida:** `SessionId(u64)`, `ResponseSeq(u64)`, `SessionState`, `SessionManager` (`open`, `get_mut`, `close`, TTL, `SessionLimits`, `SessionManagerMetrics`, `SessionLookupError::{Unknown, Expired}`).
- **Ledger & Revisão:** `ContextLedger` (orçamento duplo `max_entries=4096`, `max_bytes=16 MiB`, `accounted_bytes`, `evictions`), `EvidenceRecord` (`content_revision: u64`, `file_mtime_ns`, `index_gen`, `scope`), registro em duas fases (`inspect_delta` + `commit_delivered`).
- **Context Delta:** `DeltaMode::{Full, Delta}`, `DeltaEnvelope` (`protocol_version: 1`, `generation`, `sequence`, `mode`, `scope`, `added`, `updated`, `removed`, `unchanged_count`, `requires_resync`), validação de `ack_seq` e `resync_required`.

---

## 5. Restrições Arquiteturais e Divergências com a SPEC

- **0 crates externas e 0 dependências transitivas** (`Cargo.toml` / `Cargo.lock`).
- **0 novos blocos `unsafe`** em relação a `6712320` (apenas os pré-existentes em `main.rs:29`, `serve.rs:128,130,158,181,192`, `grep.rs:88,138,182,206,1184,1186`).
- **Stateless, ranking e CLI preservados** (todos os recursos stateful são opt-in via `sid` / `delta` / `envelope`).
- **Divergências residuais encontradas na auditoria:**
  1. `docs/stateful-context-roadmap.md` não existe no repositório (apenas o arquivo externo `/home/rodrigues/Downloads/zincos-stateful-context-spec.md`).
  2. `initialize` do MCP não anuncia negociação formal de capacidade stateful (`capabilities.experimental`).
  3. `IndexGeneration` não é gravado nos cabeçalhos binários `Z2C`/`ZBND1` em disco (vive em `RamIndex`/`SessionManager` + TSV opcional).
  4. `zincos_extract` (no modo `b36` sem caminho) ainda usa `Graph::load` do disco em `tools::cmd_extract`.
  5. 1 aviso pré-existente de `dead_code` em `src/intel.rs:1987` (`query_hist_boost`).

---

## 6. Baseline Executável (Resultados Reais)

| Comando | Resultado Real |
| :--- | :--- |
| `cargo check --all-targets` | Exit `0` (1 aviso `dead_code` em `src/intel.rs:1987`) |
| `cargo test` | **121 passed; 0 failed; 0 ignored** (`0.10s`) |
| `cargo clippy --all-targets` | Exit `0` (53 warnings bin + 2 test-only; **0** em `serve.rs` e `session.rs`) |

**Recomendação:** Como o `HEAD` (`37f36a6`) já contém a implementação completa das Etapas 01–08, nenhuma reimplementação básica da Etapa 01 é necessária; eventuais próximos ajustes devem focar apenas nas divergências residuais listadas na Seção 5 (negociação de capacidade em `initialize`, persistência opcional de geração em `ZBND1`, ou remoção do `dead_code` em `src/intel.rs:1987`).
