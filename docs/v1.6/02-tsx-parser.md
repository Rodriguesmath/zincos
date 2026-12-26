# Zincos v1.6 — Fase 2: Parser TypeScript/TSX (P03)

## Alterações
- [`src/scan.rs`](file:///home/rodrigues/Zincos/src/scan.rs):
  - `parse_one_file` e `cmd_sig_opts` usam `strip_comments_line` também em `Lang::Js` (ignora `//`, `/* ... */` e strings).
  - `extract_def(..., Lang::Js)` reconhece arrow functions / componentes React top-level não exportados (`const Comp = (...) =>`) sem capturar callbacks indentados internos.
  - `export default function (...)` e `export default function(...)` mapeados explicitamente para `(Kind::Fn, "default", true)`.
  - Adicionado teste `tsx_arrow_and_default_export_parser` usando `docs/v1.6/fixtures/LoginPage_sample.tsx`.

## Evidência (antes vs depois)
- `LoginPage.tsx` (223L): de **0 símbolos** para `L15:f: const LoginPage = () =>`.
- `LoginPage_sample.tsx`: reconhece `LoginProps`, `LoginPage` e `HelperBadge`; **0 vazamentos** de `FakeCommentedOut`, `AlsoCommented`, `notASymbol` e `handleSubmit`.

## Limites conhecidos
- `export default LoginPage` (re-export de identificador) não cria novo nó de definição.
- Em `cmd_sig_opts`, destructuring de props em `({ label })` ainda corta na primeira `{`.
