# Zincos v1.6 — Fase 8: Cobertura e Comparação Pareada (P13)

**Metodologia:** comparação pareada entre o baseline (`zincos 1.5.1`, commit `79dcd18`) e o build `v1.6` nos mesmos casos de [`docs/v1.6/manifests/cases.jsonl`](file:///home/rodrigues/Zincos/docs/v1.6/manifests/cases.jsonl). Ausência de fallback **não** é usada como proxy de correção. Tokens não são estimados a partir de bytes sem tokenizer identificado.

| Case | Req | Repo / Lang | Baseline v1.5.1 | Tratamento v1.6 | Fallback necessário? | Correção |
|---|---|---|---|---|---|---|
| `P01-01` | P01 | `nucleo` / C | 3 falsos símbolos (`Addresses` x2, `Formulas`) | **0** falsos símbolos de comentário | Não | **CORRECT** |
| `P02-01` | P02 | `nucleo` / C | 0 typedefs, 0 protótipos em `bmp280.h` | 11 typedefs + 14 protótipos | Não | **CORRECT** |
| `P02-02` | P02 | `nucleo` / C | 0 símbolos em `Mpu6050.h` | 3 typedefs + 5 protótipos | Não | **CORRECT** |
| `P03-01` | P03 | `mytrustyhealth` / TSX | 0 símbolos em `LoginPage.tsx` | `L15:f: const LoginPage = () =>` | Não | **CORRECT** |
| `P04-01` | P04 | `ferrum` / Rust | `SIG` truncado no meio da palavra em `L313` sem alvos | 5 alvos do `LOC` no topo (`L297, L429, L1151, L1257, L1287`) + corte por linha | Não | **CORRECT** |
| `P05-01` | P05 | `ferrum` / Rust | `PlayerControl` (14L) com 10–12L elididas | Todas as 14L preservadas | Não | **CORRECT** |
| `P06-01` | P06 | `ferrum` / Rust | `cf MpvPlayer::recover_video` -> `matched_files=0` | `matched_files=1`, `DIRECT (1)`, `TRANSITIVE (4)`, `TESTS (7)` | Não | **CORRECT** |
| `P07-01` | P07 | `ferrum` / Rust | `cf recover_video` -> `DIRECT (0)` | `DIRECT (1): app/src/actions.rs` | Não | **CORRECT** |
| `P08-01` | P08 | `ferrum` / Rust | 5 deps falsas/fora do escopo (`spawn`, `load`, ...) | 1 dep real (`position@crates/app-core/src/player.rs#27`) | Não | **CORRECT** |
| `P09-01` | P09 | `mytrustyhealth` / Py | 0 hits (literal-only) | `g -E 'def .*\('` encontrou todas as definições | Não | **CORRECT** |
| `P10-01` | P10 | `mytrustyhealth` / multi | `ERR: too many arguments` (exit `2`) | Múltiplos paths aceitos e ordenados | Não | **CORRECT** |
| `P11-01` | P11 | `mytrustyhealth` / md | `ERR: unknown flag '--no-trunc'` (exit `2`) | Linha completa sem truncamento | Não | **CORRECT** |
| `P12-01` | P12 | workspace pai / MCP | Erro cru `No .git directory at .` | Inferência segura via `path`/`target`/`spec` absolutos + erro acionável | Não (com `repo`/path abs.) | **CORRECT** |

## Fallbacks legítimos que permanecem
- PCRE2 multiline / lookaround / backreferences / grupos `(...)` no `rg -U`.
- Arquivos ocultos, binários, ou fora do índice.
- Expansão de macros C e resolução de tipos completa do compilador (`rust-analyzer`/`clangd`).
