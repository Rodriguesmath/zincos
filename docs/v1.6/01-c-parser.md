# Zincos v1.6 — Fase 1: Parser C e Headers `.h` (P01, P02)

## Alterações
- [`src/scan.rs`](file:///home/rodrigues/Zincos/src/scan.rs):
  - Adicionado `strip_comments_line(line, lang, &mut in_block)` para ignorar comentários `//`, `/* ... */` e literais string/char com escape preservando números de linha.
  - Adicionado `extract_c_typedef_closing` e rastreamento de `typedef struct/enum/union { ... } alias;` multilinha em `parse_one_file`.
  - Atualizado `extract_def(..., Lang::C)` para rejeitar comentários/pré-processador, extrair `typedef` simples, ponteiros de função (`typedef ret (*fp)(...);`), `struct`/`union`/`enum` e protótipos (inclusive multilinha).
  - Atualizado teste `extract_def_and_imports_go_rust` (agora `int forward_decl(int x);` é reconhecido) e adicionado `c_header_ignores_comments_and_extracts_typedefs_and_prototypes`.
- [`src/tools.rs`](file:///home/rodrigues/Zincos/src/tools.rs): `cmd_sig_opts` passou a usar `strip_comments_line` e emitir `typedef <name>` em blocos C multilinha.

## Evidência (antes vs depois)
- `Core/Inc/bmp280.h`: **0** falsos símbolos de banner (`Addresses`, `Formulas` eliminados); extraídos **11 typedefs** (incluindo 3 function pointers) + **14 protótipos** de função com linhas exatas.
- `Core/Inc/Mpu6050.h`: de **0 símbolos** para **3 typedefs** + **5 protótipos** (`Mpu6050_Init`..`Mpu6050_Wakeup`).
- `docs/v1.6/fixtures/c_header_sample.h`: 5 símbolos esperados, 0 vazamentos de comentário/macro.

## Limites conhecidos
- Macros geradoras e condicionais `#if` não são expandidas.
- Sem novas crates externas; 0 novos blocos `unsafe`.
