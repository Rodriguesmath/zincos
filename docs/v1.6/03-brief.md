# Zincos v1.6 — Fase 3: `brief` Orientado ao LOC (P04)

## Alterações
- [`src/tools.rs`](file:///home/rodrigues/Zincos/src/tools.rs):
  - Adicionado `truncate_at_line_boundary(s, cap)` para evitar truncamento no meio de palavra/linha ou UTF-8 inválido.
  - Adicionado `reorder_sig_by_targets(sig, target_lines)` para colocar as assinaturas dos símbolos ranqueados pelo `LOC` no topo do bloco `SIG`, antes das demais assinaturas do arquivo.
  - `cmd_brief_from_loc_opts` passa os números de linha de `LOC` diretamente para `reorder_sig_by_targets` e usa corte por linha em `SLICE` e `SIG`.

## Compatibilidade
- Mesmo formato de saída (`LOC:`, `SLICE (...):`, `SIG (...):`) e mesmo orçamento `budget_tokens * 4`.
- Sem alteração de pesos do ranking.
