# Zincos v1.6 — Fase 4: `--lean` Adaptativo (P05)

## Alterações
- [`src/tools.rs`](file:///home/rodrigues/Zincos/src/tools.rs):
  - Adicionada constante `LEAN_MIN_LINES = 25`.
  - Em `render_block`, `hint_filter_lines` e `lean_collapse` só são aplicados quando `block.len() >= LEAN_MIN_LINES`; símbolos curtos (<25 linhas, como `enum PlayerControl` com 14L) são preservados integralmente sem elisão silenciosa.

## Limites conhecidos
- O threshold `25` é uma hipótese calibrável após benchmark pareado.
