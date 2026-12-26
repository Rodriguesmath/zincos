# Zincos v1.6 — Fase 6: `g` (`-E` Regex, Múltiplos Paths, `--no-trunc`) (P09, P10, P11)

## Alterações
- [`src/grep.rs`](file:///home/rodrigues/Zincos/src/grep.rs):
  - `GrepOpts` ganhou `no_trunc: bool` e `regex: bool`.
  - Helper `format_snippet(t, no_trunc)` aplicado nos 4 pontos de formatação de linha em `grep_one_file` e em `cmd_grep_regex`.
  - Implementado `SimpleRegex` (Thompson-NFA `O(n*m)`, sem risco de ReDoS, 0 crates externas) suportando literais, `\x`, `\d`, `\w`, `\s`, `.`, `[abc]`, `[a-z]`, `[^...]`, `*`, `+`, `?`, `^`, `$` e alternação top-level `|`. Rejeição explícita para agrupamento `()` não suportado, barra final solta ou `[` não fechado.
- [`src/main.rs`](file:///home/rodrigues/Zincos/src/main.rs):
  - `parse_grep_args` agora aceita `-E`/`--regex`, `--no-trunc` e múltiplos paths posicionais com deduplicação e ordem determinística.
  - Atualizado help de `zincos g`.

## Limites conhecidos
- Grupos `(...)`, lookaround e backreferences são rejeitados explicitamente com erro `2`.
- Sem fallback silencioso para `rg`.
