# Zincos v1.6 — Fase 5: Resolução Qualificada, Call Graph e `--deps` (P06, P07, P08)

## Alterações
- [`src/predict.rs`](file:///home/rodrigues/Zincos/src/predict.rs): `match_target_nodes` agora aceita nomes qualificados (`Type::method` / `mod::Type::method`), faz match no símbolo e usa o qualificador para desambiguar arquivos quando há múltiplos candidatos.
- [`src/scan.rs`](file:///home/rodrigues/Zincos/src/scan.rs): deduplicação de arestas `Op::Call` por arquivo (`seen_call_targets`) e aumento de `MAX_CALLS_PER_FILE` de `60` para `240`, evitando que arquivos longos (como `app/src/actions.rs`) esgotem o limite antes das chamadas reais.
- [`src/intel.rs`](file:///home/rodrigues/Zincos/src/intel.rs) e [`src/main.rs`](file:///home/rodrigues/Zincos/src/main.rs): adicionado `deps_for_snippet` que filtra `Op::Call` pelos identificadores realmente chamados (`ident(`) dentro do bloco extraído em `x ... --deps`.

## Limites conhecidos
- Arestas continuam estruturais/léxicas (sem resolution de tipos completa do compilador).
- Sem novas crates externas; 0 novos blocos `unsafe`.
