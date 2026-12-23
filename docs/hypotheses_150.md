# Zincos — Catálogo de 160 Hipóteses de Pesquisa & Melhoria

> **Objetivo:** Mapear ≥150 hipóteses testáveis derivadas de artigos de code localization, IR-based bug localization (IRBL), grafos de repositório, histórico git e compressão de contexto (sem exigir LLM ou embeddings densos no *hot path*, preservando o DNA Rust zero-dep, ~1.1 MB, ~2–4 ms).
>
> **Status (atualizado em `a150201`):** `[x]` validado/presente (**74**) · `[✗]` rejeitado em A/B (**7**) · `[ ]` pendente (**81** + **12 novas H161–H172** = **93**).
>
> **Baseline atual (`gate300` n=300):** Any@1 **61.00%** · Any@5 **87.00%** · Any@10 **92.67%** · `uncited` Any@10 **84.30%** · MRR@10 **0.7177** · `avg_q` **5.12ms** (`DeepSWE-113` cache `ZINV2`: Any@1 **64.6%** · Any@5 **90.3%** · Any@10 **93.8%**).
>
> **Rejeitadas em A/B recente (não re-testar sem mudança estrutural):** `H006` BM25+ `delta=0.5` e `H024` `log-TF` (gate300 Any@1 `-3.33pp`), `exact-def boost +0.06` (`uncited` Any@5 `-2.48pp`), `god-hub damping in_deg>25` (DeepSWE Any@1 `-1.8pp`).

---

## 1. Recuperação Lexical, BM25F & Campos (H001–H018)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H001 | BLUiR (Saha et al., ASE 2013) `[x]` | Separar índice em campos com peso 2.0× identificador exato e 0.5× sub-tokens. | Precisão em queries com nomes `camelCase`/`snake_case` exatos. |
| H002 | BLUiR (ASE 2013) `[x]` | Dar peso distinto a **declaração de classe/struct** vs **nome de método** vs **parâmetros** vs **corpo**. | `is_weighted_inv_line` (2× em declarações/assinaturas no `build_inv_from_mem`). |
| H003 | BM25F (Robertson et al., CIKM 2004) `[x]` | Normalizar comprimento (`b_f`) **independentemente por campo** (path, símbolo, assinatura, corpo, comentário). | `ZINV3` 3 campos (`body`/`sym`/`path`) c/ `b=(0.75, 0.45, 0.30)` e `w=(1.0, 2.2, 2.8)` em `intel.rs` (`gate300` MRR `0.7048`, `uncited Any@5 74.38%`). |
| H004 | BM25F (CIKM 2004) `[ ]` | Calibrar `k1` menor no campo `path`/`filename` (TF satura rápido no nome do arquivo). | Impede viés para paths repetitivos (`foo/foo/foo.py`). |
| H005 | Lucene / TF-IDF `[x]` | Aplicar `coord factor` (fração de termos da query encontrados no documento). | Favorece arquivos que cobrem múltiplos conceitos do issue. |
| H006 | BM25+ (Lv & Zhai, CIKM 2011) `[✗]` | Adicionar piso `delta > 0` ao termo TF para evitar penalização excessiva de arquivos muito longos. | *Rejeitada no A/B gate300 (com H024: Any@1 -3.33pp, +7/-17; sem ambos: +0.67pp).* |
| H007 | SweRank / SweLoc (ICLR 2026) `[ ]` | Ponderar termos de **docstring/comentários de API pública** abaixo de símbolos mas acima de literais comuns. | Ajuda quando o issue descreve comportamento em linguagem natural (`não citado`). |
| H008 | SweRank (ICLR 2026) `[x]` | Reduzir peso de **strings de log/erro** genéricas mas **boostar** literais de mensagem de exceção exatos. | `is_weighted_inv_line` dá 2× em linhas com `raise`/`throw`/`panic!`/`Error(`/ `Err(`. |
| H009 | BugLocator (Zhou et al., ICSE 2012) `[ ]` | Aplicar `rVSM` (multiplicador de tamanho de arquivo suavizado `g(#terms)`). | Arquivos médios/grandes têm maior probabilidade a priori de conter o bug. |
| H010 | IRBL Field Study (Lee et al., 2018) `[✗]` | Dar bônus de **match exato de basename** (sem extensão) quando o termo aparece no issue. | *Rejeitada em bundle `feat/retrieval-v1.4` (`@1 -1.8pp`, `@5 -2.7pp` no DeepSWE-113): colidiu com `literal_hints +0.18` e stems semi-genéricos.* |
| H011 | CodeSearchNet / Lexical Studies `[x]` | Indexar **bigrams de identificador** (`rate_limit` → `rate+limit` em janela ≤2 tokens). | Bigram boost (`+0.05`) em paths+nomes de símbolos do `FastLocGraph` (`tools.rs`). |
| H012 | BM25 + Phrase Boost `[x]` | Aplicar bônus de proximidade para pares de termos consecutivos da query dentro da mesma função. | Validado no bundle 5-hipóteses (`gate300` Any@1 `60.67%`, Any@10 `93.00%`, DeepSWE Any@1 `64.6%`). |
| H013 | Character n-grams (IR clássica) `[x]` | Fallback de trigramas/quadrigramas para termos da query com `DF=0` (typos, abreviações `cfg`/`config`, `req`/`request`). | Prefixo de 5+ chars O(log T) em `intel.rs::query_inv_bm25f_zinv3`. |
| H014 | Stemming leve para EN `[x]` | Aplicar stemmer mínimo (plural `-s`/`-es`, `-ing`, `-ed`, `-er`) **somente** em sub-tokens de prosa, mantendo identificador exato intacto. | Fallback DF=0 em `intel.rs::light_en_stem`. |
| H015 | Code-aware Stopwords `[x]` | Gerar stopwords dinâmicas por repositório (top-0.5% DF específico do repo, ex.: `django`, `sympy`, `self`, `err`). | Corte dinâmico `df_ratio > 0.45` (n≥50) em `query_inv_bm25_bytes`. |
| H016 | Import Token Weighting `[ ]` | Dar peso intermediário (0.4×) a **nomes de módulos/símbolos importados** pelo arquivo. | Conecta queries com nome de biblioteca externa (ex.: `bcrypt`, `jsonpath`, `sqlite`). |
| H017 | Return/Error Type Indexing `[ ]` | Indexar separadamente nomes de **tipos de retorno e tipos de erro/exceção** lançados por cada função. | Issues do tipo "retorna `TypeError` em vez de `ValueError`" vão direto à origem. |
| H018 | Multi-token IDF Cap `[x]` | Limitar o IDF máximo de tokens ultra-raros de ruído (hashes, hex, números de versão) que aparecem em 1 arquivo aleatório. | Cap `idf.min(6.5)` em `query_inv_bm25_bytes`. |

---

## 2. Expansão de Query, PRF/RM3 & Tratamento de Issues (H019–H036)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H019 | DQP v2 (Zincos v1.2) `[x]` | Usar issue completo + voto de consenso (`+0.08`) de probe compacto do head. | +1.7pp Any@1 no SWE-bench Full e +11.5pp no DeepSWE-113. |
| H020 | RM3 / PRF (Lavrenko & Croft, 2001) `[✗]` | Expandir query com os top-`m` termos de maior IDF/TF dos top-`k` (ex.: `k=3`) arquivos iniciais, com interpolação `λ=0.7` original + `0.3` expandido. | *Rejeitada no DeepSWE-113 (braço B): `Rec@10 +0.3pp`, mas `Any@5 -0.8pp` (`+0/-1`) e `+0.16ms`.* |
| H021 | RM3 Guarded (BRaIn, ICPC 2025) `[✗]` | Só disparar PRF/RM3 quando a **confiança inicial for baixa** (evita *query drift* em issues que já citaram o arquivo certo). | *Rejeitada no DeepSWE-113 (braço B): mesmo guarded, causou `-1` em `Any@5`.* |
| H022 | Issue Sectioning (BRaIn, ICPC 2025) `[x]` | Segmentar issue em: título/1ª frase, blocos de código/backticks, stack trace, steps-to-reproduce e prosa longa. | `weighted_query_tokens` em `intel.rs` (título `1.5×`, código/erro `1.35×`, boilerplate `0.5×`). |
| H023 | Backtick Extraction `[✗]` | Dar peso `2.5×` a identificadores e caminhos extraídos entre `` `...` `` ou blocos ``` ``` ```. | *Rejeitada em bundle `feat/retrieval-v1.4` (`@1 -1.8pp`, `@5 -2.7pp` no DeepSWE-113): duplicou boost em cima de `literal_hints +0.18`.* |
| H024 | Query Deduplication / Saturation `[✗]` | Aplicar sublinear TF (`1 + ln(tf_q)`) nos termos da própria query em issues longos. | *Rejeitada no A/B gate300 (com H006: Any@1 -3.33pp, +7/-17; penaliza símbolos citados múltiplas vezes).* |
| H025 | Verb/Noise Filtering (SASR, 2025) `[x]` | Filtrar verbos/conectivos de issue template ("expected", "actual", "reproduce", "please", "should", "currently", "when"). | `is_issue_template_stop` em `intel.rs`. |
| H026 | Diff/Expected-Actual Splitter `[x]` | Em seções `Expected:` vs `Actual:`, priorizar termos da seção `Actual:`/`Error:`/`Traceback:`. | Integrado em `weighted_query_tokens` (`intel.rs`). |
| H027 | Title-Anchored Probe `[x]` | Adicionar probe separado usando **apenas a primeira linha/título** do issue (além do head de 24 tokens). | Probe de 1ª linha (+0.04) em `tools.rs::cmd_loc` (`+5/-0` @1, `+7/-0` @5 c/ BM25F-lite+H034). |
| H028 | CamelCase/SnakeCase Split Probe `[ ]` | Quando a query cita `FooBarBaz`, gerar também probe com `foo`, `bar`, `baz` (peso menor). | Encontra arquivos `foo_bar.py` mesmo se a classe mudou de nome ou está fragmentada. |
| H029 | Abbreviation Map (Repo-local) `[x]` | Inferir mapeamentos curtos de abreviação direto do repo (`cfg`↔`config`, `ctx`↔`context`, `err`↔`error`, `msg`↔`message`, `auth`↔`authentication`). | `abbrev_expand` DF=0 fallback em `intel.rs`. |
| H030 | Negative Query Terms (`NOT`) `[ ]` | Detectar menções "not in X" / "unrelated to X" / "already tried X" para não boostar o arquivo citado negativamente. | Evita desperdício de slots top-3 com falsos caminhos citados no issue. |
| H031 | Code Snippet AST/Token Filter `[ ]` | Em blocos de código dentro do issue, extrair apenas chamadas, tipos e atributos (descartar literais numéricos e strings de exemplo). | Reduz ruído de exemplos sintéticos que não existem no repo. |
| H032 | Multi-Probe Disagreement Signal `[ ]` | Medir **concordância entre título-probe, código-probe e full-probe** como feature de confiança. | Sinal superior ao `top_score` RRF para decidir cascade e `(low conf)`. |
| H033 | Query-Length Adaptive K `[x]` | Ajustar pesos de BM25 vs grafo conforme o tamanho do issue (issues ≤15 tokens priorizam exato; issues ≥200 tokens priorizam consenso de probes). | `q_words <= 25` / `>= 150` em `tools.rs::cmd_loc`. |
| H034 | Pseudo-Feedback via Co-Imports `[x]` | Em vez de expandir por termos (RM3 puro), expandir candidatos usando os **módulos mais importados** em comum pelos top-3 arquivos. | `nbr_of_top3 >= 2` (+0.03×top3) no stage-3 CSR em `tools.rs::cmd_loc`. |
| H035 | Bilingual Stem/Glossary Hook (opcional) `[ ]` | Tabela opcional minúscula PT→EN (ativada só quando detectados tokens PT como `de`, `do`, `não`, `senha`, `legenda`, `erro`). | Resolve falhas PT/EN (como no Ferrum e repos brasileiros) sem afetar repos EN. |
| H036 | Version/Issue-Number Stripping `[ ]` | Remover números `#1234`, URLs genéricas e hashes SHA longos antes de tokenizar a query. | Evita ruído inútil nos 24 tokens do probe e no cálculo de `coord factor`. |

---

## 3. Extração de Stack Traces, Paths & Sinais Estruturais (H037–H052)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H037 | Traceback Extractor Py/JS/TS `[x]` | Extrair frames de traceback Python/JS/TS e boostar arquivo/linha. | Acertos diretos em bug reports com exceção (MRR 0.600). |
| H038 | SASR / LLMLoc (2025) `[x]` | Adicionar extrator de stack trace **Go** (`goroutine`, `file.go:123 +0x...`, `pkg/mod.Func(...)`). | Fecha gap estrutural em Go no DeepSWE e repos reais. |
| H039 | SASR / LLMLoc (2025) `[x]` | Adicionar extrator de stack trace **Rust** (`at ./src/foo.rs:45:9`, `thread '...' panicked at`, `crate::mod::fn`). | Fecha gap estrutural em Rust. |
| H040 | CrashLocator (Wu et al., ISSTA 2014) `[ ]` | Adicionar extrator de stack trace **Java/Kotlin/C#/C/C++** (`at com.foo.Bar(Bar.java:42)`, `#0 0x... in fn at file.c:10`). | Generaliza `zincos trace` e `loc` para mais linguagens. |
| H041 | CrashLocator (ISSTA 2014) `[ ]` | Ponderar frames do stack trace por **profundidade** (`w = 1 / (rank + 1)`), dando mais peso ao frame de origem dentro do repo (não stdlib/site-packages). | Evita boostar helpers genéricos no topo ou fundo do stack trace. |
| H042 | Lobster (Moreno et al., ICSME 2014) `[ ]` | Boostar **callers diretos (1-hop upstream)** do frame mais interno quando a exceção vem de função de validação/utilitário. | Em bugs reais, o fix costuma estar no chamador que passou dado inválido. |
| H043 | Path Suffix Matching `[ ]` | Casar **sufixos parciais de caminho** (`io/fits/fitsrec.py` ou `src/video.rs`) mesmo quando o prefixo no traceback difere (`/opt/venv/...`). | Funciona com paths de Docker, CI, venv e builds em qualquer máquina. |
| H044 | Dotted Module Resolution `[ ]` | Converter notação de módulo Python (`django.db.models.query`) e Rust (`crate::engine::code_map`) direto para caminhos candidatos. | Issues frequentemente citam o import em vez do `.py`/`.rs`. |
| H045 | Symbol::Method Pair Boost `[ ]` | Quando o issue cita `ClassName.method` ou `Type::method`, boostar especificamente o arquivo que define **ambos** (classe + método). | Elimina ambiguidade de nomes de método comuns (`get`, `parse`, `run`, `check`). |
| H046 | Exception Class Localization `[ ]` | Quando o issue cita uma exceção customizada (`MyCustomError`), boostar arquivos onde ela é **lançada (`raise`/`throw`/`panic!`)**, não apenas onde é definida. | Aponta para o local do bug em vez da definição vazia da classe de erro. |
| H047 | Line-Number Hint Propagation `[ ]` | Quando o issue cita `file.py:120` ou `linha 120`, projetar direto na função/símbolo que contém a linha `120`. | Pula direto do arquivo para a assinatura correta no `loc`. |
| H048 | Config/CLI Flag Extraction `[ ]` | Detectar flags CLI (`--cascade`, `-k`) e chaves de config citadas no issue e priorizar arquivos onde aparecem como string literal. | Feature requests frequentemente citam nomes de flags ainda pouco ligados a símbolos. |
| H049 | Error Message Exact Quote `[ ]` | Extrair strings entre aspas com ≥3 palavras como âncoras de busca exata (ex.: `"cannot convert NoneType"`). | Encontra imediatamente o arquivo que emite aquela mensagem de erro. |
| H050 | Test Reference Back-Propagation `[ ]` | Quando o issue cita um arquivo/função de **teste** (`test_foo.py::test_bar`), **não** retornar o teste, mas seguir seus **imports/calls** para o arquivo de produção! | Transforma referência a teste em sinal limpo de produção (melhora `pylint`/`django`). |
| H051 | Directory Hint from `__init__` `[x]` | Mapear diretório quando `__init__.py` é citado/referenciado. | Melhoria já validada em n=300. |
| H052 | Workspace/Crate/Package Hint `[ ]` | Em monorepos (Cargo workspace, Go module, pnpm), boostar arquivos do crate/pacote cujo nome é citado no issue. | Melhora precisão em repos multi-pacote como `ferrum-media-center` e `wasmi`. |

---

## 4. Grafo de Código, PPR, Ego-Networks & Multi-Hop (H053–H070)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H053 | Aider RepoMap / PPR `[x]` | Forward Push PPR sobre CSR flat (`Z2C`). | Propagação rápida de relevância estrutural (~2–4 ms). |
| H054 | Soft 1-Hop CSR Boost `[x]` | Boost `HOP_W=0.05` para candidatos Rank 6..25 com sinal lexical positivo. | +1.7pp Any@1 e +2.1pp Any@10 no SWE-bench Full vs `e3adbe0`. |
| H055 | RepoGraph (ICLR 2025) `[ ]` | Construir **ego-network 1–2 hops** em nível de **entidade** (classe/método) em torno das top-3 sementes para enriquecer `ctx`. | Entrega callers/callees reais no contexto sem ler arquivos inteiros. |
| H056 | LocAgent (ACL 2025) `[ ]` | Diferenciar pesos por **tipo de aresta** no PPR: `Define`/`Extend`/`Impl` > `Call` > `Import`. | Impede que imports utilitários (`utils`, `log`, `serde`) roubem massa do PPR. |
| H057 | LocAgent (ACL 2025) `[ ]` | Aplicar **direcionalidade assimétrica** no PPR (fluxo caller↔callee calibrado separadamente). | Bugs propagam tanto upstream (chamador) quanto downstream (dependência). |
| H058 | Hub Dampening (PageRank penalization) `[✗]` | Penalizar nós de altíssimo in-degree (`utils.py`, `types.rs`, `errors.go`, `models.py`) dividindo peso pela `log(1 + in_deg)` ou `in_deg^γ`. | *Rejeitada no DeepSWE-113 (pós-dampening `in_deg>16`): 0 ganho em `@1/@5/@10` e caiu `Rec@10` em JS (`-5.0pp`) e TS (`-0.1pp`).* |
| H059 | Go Import Graph `[x]` | Extrair `import "pkg/sub"` e aliases em bloco para Go (`scan.rs`). | Contribuiu para Go Any@5 `+5.9pp` no DeepSWE-113. |
| H060 | Rust `mod` / `use {..}` / `pub(crate)` `[x]` | Resolver `mod foo;`, `use a::{b, c};` e corrigir `pub(crate)`/`pub(super)` (`scan.rs`). | Fecha lacunas graves de cobertura em Rust. |
| H061 | Go Struct Embedding `[ ]` | Extrair arestas `Extend` para struct embedding e interfaces satisfeitas em Go. | Aproxima o grafo Go da qualidade do grafo Python/TS. |
| H062 | Rust `impl Trait for Type` Multi-line `[x]` | Suportar `impl<T> Trait for Type` multi-linha e métodos associados em `scan.rs`. | Aprovada no braço A (DeepSWE-113: `0` regressões, `Rec@10 +0.1pp`, `-0.02ms`). |
| H063 | TS/JS Barrel Re-export Resolution `[ ]` | Seguir re-exports em `index.ts` (`export * from './foo'`, `export { Bar } from './bar'`). | Evita parar no `index.ts` vazio em vez do arquivo real de implementação. |
| H064 | Same-Directory Proximity Edge `[x]` | Adicionar aresta fraca (ex.: `0.15`) entre arquivos no mesmo diretório/pacote Go. | DeepSWE Go: Any@10 `85.3% → 88.2%` (`+2.9pp`), Rec@10 `+1.0pp`, 0 regressão em `@1/@5`. |
| H065 | Test-to-Prod Bridge Edge `[ ]` | Conectar cada arquivo de teste aos arquivos de produção que importa, para usar apenas como **propagação** (nó de teste continua filtrado da saída). | Resgata arquivos de produção fracamente ligados no grafo principal. |
| H066 | Dynamic Call / Registry Pattern `[ ]` | Detectar registros comuns (`register(fn)`, dicts de handlers, rotas HTTP/CLI) como arestas fracas `Call`. | Cobre fluxos onde não há chamada direta `fn()` (`django`, `flask`, `huma`). |
| H067 | Adaptive PPR Damping (`α`) `[ ]` | Usar `α` maior (mais local) quando o issue cita símbolos específicos e `α` menor (mais difuso) em `não citado`. | Evita diluir acertos certos e melhora exploração em issues vagos. |
| H068 | Two-Hop Bridge Ranking (Steiner) `[ ]` | Boostar arquivos que servem como **ponte** no menor caminho entre duas sementes distintas do issue (ex.: `A` e `B` citados). | Ex.: "erro entre `parser` e `evaluator`" → encontra o nó conector. |
| H069 | File-Graph Condensation Cache `[ ]` | Manter grafo de arquivos separado pré-condensado (além do grafo de nós) para acelerar 1-hop/2-hop e PageRank. | Reduz latência em repos gigantes (`sympy`, `django`, `linux`). |
| H070 | FeatLens (2026) `[ ]` | Construir subgrafo *query-conditioned* podando arestas cujos destinos têm zero overlap lexical com o issue ou sementes. | Aumenta precisão de `ctx` e `loc` em features longas. |

---

## 5. Histórico Git, Co-Change, Churn & Bug-Proneness (H071–H086)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H071 | Sisman & Kak (MSR 2012) `[ ]` | Extrair **recência de alteração** dos últimos `N` commits como prior fraco em desempates de score. | Arquivos ativos têm probabilidade maior de conter regressões recentes. |
| H072 | AmaLgam+ (Wang & Lo, 2016) `[ ]` | Calcular **bug-fix frequency** (contagem de commits com `fix`/`bug`/`issue` tocando o arquivo) com decaimento temporal exponencial. | Prioriza arquivos historicamente propensos a bugs (forte em **`não citado`**). |
| H073 | Co-Change Graph (Zimmermann et al., ICSE 2004) `[x]` | Construir matriz esparsa de arquivos que mudaram **juntos nos mesmos commits** (ignorando commits gigantes >20 arquivos / formatação). | Encontra pares acoplados mesmo sem import direto (ex.: Rust + `.slint`, handler + schema). |
| H074 | Co-Change Propagation `[ ]` | Aplicar boost aditivo pequeno (`w_co`) aos vizinhos de co-change dos top-3 arquivos lexicais. | Resgata arquivos secundários em patches multi-arquivo (DeepSWE Rec@10). |
| H075 | FixCache (Kim et al., ICSE 2007) `[ ]` | Manter cache temporal dos últimos arquivos modificados em commits de correção como sinal de localidade temporal. | Útil em sessões longas de desenvolvimento e triagem de regressões. |
| H076 | Commit Message Inverted Index `[x]` | Indexar as últimas `M` (ex.: 500) mensagens de commit associando tokens ao conjunto de arquivos alterados. | Ponte lexical gratuita entre sintomas em linguagem natural e arquivos (`não citado`!). |
| H077 | Commit-Issue Keyword Bridge `[ ]` | Quando um issue usa termos de domínio ausentes no código mas presentes em commits antigos, expandir via commits. | Sem LLM/embedding; usa memória histórica do próprio repositório. |
| H078 | Author/Ownership Clustering `[ ]` | Agrupar arquivos frequentemente editados pelos mesmos autores em janelas recentes como sinal de módulo lógico. | Descobre acoplamento arquitetural oculto (ex.: backend + frontend). |
| H079 | Churn Penalty for Generated/Docs `[ ]` | Detectar arquivos auto-gerados ou alterados em >15% dos commits (lockfiles, changelogs) e rebaixá-los automaticamente. | Reduz ruído sem depender apenas de listas estáticas de nomes. |
| H080 | Git-Aware Incremental Index `[ ]` | Usar `git diff --name-only <last_sha> HEAD` para detectar arquivos alterados em vez de `stat` recursivo completo. | Torna o rebuild incremental ainda mais rápido em monorepos gigantes. |
| H081 | Dirty-Tree Boost (Interactive Mode) `[ ]` | Em modo interativo (`loc`/`ctx` local, **não** em benchmark), boostar levemente arquivos já modificados no `git status` atual. | Alinha sugestões de contexto com a tarefa em andamento do usuário. |
| H082 | Blame-Free Lightweight History `[ ]` | Extrair histórico com um único `git log -n 500 --name-only --pretty=format:%h%x09%s` (parse <20 ms). | Evita overhead de `git blame` mantendo zero deps externas. |
| H083 | Co-Change Decay by Commit Size `[x]` | Ponderar cada par `(a, b)` de um commit por `1 / sqrt(commit_files)`. | Commits de refatoração em massa não criam acoplamentos falsos. |
| H084 | Co-Change Cache in `.git/zincos/` `[x]` | Persistir `idx.hist` ao lado de `idx` e invalidar apenas quando `HEAD` mudar. | Custo de query permanece `~2 ms` (zero `git` em tempo de `loc`). |
| H085 | New-File Exclusion in History `[ ]` | Não penalizar arquivos recém-criados (zero histórico) — usar `prior = 0` neutro em vez de negativo. | Evita regredir features novas que tocam arquivos recentes. |
| H086 | Diff-Aware `zincos impact` `[x]` | Combinar `Call`/`Import` estático com co-change histórico no comando `zincos impact`. | Emite `CO:<files>` com pares que costumam mudar juntos sem chamada direta. |

---

## 6. Ranqueamento Intra-Arquivo: Símbolo, Linha, AST & Scanners (H087–H104)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H087 | Agentless (Xia et al., 2024) `[x]` | Localização hierárquica real: **Arquivo → Classe/Método → Linha**, ranqueando símbolos do arquivo contra a query. | Elimina despejar os 5 primeiros símbolos do topo (ex.: `malloc_trim@23` no Ferrum). |
| H088 | SweRank (ICLR 2026) `[x]` | Calcular BM25 local sobre `(nome_símbolo + assinatura + docstring_curta)` dentro dos top-K arquivos. | Entrega exatamente `VideoWatchdog` e `MpvPlayer` no `loc`/`ctx`. |
| H089 | Rust `#[cfg(test)]` / `#[test]` Skip `[x]` | Ignorar módulos `#[cfg(test)]` e funções `#[test]` no scanner Rust (`scan.rs`). | No Ferrum: build `32ms → 15ms`, índice `-25%`, zero testes no `loc`. |
| H090 | Rust `impl Struct` Grouping in `sig` `[x]` | Rastrear bloco `impl [Trait for] Type` atual para anotar métodos no `sig` e `loc` (`MpvPlayer::new`). | Resolve ambiguidade em arquivos Rust grandes (ex.: `player-engine/lib.rs`, 1840L). |
| H091 | Go `type (...)` / `const (...)` Block `[ ]` | Suportar declarações agrupadas em bloco `type ( A struct{}; B interface{} )` no scanner Go. | Aumenta cobertura de símbolos Go no `loc`/`sig`. |
| H092 | Python/JS/TS Test Decorator Skip `[ ]` | Pular classes/funções de teste embutidas no mesmo arquivo de produção (`if __name__ == "__main__":`, `describe(...)`). | Mantém `loc`/`ctx` focado em API de produção. |
| H093 | C/C++ Top-Level Functions `[x]` | Extrair definições de funções C/C++ top-level (`scan.rs`). | Preenche lacuna básica em codebases C/C++. |
| H094 | C/C++ Multi-line Signature Support `[ ]` | Juntar linha anterior quando `(` está no final ou retorno está em linha separada (padrão GNU/Linux). | Aumenta cobertura em C/C++ real. |
| H095 | JS/TS Method & Arrow Extraction `[ ]` | Extrair métodos de classe/objeto e `const foo = (...) =>` não exportados em TS/JS. | Cobre handlers internos em React/Node/Express. |
| H096 | Python Decorated Def Handling `[ ]` | Capturar `@decorator` acima de `def`/`class` (ex.: `@app.route`, `@property`, `@pytest.fixture`). | Enriquece `loc`/`sig` com semântica de rota/endpoint. |
| H097 | Function End-Line Tracking `[ ]` | Guardar `(start_line, end_line)` por símbolo no índice (ou heurística de indentação/chaves). | Permite que `zincos x file:sym` e `loc` saibam o tamanho exato da função sem reler tudo. |
| H098 | Symbol-Level Edit Anchor `[ ]` | Integrar `loc` + `anchor` opcional para já apontar bloco mínimo único editável. | Economiza mais 1 turno de agente LLM por edição. |
| H099 | Config/Schema Symbol Extraction `[ ]` | Extrair chaves top-level de `.toml` (`[dependencies]`, `[package]`), `.slint` (`component X`) e `.sql` (`CREATE TABLE`). | Estende busca semântica para repos como `ferrum-media-center`. |
| H100 | Docstring First-Line Summary `[ ]` | Em `sig`/`m`, incluir opcionalmente a 1ª linha da docstring (≤60 chars) para funções públicas sem body. | Aumenta acurácia do LLM ao escolher qual função abrir depois do `sig`. |
| H101 | Go/Rust Noise Filter `[x]` | Filtrar `*_test.{go,rs,js,ts}`, `testdata/` e `benches/` em `is_noise_path` (sem filtrar `*_test.py`!). | DeepSWE-113: Go Any@5 `+5.9pp`, Any@1 `+2.9pp`; `mobly/base_test.py` preservado. |
| H102 | `.slint`/`.toml`/`.sh`/`.xml` in `g`/`f` `[x]` | Varrer extensões de config/UI/shell em `zincos g` e `zincos f`. | No Ferrum: encontrou os 8 `Cargo.toml` e 2 `.slint` (invisíveis antes). |
| H103 | Visibility/Export Prior in Symbol Rank `[ ]` | Dar leve bônus (`1.15×`) a símbolos exportados (`pub`, `export`, Go UpperCase) em desempates intra-arquivo. | Prefere APIs públicas do módulo sobre helpers privados triviais. |
| H104 | AST-lite Scope Balance Check `[ ]` | Usar contador rápido de chaves/indentação em `scan.rs` para suportar `#[cfg(test)]` no **meio** do arquivo (não só no fim). | Evita descartar código de produção que eventualmente venha após módulo de teste. |

---

## 7. Fusão Multi-Sinal, Calibração de Confiança & Cascade (H105–H120)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H105 | Adaptive RRF `[x]` | Ajustar pesos de RRF conforme densidade de code-tokens da query. | MRR 0.600 em n=300. |
| H106 | Score-Aware Fusion `[x]` | Fusão clamped z-norm, `alpha=0.65`, `w_inv` peak-aware. | n=300: Any@10 88.3%, MRR 0.641. |
| H107 | Adaptive Cascade (`CASCADE_THRESH=0.96`) `[x]` | Expandir top-10 → K2 quando confiança `< 0.96`. | SWE-bench Full `avg_list=16.00`, 15.0% expansão, 91.24% cobertura. |
| H108 | Term-Coverage Confidence Signal `[x]` | Medir **fração de termos de alto IDF da query presentes no top-1** em vez de `top_score` RRF. | Corrige caso `"subtitles srt vtt"` no Ferrum (que não disparou `-- low conf`). |
| H109 | CombMNZ Fusion `[ ]` | Testar `CombMNZ` (soma dos scores normalizados × número de rankers que retornaram o arquivo) contra z-norm linear. | Recompensa arquivos que vencem simultaneamente em `.inv`, `.ninv`, grafo e co-change. |
| H110 | Entropy of Top-K Scores `[ ]` | Usar entropia de Shannon da distribuição de scores top-10 como gatilho alternativo do cascade. | Quando a lista é "chata" (sem vencedor claro), expande; quando é "pontuda", mantém @10. |
| H111 | Adaptive K2 Budget `[ ]` | Em vez de `K2=50` binário, expandir proporcionalmente à incerteza (`K2 = 15, 25, 50`). | Melhora trade-off `cobertura / avg_list` (menos tokens nos casos limítrofes). |
| H112 | Repo-Size Normalized Threshold `[ ]` | Ajustar limiar de confiança/cascade por `log(|files|)` do repositório. | Evita expandir demais em repos enormes (`django`/`sympy`) ou de menos em repos pequenos. |
| H113 | Ranker Agreement Gating `[ ]` | Disparar `low conf` quando top-1 de `.inv` (corpo) e top-1 de `.ninv` (símbolos) **discordam totalmente** e não há traceback. | Indica ao LLM para verificar com `zincos g` ou ampliar leitura. |
| H114 | Path-Diversity Reranking (MMR-lite) `[ ]` | No top-10 (ou top-5 do `ctx`), aplicar leve penalidade de redundância (MMR) para arquivos quase-idênticos no mesmo submódulo. | Aumenta `Any@10` quando o diretório candidato está incerto. |
| H115 | Multi-File Patch Recall Tuning `[ ]` | Quando o issue parece feature multi-arquivo (múltiplos verbos/seções), dar bônus a cobertura de módulos distintos. | Melhora `Rec@10` no DeepSWE-113 (média de ~7 arquivos gold). |
| H116 | Negative-Evidence Noise Downgrade `[ ]` | Rebaixar (×0.2) em vez de deletar `tests/`/`docs/`/`scripts/` quando **nenhum** arquivo de produção casa forte. | Equilibra zero poluição no caso normal com fallback se o repo for majoritariamente scripts/docs. |
| H117 | Score Calibration via Temperature `[ ]` | Normalizar scores por repo usando média/desvio do top-50 (mais estável que `min/max` quando há 1 outlier). | Evita que 1 match exato estranho esmague todos os outros candidatos para zero. |
| H118 | Per-Language Fusion Weighting `[ ]` | Calibrar `w_graph` vs `w_inv` por linguagem predominante do repo (ex.: Go tem menos arestas `import` locais que Python). | Extrai melhor o sinal disponível de cada ecossistema. |
| H119 | Abstention Mode (`--strict`) `[ ]` | Retornar `rc=1` / `low-conf` explícito quando cobertura de tokens raros = 0, evitando listar arquivos irrelevantes. | Previne *trajectory poisoning* (ACON 2026) no agente LLM. |
| H120 | Deterministic Tie-Breaking `[ ]` | Garantir desempate estável por `(in_degree desc, path asc)` em todos os rankers. | Elimina jitter entre builds/OSes em benchmarks pareados. |

---

## 8. Compressão de Contexto, Skeleton Pruning & Budget (H121–H138)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H121 | LongCodeZip Knapsack `[x]` | Empacotamento greedy value/cost em `zincos m -b tokens`. | Maximiza informação útil por token dentro do orçamento. |
| H122 | U-Shape Context Packing `[x]` | Posicionar arquivos mais críticos no início e fim do `ctx`. | Mitiga *Lost-in-the-Middle* (Liu et al., TACL 2024). |
| H123 | LaMR (COLM Workshop) `[ ]` | No `zincos x` / `ctx`, separar explicitamente **suporte estrutural** (imports, assinaturas, tipos) de **span semântico** (corpo alvo). | Até -31% tokens em tarefas multi-turno preservando compilabilidade mental. |
| H124 | Swe-Pruner (2026, `arXiv:2601.16746`) `[ ]` | Ao ler arquivo grande via `x`, colapsar corpos de funções **não-relacionadas** à query em `...` mantendo assinaturas. | Substitui `Read` integral de arquivos de 1000+ linhas por visão cirúrgica. |
| H125 | Literal/Array Compaction `[ ]` | Colapsar literais gigantes (arrays/maps/structs constantes >12 linhas) em `/* ... N lines */` no `sig`/`x`/`m`. | Ataca diretamente o `sig_tok=3230` em Go (`token_demo` 10× → >30×). |
| H126 | Deduplication of Boilerplate Imports `[ ]` | Agrupar imports repetidos/stdlib em uma linha resumida (`imports: std(4), crate(3)`) no `ctx`. | Recupera tokens nobres para definições e chamadas reais. |
| H127 | Token-Exact Budget Estimator `[ ]` | Calibrar estimador de tokens (`bytes/3.6` para código, não `bytes/4.0` genérico) por linguagem. | Evita estourar orçamento `-b` em código denso com pontuação (Rust/TS). |
| H128 | ACON / Sawtooth Context (ICML 2026) `[x]` | Estender `--seen` em `ctx`/`loc` para lembrar arquivos já entregues na sessão (via arquivo de estado opt-in) e omiti-los ou emitir só referência. | Flag `--seen <file>` em `zincos loc` (`tools.rs::LocOpts`). |
| H129 | Dynamic Slice Pruning (`x --slice`) `[ ]` | Melhorar `--slice` mantendo apenas linhas que citam a variável alvo + bloco de controle imediato (`if`/`for`/`return`). | Reduz leitura de funções longas em debugging. |
| H130 | Error-Log Stack Folding `[x]` | No `zincos log`/`check`, dobrar frames repetitivos de recursão e bibliotecas externas em `...[+N ext]`. | Estendido para `.cargo/registry/`, `/rustc/`, `/go/pkg/mod/` e `/go/src/`. |
| H131 | Diff Hunk Prioritization (`zincos d`) `[ ]` | Ordenar hunks do diff por impacto/arquivo de produção primeiro (testes/lockfiles resumidos em `+NL`). | Economiza tokens ao revisar diffs grandes. |
| H132 | Signature Minification Mode `[x]` | Flag `--compact` no `sig` para omitir lifetimes/generics triviais/annotations longas de estilo. | `zincos sig --compact` em `tools.rs` e `main.rs`. |
| H133 | Multi-File `sig` Batch `[x]` | Aceitar `zincos sig file1 file2 ... -b tokens` aplicando orçamento único entre vários arquivos. | Reduz chamadas CLI e evita que 1 arquivo gigante coma todo o orçamento. |
| H134 | Anchor Width Auto-Tuning `[x]` | No `zincos anchor`, expandir automaticamente linhas até garantir unicidade exata no arquivo (nunca ambíguo). | Já presente em `intel.rs::cmd_anchor`. |
| H135 | Comment Entropy Filter `[x]` | Filtrar comentários de baixa entropia mantendo `TODO`/`FIXME`/`SAFETY`/`NOTE:`. | Já presente em `tools.rs` e `intel.rs`. |
| H136 | Go Struct Field Folding `[x]` | Em `sig` de Go, limitar structs de config com >15 campos exibindo os campos mais referenciados + `(+N fields)`. | Folding compacto `[struct: N fields folded]` em `tools.rs::cmd_sig_opts`. |
| H137 | TS/JS Type Alias Folding `[x]` | Em `sig` de TS, compactar tipos literais/unions gigantes (>5 ramos) mantendo o nome e primeiros ramos. | Truncamento `\| ... (+N more)` em `tools.rs::cmd_sig_opts`. |
| H138 | Progressive Disclosure (`ctx` levels) `[x]` | Suportar `--depth 1|2|3` no `ctx` (só paths → assinaturas → slices de corpo) conforme o orçamento disponível. | `ctx --depth 1\|2\|3` e `--seen` em `main.rs`. |

---

## 9. Arquitetura de Índice, Latência, Memória & Escala (H139–H150)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H139 | Z2C Flat CSR `[x]` | Grafo pré-compilado flat CSR + noise bitset sem decode de varint no load. | `sympy` query: `29.5ms → 14.3ms`. |
| H140 | NINV1 Node Inverted Index `[x]` | Índice invertido de nós `O(log T)` (`idx.ninv`). | `sympy` query: `14.3ms → 3.8ms` (44× vs inicial). |
| H141 | LightRAG Incremental Manifest `[x]` | Manifesto de mtimes para pular re-scan em repos inalterados. | Rebuild instantâneo quando nada mudou. |
| H142 | Parallel File Walk & Scan `[x]` | Paralelizar leitura/parse/tokenização por threads `std::thread::scope` (zero dep!) acima de 32 arquivos. | Grafo 100% determinístico (`N915 E2178 F55 52454B` idêntico); `ferrum` `19ms → 16ms`, escala em repos grandes. |
| H143 | Memory-Mapped Index Read (`mmap`-free `read_exact` slice) `[ ]` | Reduzir alocações intermediárias no `load_fast_loc` e reutilizar buffers entre `.inv` e `.ninv`. | Corta latência de cold-start por chamada CLI (~0.3–1ms). |
| H144 | Single-File Archive Bundle (`idx` único) `[x]` | Empacotar `Z2C + INV + NINV + HIST + MTIMES` em um único arquivo `.git/zincos/index` com offset table. | `ZBND1` (`<idx>.bnd`) + `mmap` RO em `src/serve.rs` (Django 4.7MB: CLI `5.71ms → 3.16ms`, `serve` MISS `1.88ms`, HIT `0.015ms`). |
| H145 | Posting List Compression (Delta+VByte) `[ ]` | Usar delta-encoding ordenado nas posting lists do `.inv`/`.ninv` com skip pointers a cada 128 docs. | Reduz tamanho do índice em 30–50% e acelera interseção de termos frequentes. |
| H146 | Early-Termination (WAND / MaxScore) `[ ]` | Adicionar `max_term_score` por termo no `.inv` para pular docs impossíveis de entrar no top-50 (WAND). | Acelera queries muito longas (DeepSWE/full-PS) em repos 10k+ arquivos. |
| H147 | Respect Nested `.gitignore` `[x]` | Carregar `.gitignore` de subdiretórios (não só da raiz) e padrões `*` simples durante `walk`/`g`/`f`. | Suportado em `scan.rs::walk`. |
| H148 | Binary/Minified Guard `[x]` | Pular automaticamente arquivos com linha média >500 chars ou presença de byte `\0` nos primeiros 512B. | Aprovada no braço A (`scan.rs`, `0` regressões, `Rec@10 46.0% → 46.1%`, `2.14ms`). |
| H149 | `.git/zincos/idx` Default `[x]` | Guardar índice em `.git/zincos/` dentro de repos git (fallback `.zincos/` fora de git). | Nunca mais suja `git status` do usuário. |
| H150 | Index Schema Versioning + Auto-Rebuild `[x]` | Gravar `SCHEMA_VER` no header; se binário novo abrir índice antigo, avisar claro (ou re-buildar se `--root` salvo). | Aviso `W:stale inv schema` em `tools.rs::cmd_loc`. |

---

## 10. UX para Agentes LLM, CLI, Robustez & Avaliação (H151–H160)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H151 | `SIGPIPE` `SIG_DFL` `[x]` | Restaurar `SIGPIPE` em Unix no início de `main()`. | Fim de `panic` com `Broken pipe` ao usar `\| head`. |
| H152 | Semantic Exit Codes (`0/1/2`) `[x]` | `zincos g` e `f` retornam `0` (hit), `1` (0 hits), `2` (erro) + rodapé sempre presente. | LLM nunca mais confunde erro/flag inválida com "não existe no código". |
| H153 | `zincos f <pat>` + `g --code` + `a\|b` `[x]` | Busca de arquivos por caminho, `--code`, alternação `a\|b`, `-l`/`-c`/`-w`/`-C`/`--glob`. | Cobre ~95% das buscas de agente sem cair para `find`/`rg`. |
| H154 | Honest `gain` Baselines `[x]` | Separar `READ` / `RAW` / `TOT` / `SEARCH g: ESTIMATE ONLY`. | Elimina inflação de métricas no resumo de economia de tokens. |
| H155 | Stable `--json` / JSONL Output `[x]` | Flag `--json` em `loc`, `g`, `f`, `sig`, `s` para integração determinística por scripts e harnesses. | Elimina parsing frágil por texto em pipelines de agentes. |
| H156 | `zincos init claude\|gemini` `[x]` | Comando gerador de trecho mínimo para `CLAUDE.md`/`GEMINI.md` e hooks opcionais de índice/busca. | Reduz fricção de adoção manual do Zincos em novos projetos. |
| H157 | Repo-Level `eval` Subcommand (Self-Check) `[x]` | Mini-harness `zincos eval <cases.jsonl>` para medir `Any@1/5/10`, `MRR` e `avg_q` em <1s em qualquer repo. | Permite validar melhorias PT/EN e específicas de um repo sem SWE-bench inteiro. |
| H158 | SWE-Explore Line-Budget Metric (2026) `[x]` | Reportar **Recall@LineBudget** (ex.: 200, 500, 1000 linhas) além de `Any@K` nos benchmarks. | `bench_out/error_taxonomy.py --repos-dir`. |
| H159 | Stratified Error Taxonomy Report `[x]` | Classificar automaticamente cada miss do benchmark em: `noise_filter`, `vocab_gap`, `hub_shadow`, `parser_miss`, `multi_file_cut`. | `bench_out/error_taxonomy.py`. |
| H160 | Benchmark PT/EN Misto `[x]` | Adicionar suite fixa de 20–30 perguntas PT/EN reais (ex.: Ferrum + projeto Python PT) ao `bench_out/`. | Suite inicial `bench_out/pt_en_cases.jsonl` (`EVAL n=10 Any@1=80% Any@5=100% MRR=0.9000`). |

---

## 11. SOTA Determinístico 2025–2026 (H161–H172 — Zero-LLM)

| ID | Fonte / Artigo | Hipótese | O que soluciona |
|---|---|---|---|
| H161 | Adaptive $q$-log IDF (Code Retrieval, 2025–2026) `[x]` | Substituir `ln` RSJ-IDF por deformação $q$-log (`(x^(1-q)-1)/(1-q)`, testar `q∈[0.75, 0.90]`) no `ZINV3`. | `q=0.85` em `intel.rs::query_inv_bm25f_zinv3` (gate300 `61.33% @1`, MRR `0.7204`, DeepSWE `65.5% @1`). |
| H162 | LARGER (arXiv May 2026) `[x]` | Expansão estrutural CSR **filtrada por confiança da âncora lexical** (*active-set gating*: só expande top-1..3 quando `top_score` alto). | `v[0].1 >= 0.70` em `tools.rs::cmd_loc` (validado no Full 2294: `58.81% @1`, `90.54% @10`, `p=8.6e-9`). |
| H163 | LARGER (arXiv May 2026) `[x]` | Integrar peso de **link de teste ↔ produção** (`test_foo.py`/`foo_test.go` aponta para `foo.py`/`foo.go`) durante a expansão de grafo. | Transferência `+0.04` test→prod em `tools.rs::cmd_loc` (`Full 2294 Any@10 +10/-0` vs `v210`). |
| H164 | CoSIL (ASE/arXiv Oct 2025) `[✗]` | Busca em 2 fases determinística: poda de módulos irrelevantes no grafo de arquivos antes da propagação PPR no grafo de funções. | *Rejeitada em A/B RAM (850 casos Django, `zincos serve --stdio`): 2ª onda PPR nos top-5 com `w=0.04` e `w=0.10` deu delta 0.00pp em @1/@5/@10/MRR (+0.21ms/q).* |
| H165 | Repo Memory (ICLR 2026, Wang et al.) `[x]` | **Memória Semântica de Commits**: associar a cada arquivo o top-15 de tokens não-stop de suas mensagens de commit históricas em `idx.hist`. | `split_ident_tokens` + top-15 ponderado em `intel.rs::build_hist_index`. |
| H166 | Repo Memory (ICLR 2026) `[x]` | **Decaimento temporal + bug-fix churn** no `idx.hist`: commits recentes e com prefixo `fix`/`bug`/`regression` pesam mais que refactors antigos. | `recency = exp(-idx/250)` + `fix_mult = 1.6×` em `intel.rs::build_hist_index`. |
| H167 | IQLoc (arXiv Oct 2025 / Mar 2026) `[x]` | **Query Reduction por IDF**: adicionar probe extra contendo apenas os **top-8..12 termos de maior IDF** do issue inteiro. | `query_top_idf_terms` + consenso `+0.04` em `tools.rs::cmd_loc` (issues ≥40 palavras). |
| H168 | BoatSE / Reformulate-Retrieve-Localize (arXiv Dec 2025) `[x]` | Probe limpo contendo **apenas entidades de código** (backticks, `CamelCase`, `snake_case`, flags `--foo`, erros) separado da prosa. | Probe de entidades `+0.05` em `tools.rs::cmd_loc` (`cited Any@1 74.30%`, DeepSWE `65.5% @1`). |
| H169 | LLmiRQ (Shao & Yu, arXiv:2412.03754) `[ ]` | Fusão explícita em **3 canais independentes**: (1) entidades de código, (2) stack trace, (3) prosa BM25F — em vez de misturar pesos no mesmo mapa. | Evita que prosa longa afogue 1 erro/entidade exata citada no meio do texto. |
| H170 | BM25L / DPH Calibration (Code IR, 2025) `[ ]` | Comparar `BM25F` atual vs `BM25L` (deslocamento em `c`) especificamente em arquivos curtos/repetitivos Go/TS. | Melhora `Rec@10` em repos Go com muitos arquivos pequenos (DeepSWE Go). |
| H171 | Luxical-style Sparse n-grams (2026) `[x]` | Usar **character 4-gram Jaccard leve** apenas entre os termos `DF=0` da query e os **basenames** dos arquivos (em memória, `<0.3ms`). | Char 4-gram Jaccard ≥0.45 (`+0.04`) em `tools.rs::cmd_loc` (Full 2294 `uncited +3.64pp @1`, DeepSWE `66.4% @1`). |
| H172 | `ZINV3` Single-Pass Tokenize + Cache `[x]` | Unificar `weighted_query_tokens` entre `full_goal`, `head_probe` e `title_probe` + pré-checar `b"ZINV3\0"` com SIMD/lookup único. | `weighted_query_tokens_pub` + `query_top_idf_terms_map` (`avg_q` Full `5.47ms → 5.13ms`). |
| H173 | Stem Substring Match `[x]` | Match de substring bidirecional (`len >= 6`) entre tokens da query e `eff_stem` quando `4-gram Jaccard` falha (`+0.04`). | `eval_full_ram.py` (2294 casos): `Any@5 +7/-0 (+0.31pp, p=0.0156)`, `uncited @5 +0.53pp`. |
| H174 | LLmiRQ Probe Rebalance `[x]` | Reforçar `entity_probe` (`0.05 → 0.08`) e `title_probe` (`0.04 → 0.06`). | Empilhado c/ H173 (`n=2294`, 5.19s): `Any@1 +0.39pp`, `MRR 0.6679→0.6708`, `uncited @1/+0.64pp @5/+0.64pp`. |

---

## Priorização Sugerida (Próximo Ciclo — 100% Determinístico)

1. **H161** — Adaptive $q$-log IDF (1 linha, zero custo, alto potencial de contraste em `Any@1`).
2. **H167 + H168** — Query Reduction por IDF (top-10 termos) + probe só de entidades de código (IQLoc / BoatSE).
3. **H165 + H166** — Memória semântica de commits + peso `fix`/`bug` no `idx.hist` (Repo Memory, ICLR 2026 — maior aposta determinística para `vocab_gap_uncited`).
4. **H162** — Active-set confidence gating na expansão CSR (LARGER, 2026).
5. **H172** — Unificar tokenização entre probes para baixar `avg_q` de `5.12ms → <4.0ms`.
6. **Validação Final**: `Full 2294` + re-clone `DeepSWE-113` (`ZINV3` real em Go/Rust/TS).
