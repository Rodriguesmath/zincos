# Zincos v1.6 — Fase 7: Resolução Uniforme de Repositório no MCP (P12)

## Alterações
- [`src/serve.rs`](file:///home/rodrigues/Zincos/src/serve.rs):
  - `resolve_mcp_idx` agora usa precedência explícita:
    1. `repo` explícito na chamada;
    2. inferência segura a partir de `path`, `target` ou `spec` quando for caminho absoluto dentro de uma raiz `.git` ou `.zincos/idx`;
    3. `default_idx` / `infer_repo_root`.
  - `rebuild_mcp_idx` retorna mensagem estruturada instruindo a passar `repo` explícito ou rodar `zincos b <dir>` quando não há `.git` em `.`.

## Matriz de resolução
- Todas as tools MCP (`zincos_brief`, `zincos_loc`, `zincos_ctx`, `zincos_sig`, `zincos_extract`, `zincos_anchor`, `zincos_impact`, `zincos_grep`, `zincos_find`, `zincos_memory`, `zincos_counterfactual`, `zincos_temporal`, `zincos_session`) passam pelo resolvedor compartilhado `resolve_mcp_idx`.
- Sem alteração breaking de schema MCP ou isolamento stateful.
