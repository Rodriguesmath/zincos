# Auditoria Canônica Zincos

## 1. Splits Oficiais + Holdout por Repo (~20%)

| Split | Versão | n | Any@1 | Rec@1 | All@1 | Any@5 | Rec@5 | All@5 | Any@10 | Rec@10 | All@10 | MRR@10 | avg_q (ms) |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Full | `e3adbe0` | 2294 | 48.56% | 41.21% | 36.62% | 77.99% | 69.17% | 62.29% | 85.48% | 77.96% | 71.36% | 0.6110 | 5.41 |
| Full | `6d8e74a` | 2294 | 53.49% | 45.26% | 40.10% | 79.21% | 70.62% | 63.91% | 86.88% | 79.46% | 73.02% | 0.6447 | 4.36 |
| Full | `dqp2` | 2294 | 55.23% | — | — | 82.82% | — | — | 88.97% | — | — | 0.6685 | 3.97 |
| Verified | `e3adbe0` | 500 | 49.00% | 45.34% | 42.40% | 78.20% | 74.82% | 71.60% | 87.00% | 83.86% | 80.40% | 0.6178 | 5.92 |
| Verified | `6d8e74a` | 500 | 54.40% | 50.02% | 46.60% | 80.20% | 76.20% | 72.40% | 89.80% | 86.85% | 83.80% | 0.6558 | 4.61 |
| Verified | `dqp2` | 500 | 55.40% | — | — | 83.80% | — | — | 89.60% | — | — | — | — |
| Lite | `e3adbe0` | 300 | 45.33% | 45.33% | 45.33% | 76.00% | 76.00% | 76.00% | 81.67% | 81.67% | 81.67% | 0.5870 | 5.67 |
| Lite | `6d8e74a` | 300 | 49.33% | 49.33% | 49.33% | 77.67% | 77.67% | 77.67% | 83.00% | 83.00% | 83.00% | 0.6120 | 4.63 |
| Lite | `dqp2` | 300 | 51.67% | — | — | 78.67% | — | — | 85.33% | — | — | — | — |
| HoldoutRepo20 | `e3adbe0` | 470 | 42.98% | 35.32% | 30.43% | 76.17% | 65.67% | 57.02% | 86.17% | 76.96% | 68.09% | 0.5722 | 2.76 |
| HoldoutRepo20 | `6d8e74a` | 470 | 47.87% | 39.13% | 33.62% | 78.30% | 68.28% | 59.79% | 87.23% | 77.93% | 68.72% | 0.6064 | 2.40 |
| HoldoutRepo20 | `dqp2` | 470 | 48.30% | — | — | 81.49% | — | — | 88.51% | — | — | — | — |

> **`dqp2` = full-issue query protocol + head-probe consensus boost (PROBE_W=0.08).**
> Protocolo: `loc` recebe a `problem_statement` completa (sem truncar em 600 chars / 24 tokens);
> o probe compacto (24 word tokens do head) vota +0.08 nos arquivos top-5 de `.inv`/`.ninv`.
> Baseline `6d8e74a` usa o protocolo canônico (24 tokens de `ps[:600]`).
> Arquivo de resultados: `bench_out/dqp2_fullps_full2294.jsonl`. Gate300 dev: `bench_out/gate300/dqp2_fullps.jsonl`.

## 1b. McNemar Pareado: `6d8e74a` vs `dqp2` (Full n=2294, protocolo diferente)

| Métrica | `6d8e74a` | `dqp2` | a (só novo) | b (só antigo) | p McNemar |
|---|---|---:|---:|---:|---:|
| Any@1 | 0.5349 | 0.5523 | 273 | 233 | 8.29e-02 |
| Any@5 | 0.7921 | 0.8282 | 200 | 117 | 3.64e-06 *** |
| Any@10 | 0.8688 | 0.8897 | 131 | 83 | 1.26e-03 ** |

Por tier: CITADO (n=1361) @1 +3.60pp (p=9.7e-03), @5 +5.95pp (p=4.2e-09), @10 +4.33pp (p=2.3e-08).
NÃO CITADO (n=933): sem diferença significativa (@1 -0.96pp, p=0.53). HOLDOUT_REPO_20 (n=470): @5 +3.19pp (p=0.105), sem regressão.

Gate300 dev (braços pareados, n=300): baseline 55.0/81.0/90.7 MRR 0.6400 · main@fullps 53.7/84.7/89.7 MRR 0.6445 · **dqp2 56.0/86.0/90.7 MRR 0.6625** (@5 p=2.4e-02 vs baseline; dqp2 domina o controle main@fullps em todas as métricas → o ganho não é só do protocolo full-text, é do consenso probe).

## 1c. Isolamento de Componentes no Full n=2294 (braço controle `main@fullps`)

| Braço | Any@1 | Any@5 | Any@10 | MRR@10 |
|---|---:|---:|---:|---:|
| `6d8e74a` (protocolo canônico 600/24tok) | 53.49% | 79.21% | 86.88% | 0.6447 |
| `main@fullps` (protocolo full-text, código baseline) | 54.32% | 81.17% | 88.10% | 0.6582 |
| `dqp2` (full-text + probe consensus +0.08) | 55.23% | 82.82% | 88.97% | 0.6685 |

| Contraste | Δ@1 | Δ@5 | Δ@10 | Fonte do ganho |
|---|---|---|---|---|
| main@fullps vs baseline | +0.83pp (p=0.43) | +1.96pp (p=0.020 *) | +1.22pp (p=0.082) | protocolo full-text |
| dqp2 vs main@fullps | **+0.91pp (p=0.0046 \*\*)** | **+1.65pp (p=3.2e-05 \*\*\*)** | **+0.87pp (p=0.0022 \*\*)** | probe consensus |

Artefatos: `bench_out/main_fullps_full2294.jsonl` (controle), `bench_out/dqp2_fullps_full2294.jsonl` (candidato).
Correção de narrativa: no gate300 (n=300) o controle parecia REGREDIR @1 (53.7); no Full n=2294 o protocolo full-text sozinho já é levemente positivo em @1 (+0.83pp) — amostra pequena enganou. Os DOIS componentes contribuem; o probe consensus adiciona ganho significativo em todas as métricas (p<0.005).

## 2. McNemar Pareado Exato + Wilson 95% + Tabela 2x2

### Full: `e3adbe0` vs `6d8e74a` (n=2294)

| Métrica | `e3adbe0` [Wilson 95%] | `6d8e74a` [Wilson 95%] | a (só novo) | b (só antigo) | c (ambos) | d (nenhum) | p McNemar |
|---|---|---|---:|---:|---:|---:|---:|
| Any@1 | 0.4856 [0.4652,0.5061] | 0.5349 [0.5144,0.5552] | 152 | 39 | 1075 | 1028 | 5.89e-17 |
| Any@5 | 0.7799 [0.7624,0.7963] | 0.7921 [0.7750,0.8082] | 61 | 33 | 1756 | 444 | 0.005078 |
| Any@10 | 0.8548 [0.8398,0.8687] | 0.8688 [0.8544,0.8820] | 43 | 11 | 1950 | 290 | 1.401e-05 |

### HoldoutRepo20: `e3adbe0` vs `6d8e74a` (n=470)

| Métrica | `e3adbe0` [Wilson 95%] | `6d8e74a` [Wilson 95%] | a (só novo) | b (só antigo) | c (ambos) | d (nenhum) | p McNemar |
|---|---|---|---:|---:|---:|---:|---:|
| Any@1 | 0.4298 [0.3858,0.4749] | 0.4787 [0.4339,0.5239] | 30 | 7 | 195 | 238 | 0.0001911 |
| Any@5 | 0.7617 [0.7212,0.7980] | 0.7830 [0.7435,0.8179] | 19 | 9 | 349 | 93 | 0.08716 |
| Any@10 | 0.8617 [0.8275,0.8900] | 0.8723 [0.8391,0.8995] | 9 | 4 | 401 | 56 | 0.2668 |

## 3. Decomposição por Tier (`citado` vs `não citado`)

| Tier | Versão | n | Any@1 | Any@5 | Any@10 | MRR@10 |
|---|---|---:|---:|---:|---:|---:|
| citado | `e3adbe0` | 1361 | 57.38% | 84.72% | 90.45% | 0.6927 |
| citado | `6d8e74a` | 1361 | 62.31% | 85.53% | 91.26% | 0.7231 |
| citado | `dqp2` | 1361 | 65.91% | 91.48% | 95.59% | — |
| não citado | `e3adbe0` | 933 | 35.69% | 68.17% | 78.24% | 0.4920 |
| não citado | `6d8e74a` | 933 | 40.62% | 69.99% | 80.49% | 0.5304 |
| não citado | `dqp2` | 933 | 39.66% | 70.20% | 79.31% | — |

## 4. Breakdown por Repositório (`6d8e74a`)

| Repositório | n | Any@1 | Any@5 | Any@10 | MRR@10 | avg_q (ms) | gold_noise |
|---|---:|---:|---:|---:|---:|---:|---:|
| django/django | 850 | 52.71% | 79.06% | 87.76% | 0.6418 | 5.78 | 0 |
| sympy/sympy | 386 | 51.55% | 75.39% | 81.87% | 0.6154 | 5.58 | 1 |
| scikit-learn/scikit-learn | 229 | 78.60% | 91.27% | 93.45% | 0.8385 | 3.26 | 11 |
| sphinx-doc/sphinx | 187 | 49.73% | 73.80% | 83.42% | 0.6022 | 3.22 | 1 |
| matplotlib/matplotlib | 184 | 52.17% | 81.52% | 89.13% | 0.6434 | 2.94 | 12 |
| pytest-dev/pytest | 119 | 48.74% | 77.31% | 84.87% | 0.6020 | 1.99 | 1 |
| pydata/xarray | 110 | 48.18% | 80.00% | 90.00% | 0.6235 | 1.92 | 5 |
| astropy/astropy | 95 | 51.58% | 76.84% | 84.21% | 0.6264 | 3.65 | 0 |
| pylint-dev/pylint | 57 | 31.58% | 66.67% | 80.70% | 0.4635 | 2.42 | 3 |
| psf/requests | 44 | 38.64% | 79.55% | 88.64% | 0.5599 | 1.37 | 0 |
| mwaskom/seaborn | 22 | 36.36% | 90.91% | 95.45% | 0.5727 | 1.49 | 0 |
| pallets/flask | 11 | 72.73% | 100.00% | 100.00% | 0.8636 | 1.29 | 0 |

## 5. Artefatos e Build

| Versão | Binário (KB) | avg_build (ms) | avg_inv (KB) | avg_q (ms) |
|---|---:|---:|---:|---:|
| `e3adbe0` | 1050.2 | 426.6 | 492.3 | 5.41 |
| `6d8e74a` | 1059.6 | 310.0 | 492.3 | 4.36 |

## 6. Cascade Adaptativo — coverage@budget (métrica PRÓPRIA, separada das tabelas top-k)

> **Natureza:** camada de produto com métrica própria. A cobertura@adaptativa é SUPERSET construído
> da cobertura@10 (listas expandidas contêm o top-10) — NÃO comparável nem reportável como Any@10.

**Regra pré-registrada** (calibrada SÓ no gate300, congelada antes do Full):
`--cascade K2` expande a lista de `limit`(10) para K2(50) quando o score absoluto do top-1
da lista final < `CASCADE_THRESH = 0.97`. Critério: máxima cobertura s.t. avg_list ≤ 16.
Sinais avaliados no gate300 (top/peak/share/near do `zconf`): `top` venceu a curva custo-cobertura.

| Cenário | Expansão | avg_list | Cobertura |
|---|---:|---:|---|
| fixo @10 (baseline) | 0% | 10.0 | 88.97% |
| fixo @50 (teto, gate300) | 100% | 50.0 | 97.3% (gate300) |
| **cascade Full n=2294** | **17.7%** | **17.0** | **91.54% (+2.57pp, 59 resgates)** |
| cascade Holdout n=470 | 16.8% | — | 88.51% → 91.70% (+15 resgates) |

- Gold resgatado: mediana no rank 19 (faixa 11–50).
- Gate300 modo produto == simulação exata (15% / 15,9 / 93,3%).
- **Desvio reportado:** avg_list Full 17,0 vs orçamento pré-registrado ≤16 (shift de expansão 15%→17,7%). Re-tuning pós-Full seria pós-hoc; fica registrado para a próxima iteração se orçamento estrito for exigido.
- Por repo: nenhum regresso; pylint (pior @10) mais expande (36,8%), flask/requests quase não expandem.
- Artefatos: `bench_out/casc_prod_full2294.jsonl` (produto), `bench_out/gate300/casc_cal_gate300.jsonl` (calibração top-50+zconf), `bench_out/gate300/casc_prod_gate300.jsonl`.

## 7. Benchmark Isolado DeepSWE-113 (localização multi-linguagem, corpus inédito)

**Protocolo:** regras do corpus DeepSWE (datacurve-ai/deep-swe) aplicadas sem LLM —
query = `instruction.md` integral (o prompt exato que o agente vê); gold = arquivos do
`solution/solution.patch` (gabarito oficial, nunca mostrado ao zincos); repo clonado no
`base_commit_hash`. 113 tasks: 35 TS / 34 Go / 34 Python / 5 Rust / 5 JS, 92 repos,
106/113 feature requests (sem traceback), gold médio de ~7 arquivos (1..36).

| Braço | Any@1 | Any@5 | Any@10 | Rec@10 | MRR | avg_q |
|---|---:|---:|---:|---:|---:|---:|
| `dqp2+cascade` (main) | **61.1%** | **88.5%** | **92.9%** | **43.3%** | **0.7309** | 2.18ms |
| `6d8e74a` (protocolo 600/24tok) | 49.6% | 79.6% | 83.2% | 39.1% | 0.6260 | 1.47ms |

- McNemar Any@10 pareado: +13/-2, **p=0.007** — o ganho do protocolo full-PS + probe
  consensus TRANSFERE para corpus out-of-distribution, ampliado (+11.5pp Any@1 vs
  +1.7pp no SWE-bench): instruções de feature longas beneficiam mais do que bug reports.
- Cascade (coverage@budget): 20% expansão, avg_list 17.7 → Any 92.9%→94.7%; nos
  expandidos o Recall de arquivos sobe 29.7%→54.5%.
- Por linguagem (CUR Any@10): TS 100% · JS 100% · Python 97.1% · **Go 82.4%** · **Rust 80%**
  (Any@1 em Go só 41.2% → scanner Go é o próximo alvo técnico).
- Artefatos: `bench_out/deepswe113/{results.jsonl,run_deepswe113.py,analyze.py}`.

## 8. Orçamento de Tokens até o Ponto de Partida (demo do pitch central)

Amostra estratificada determinística (seed 42) de 20 tasks DeepSWE (4/linguagem).
Pergunta: "onde trabalhar e o que existe lá" — custo em tokens do caminho com vs sem zincos.

| Caminho | Tokens |
|---|---:|
| Ler conteúdo bruto dos gold files (solução de referência) | 498.914 |
| `zincos loc` + `zincos sig` dos mesmos arquivos | **16.334** |

**Compressão 31× (zincos = 3,3% do orçamento).** Mediana por task 2,4%; por linguagem:
TS 106× · JS 81× · Rust 48× · Python 23× · Go 10×. Limite inferior conservador — não
contabiliza leituras de arquivos errados durante exploração sem mapa (o que o `loc`
elimina), nem o `ctx`/`x` que substitui leituras integrais posteriores.
Artefatos: `bench_out/deepswe113/{token_demo.py,token_demo.jsonl}`.

## 9. Rodada Oficial `v210` (`ZINV3` BM25F no-coord + H011–H034 + H161/162/165–168/171)

Zero LLM, zero GPU, zero reranker, binário Rust zero-dep **1.3 MB**, `avg_q` **5.47ms**.
Artefato: `bench_out/v210_full2294.jsonl`.

| Split | `dqp2` Any@1 / @5 / @10 | **`v210` Any@1 / @5 / @10** | Δ Any@1 / @5 / @10 | MRR@10 |
|---|---|---|---|---:|
| **Full (n=2294)** | 55.23% / 82.82% / 88.97% | **58.81% / 84.31% / 90.54%** | **+3.57 / +1.48 / +1.57pp** | **0.6961** (+0.0276) |
| **Verified (n=500)** | 55.40% / 83.80% / 89.60% | **59.60% / 85.00% / 92.00%** | **+4.20 / +1.20 / +2.40pp** | — |
| **Lite (n=300)** | 51.67% / 78.67% / 85.33% | **53.33% / 80.33% / 87.00%** | **+1.67 / +1.67 / +1.67pp** | — |

- McNemar pareado Full (`n=2294`):
  - **Any@1**: `+140/-58`, **`p = 8.592e-09`**
  - **Any@5**: `+66/-32`, **`p = 7.699e-04`**
  - **Any@10**: `+49/-13`, **`p = 4.818e-06`**
- `Rec@1/5/10`: **49.21% / 75.59% / 83.55%** · `All@1/5/10`: **43.29% / 68.57% / 76.98%** · Miss@10: `253 → 217` (**-14.2%**).
- Por tier:
  - `cited` (n=1361): **69.43% / 92.58% / 96.47%** (`+3.53pp @1`, `p = 2.44e-05`)
  - `uncited` (n=933): **43.30% / 72.24% / 81.89%** (`+3.64pp @1`, `p = 9.61e-05`; `+2.57pp @10`, `p = 1.16e-04`)
- `DeepSWE-113` (cache `ZINV2`, out-of-distribution): **Any@1 66.4% · Any@5 89.4% · Any@10 93.8% · Rec@10 46.6%**.

## 10. Rodada Oficial Final `v230` (`+ noise/xlong/tb_post_znorm + H163 + H172 + hist filter + ctx flags`)

Zero LLM, zero GPU, zero reranker, binário Rust zero-dep **1.3 MB**, `avg_q` **5.13ms** (`-0.34ms` vs `v210`).
Artefato: `bench_out/v230_final_full2294.jsonl`.

| Split | `dqp2` Any@1 / @5 / @10 | **`v230` Any@1 / @5 / @10** | Δ vs `dqp2` | MRR@10 |
|---|---|---|---|---:|
| **Full (n=2294)** | 55.23% / 82.82% / 88.97% | **59.11% / 84.22% / 90.98%** | **+3.88 / +1.39 / +2.01pp** | **0.6996** (+0.0311) |
| **Verified (n=500)** | 55.40% / 83.80% / 89.60% | **60.00% / 85.20% / 92.00%** | **+4.60 / +1.40 / +2.40pp** | — |
| **Lite (n=300)** | 51.67% / 78.67% / 85.33% | **52.67% / 80.00% / 87.67%** | **+1.00 / +1.33 / +2.34pp** | — |

- McNemar pareado Full (`n=2294`) vs `dqp2`:
  - **Any@1**: `+150/-61`, **`p = 1.377e-09`**
  - **Any@5**: `+70/-38`, **`p = 2.855e-03`**
  - **Any@10**: `+58/-12`, **`p = 2.249e-08`** (`+10/-0` vs `v210`, **`p = 1.953e-03`**!)
- `Rec@1/5/10`: **49.39% / 75.52% / 83.86%** · `All@1/5/10`: **43.42% / 68.53% / 77.16%** · Miss@10: `253 → 207` (**-18.2%**).
- Por tier:
  - `cited` (n=1361): **69.58% / 92.51% / 96.84%** (`+3.67pp @1`, `p = 2.65e-05`; `+1.25pp @10`, `p = 1.51e-03`)
  - `uncited` (n=933): **43.84% / 72.13% / 82.42%** (`+4.18pp @1`, `p = 7.24e-06`; `+3.11pp @10`, `p = 8.96e-06`)
- `DeepSWE-113` (cache `ZINV2`): **Any@1 66.4% · Any@5 91.2% · Any@10 92.9% · Rec@10 46.4%**.

## 11. Rodada Oficial Final `v240` (`243469e` — `H173` + `H174` + `ALPHA=0.30` + `head=0.15` + `ZBND1+mmap`)

Zero LLM, zero GPU, zero reranker, binário Rust zero-dep **1.4 MB**, **`avg_q` CLI `4.07ms`** (`-1.06ms` vs `v230` via `ZBND1+mmap`).
Artefato: `bench_out/v240_final_full2294.jsonl`.

| Split | `dqp2` Any@1 / @5 / @10 | **`v240` Any@1 / @5 / @10** | Δ vs `dqp2` | MRR@10 |
|---|---|---|---|---:|
| **Full (n=2294)** | 55.23% / 82.82% / 88.97% | **59.50% / 85.48% / 91.33%** | **+4.27 / +2.66 / +2.35pp** | **0.7043** (+0.0358) |
| **Verified (n=500)** | 55.40% / 83.80% / 89.60% | **61.00% / 86.00% / 92.20%** | **+5.60 / +2.20 / +2.60pp** | — |
| **Lite (n=300)** | 51.67% / 78.67% / 85.33% | **53.33% / 82.00% / 87.67%** | **+1.66 / +3.33 / +2.34pp** | — |

- McNemar pareado Full (`n=2294`) vs `dqp2`:
  - **Any@1**: `+162/-64`, **`p = 1.101e-10`**
  - **Any@5**: `+100/-39`, **`p = 3.597e-07`** (`+62/-33`, `+1.26pp` vs `v230`, **`p = 3.833e-03`**!)
  - **Any@10**: `+68/-14`, **`p = 1.135e-09`**
- `Rec@1/5/10`: **49.84% / 76.89% / 84.24%** · `All@1/5/10`: **43.90% / 69.97% / 77.59%** · Miss@10: `253 → 199` (**-21.3%**).
- Por tier vs `dqp2`:
  - `cited` (n=1361): **69.51% / 94.05% / 97.13%** (`+3.60 / +2.57 / +1.54pp`, todos `p < 5e-05`)
  - `uncited` (n=933): **44.91% / 72.99% / 82.85%** (**`+5.25pp @1`**, `p = 1.24e-07`; **`+3.54pp @10`**, `p = 8.70e-06`)
- `avg_q` CLI caiu de `5.13ms → 4.07ms` (`+0.10ms` vs `dqp2` `3.97ms`, com todo o pipeline `ZINV3 + H161..H174` ativo!).
