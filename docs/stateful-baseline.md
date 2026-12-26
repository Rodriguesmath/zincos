# Zincos — Stateful Context: Baseline e Auditoria (Etapa 00)

**Data:** 2026-12-25  
**HEAD:** `6eb36e6f050d22d97f68a529a861c16c1a492f39` (`perf(mcp): run zincos_ctx and zincos_impact from RamIndex in-memory bytes`)  
**Árvore de trabalho:** limpa (`git status -s` vazio)  
**Toolchain:** `rustc 1.99.1 (58cf8f9c3 2026-10-13)` | `cargo 1.99.1 (5f94df478 2026-08-27)`  
**Dependências:** 0 crates externas (`Cargo.toml`, Rust `std` puro); 19.032 LOC em `src/*.rs`.

---

## 1. Comandos Reproduzíveis e Testes Existentes

- `git rev-parse HEAD` → `6eb36e6f050d22d97f68a529a861c16c1a492f39`
- `cargo test` → **91 passed; 0 failed; 0 ignored** (`0.05s`)
  - 1 aviso de compilação pré-existente (`dead_code` em `src/intel.rs:1987`, `pub fn query_hist_boost`).
- Nenhuma mudança semântica realizada nesta etapa.

---

## 2. Mapeamento do Estado Atual no HEAD (`6eb36e6`)

| Subsistema | Arquivos / Símbolos Reais | Comportamento Atual |
| :--- | :--- | :--- |
| **Indexação & Publicação** | `src/scan.rs` (`scan_dir_with_inv`), `src/graph.rs` (`Graph::save`, `atomic_write`, `load_from_bytes`), `src/serve.rs` (`write_bundle`) | Gera `Z2C`, `.inv` (`ZINV3`), `.ninv`, `.hist` e `ZBND1` atômico (`.tmp.<pid>.<ns>` + `rename`). |
| **Recuperação & Ranking** | `src/tools.rs` (`cmd_loc`, `cmd_loc_ram`, `cmd_loc_mem`, `cmd_brief_from_loc_opts`, `cmd_extract`, `cmd_impact_from_bytes`), `src/intel.rs` (`cmd_ctx_from_bytes`), `src/grep.rs` | BM25F + PPR + `.hist`, `exact: bool`, `concise: bool`, `rank`/`per_file` no `grep`, `test_intent`. |
| **Cache & Pool em RAM** | `src/serve.rs` (`RamIndex`, `RamPool`, `MappedBuf`), `src/session.rs` (`CompositionalCache`) | `RamPool` LRU até 4 repos em RAM (`mmap` `ZBND1`); `RamIndex::cache` (256 queries); `CompositionalCache` (512 entradas / 4 MiB, invalida por `index_gen` e `file_mtime_ns`). |
| **Reload & Geração** | `src/serve.rs` (`RamIndex::check_reload`, `load_with_generation`, `sync_session_from_ram`), `src/session.rs` (`SessionState::repo_gens`, `IndexState`) | `RamIndex::generation: u64` em memória e `repo_gens: FxHashMap<String, u64>` no `SessionState`; formatos `Z2C`/`ZBND1` em disco não armazenam `generation`. |
| **Sessão, Ledger & Delta** | `src/session.rs` (`SessionState`, `ContextLedger`, `EvidenceRecord`, `DeltaStatus`), `src/serve.rs` (`mcp_handle_line_pooled`) | Sessão única implícita no processo `serve_mcp`; `ContextLedger` (cap `4096` entradas) rastreia `(repo, path, symbol, line_range)` por `file_mtime_ns` e `index_gen`, devolvendo texto filtrado + rodapé `[delta: ...]` quando `delta=true`. |
| **MCP & Planejamento** | `src/serve.rs` (`serve_mcp`, `mcp_tools_list_json`, `zincos_session`), `src/planner.rs`, `src/predict.rs` | JSON-RPC 2.0 sobre stdio; `zincos_session` (`status`/`reset`/`save`/`load`); `plan`, `prefetch`, `zincos_counterfactual`, `zincos_temporal`, `zincos_memory`. |

---

## 3. Estados Implícitos e Lacunas para a Spec Stateful (Etapas 01–08)

Reconciliando o `HEAD` real com a especificação normativa (`zincos-stateful-context-spec.md`):

1. **Identidade de Geração (Etapa 01):** `generation` existe apenas em RAM (`RamIndex::generation` / `SessionState::repo_gens`), sendo perdida entre processos e não persistida no cabeçalho de `Z2C`/`ZBND1` nem derivada de revisão verificável do índice.
2. **Ciclo de Vida de Sessão & Sequência (Etapa 02):** `serve_mcp` usa uma única instância `SessionState::new("mcp-stdio")` sem abertura/fechamento explícito de múltiplas sessões isoladas, sem `SessionId(u64)` múltiplo, sem TTL/expiração, sem erro explícito para sessão desconhecida/expirada e sem `ResponseSeq(u64)` monotônico por sessão.
3. **Session Ledger & Orçamento (Etapa 03):** `ContextLedger` atual limita apenas número de entradas (`MAX_LEDGER_ENTRIES = 4096`), **não** possui orçamento em bytes (`accounted_bytes` / `max_bytes` com eviction), registra antes/durante a montagem de linhas sem atomicidade de entrega confirmada, e `check_and_record` muta o ledger durante a filtragem.
4. **Context Delta & Protocolo (Etapa 04):** não existe diff estruturado (`added`, `updated`, `removed`, `unchanged_count`, `mode: full|delta`, `sequence`, `requires_resync`), nem confirmação por sequência anterior (`ack_seq` / `client_seq`) ou resync automático quando há perda/descompasso.
5. **Invalidação & Revisão Determinística (Etapa 05):** hoje a revisão de conteúdo depende apenas de `file_mtime_ns` (granularidade de filesystem) + `index_gen` em RAM; não há hash/revisão de conteúdo verificável nem gatilho de `requires_resync` obrigatório quando a continuidade falha.
6. **Limites, Concorrência & Observabilidade (Etapa 06):** não há limites configuráveis de número de sessões simultâneas / bytes totais nem métricas agregadas dedicadas de protocolo stateful (resyncs, expirations, bytes evicted).

---

## 4. Decisões a Validar antes das Próximas Etapas

1. Manter o formato texto atual quando `delta=true` para compatibilidade retroativa, introduzindo envelope/modo stateful estruturado (`protocol_version: 1`, `session_id`, `sequence`, `mode`) via parâmetro/tool opt-in (ou `session_id` explícito).
2. `removed` só deve ser emitido quando o escopo da consulta for explicitamente delimitado (nunca inferido globalmente entre consultas distintas).
3. Evitar `HashMap` com `RandomState` como identidade entre processos; chaves e revisões determinísticas usam strings canônicas / FNV-1a / tamanho+mtime+hash de conteúdo.
