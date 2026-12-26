# Zincos v1.6 — Fase 0: Baseline e Reprodução

**Data:** 2026-12-26  
**Status:** Baseline congelado (nenhuma alteração de código-fonte realizada)

## 1. Ambiente e Build

| Item | Valor |
|---|---|
| Commit HEAD | `79dcd18` (`docs: document zincos vs ripgrep operational scope and add zincos skill`) |
| Branch / Tree | `main...origin/main` (clean antes da criação de `docs/v1.6/`) |
| Versão declarada | `zincos 1.5.1` (edition `2021`) |
| Compilador | `rustc 1.99.1 (58cf8f9c3 2026-10-13)` / `cargo 1.99.1` |
| Plataforma | `Linux fedora 7.3.4-200.fc44.x86_64 x86_64` |
| Binário release | `target/release/zincos` (1.8 MiB, `opt-level=3`, `lto="fat"`, `codegen-units=1`, `panic="abort"`, `strip=true`) |
| SHA-256 (`target/release/zincos` e `~/.local/bin/zincos`) | `19c5404cca0099f19b705ce4d57c41e4d84853f94b9120859eb9ccae51d7139a` |
| Crates externas (`Cargo.toml` / `Cargo.lock`) | **0** |
| Ocorrências de `unsafe` em `src/` | 14 ocorrências em 4/12 arquivos (`grep.rs: 6`, `main.rs: 1`, `scan.rs: 2`, `serve.rs: 5`) |
| `cargo test --quiet` | `123 passed; 0 failed; 0 ignored` (0.10s) |
| `cargo clippy --all-targets -- -W clippy::all` | Exit `0` (`53 warnings` no bin, `55` nos testes) |

### Índices de baseline nos 3 repositórios

| Repositório | Build (`zincos b .`) | Stats |
|---|---|---|
| `~/Zincos` | `38 ms` | `N559 E1073 F37 32403B` |
| `~/ferrum-media-center` | `5 ms` (incremental `UP2DATE`) | `N978 E2262 F65 55404B` |
| `~/nucleo_f767zi_bmp280_mpu6050` | `107 ms` (cold) | `N4926 E14128 F220 348018B` |
| `~/Documentos/mytrustyhealth` | `22 ms` (incremental `UP2DATE`) | `N10643 E19723 F1139 697914B` |

> **Nota:** `zincos gain` reporta histórico local acumulado (não isolado à v1.6) e não é usado aqui como métrica verificada de economia faturada.

---

## 2. Matriz de Reprodução P01–P13

| ID | Problema | Status | Evidência resumida |Exit |
|---|---|---|---|---:|
| P01 | Comentários C viram funções | **CONFIRMADO** | `Core/Inc/bmp280.h` (`sig` e `loc`) emitiu `L25:f: Addresses`, `L37:f: Addresses`, `L158:f: Formulas` a partir de comentários banner `/* ... */`. | `0` |
| P02 | `.h` sem protótipos/structs/typedefs | **CONFIRMADO** | `Core/Inc/bmp280.h` (184L) omitiu `typedef enum/struct` e 7 protótipos (`bmp280_init`..`bmp280_init_default`). `Core/Inc/Mpu6050.h` (79L) retornou **0 símbolos**. | `0` |
| P03 | TSX arrow/default exports ausentes | **CONFIRMADO** | `LoginPage.tsx` (223L) retornou **0 símbolos** no `sig`, omitindo `const LoginPage = () =>`, `handleSubmit`, `checkAuthConfig` e `export default LoginPage`. | `0` |
| P04 | `brief` desperdiça budget antes dos alvos | **CONFIRMADO** | `brief "media player stream decode audio video" -b 600` listou `SIG` de `app/src/actions.rs` a partir da L1 e truncou no meio da palavra em `L313:f: PlayerControl:: pub \n...[truncated]`, sem alcançar L429/L1151/L1257. | `0` |
| P05 | `--lean` oculta símbolos curtos | **CONFIRMADO** | `x app/src/actions.rs:PlayerControl --lean` (14L) elidiu 10 linhas (`...[+10L sim]`). No `brief`, elidiu 12 linhas (`[+4L]`, `[+8L]`). | `0` |
| P06 | `cf` não aceita `Type::method` | **CONFIRMADO** | `cf MpvPlayer::recover_video` retornou `matched_files=0`, `BLIND_SPOTS: target_not_in_graph`. | `0` |
| P07 | Chamadas cross-module ausentes | **CONFIRMADO** | `cf recover_video` retornou `DIRECT (0): none`, apesar de `app/src/actions.rs:1275` chamar `task.player.recover_video()`. | `0` |
| P08 | `--deps` inclui colisões de nome | **CONFIRMADO** | `x crates/player-engine/src/lib.rs:recover_video --lean --deps` incluiu `spawn@crates/input-manager/src/dispatcher.rs#79` (além de `load`, `request_vram_release`, `take_vram_release`, `has_vram_release` não chamados dentro de L910–942). | `0` |
| P09 | `g` literal-only | **CONFIRMADO** | `g 'def .*\(' database/migrator.py` retornou `-- 0 hits / 1 files`. | `1` |
| P10 | `g` aceita apenas 1 path | **CONFIRMADO** | `g "auth" database/ runtime/lightrag/api/` retornou `ERR: too many arguments`. | `2` |
| P11 | Truncamento fixo 120 chars / sem `--no-trunc` | **CONFIRMADO** | `g --no-trunc "auth" database/migrator.py` retornou `ERR: unknown flag '--no-trunc'`. | `2` |
| P12 | MCP não uniformiza `repo` | **CONFIRMADO** | `zincos_counterfactual(target="recover_video")` sem `repo` a partir do workspace pai (`~`) retornou `No .git directory at .. Run zincos b <dir> first.`, enquanto `zincos_loc(repo=...)` funcionou. | erro MCP |
| P13 | Medição de cobertura e economia | **PENDENTE (Fase 8)** | Ainda não há harness pareado separando cobertura sem fallback, correção, latência e bytes/tokens identificados. | — |

---

## 3. Fixtures e Manifesto Criados

- [`docs/v1.6/fixtures/c_header_sample.h`](file:///home/rodrigues/Zincos/docs/v1.6/fixtures/c_header_sample.h)
- [`docs/v1.6/fixtures/LoginPage_sample.tsx`](file:///home/rodrigues/Zincos/docs/v1.6/fixtures/LoginPage_sample.tsx)
- [`docs/v1.6/manifests/cases.jsonl`](file:///home/rodrigues/Zincos/docs/v1.6/manifests/cases.jsonl)

---

## 4. Arquivos Prováveis por Fase

| Fase | Requisitos | Arquivos prováveis |
|---|---|---|
| 1 — Parser C/`.h` | P01, P02 | `src/scan.rs` |
| 2 — Parser TS/TSX | P03 | `src/scan.rs` |
| 3 — `brief` orientado ao `loc` | P04 | `src/tools.rs`, `src/serve.rs` |
| 4 — `--lean` adaptativo | P05 | `src/tools.rs` |
| 5 — Grafo e `cf`/`--deps` | P06, P07, P08 | `src/graph.rs`, `src/predict.rs`, `src/tools.rs` |
| 6 — `g` (`--no-trunc`, multi-path, regex) | P09, P10, P11 | `src/grep.rs`, `src/main.rs` |
| 7 — MCP `repo` uniforme | P12 | `src/serve.rs` |
| 8 — Harness de cobertura | P13 | `scripts/` e `docs/v1.6/` |

---

## 5. Limitações do Baseline

- Os avisos existentes do `clippy` (53 no bin) não foram alterados nesta fase para não misturar refactor cosmético com o baseline.
- Nenhuma correção foi aplicada em `src/`.
- Próximo passo aguardando aprovação: **Fase 1 — Parser C e headers `.h` (P01, P02)**.
