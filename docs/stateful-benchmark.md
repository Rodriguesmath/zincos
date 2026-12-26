# Zincos — Benchmark Longitudinal Stateful (Etapa 07)

**Data:** 2026-12-25  
**HEAD:** `6eb36e6f050d22d97f68a529a861c16c1a492f39` + alterações locais das Etapas 01–06 (`target/release/zincos`)  
**Script reproduzível:** [bench_longitudinal.py](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/bench_longitudinal.py)  
**Log bruto:** [bench_longitudinal.log](file:///home/rodrigues/.gemini/antigravity-cli/brain/f4322016-7c9e-42a4-906e-d096894951d6/scratch/bench_longitudinal.log)

---

## 1. Metodologia e Protocolo

- **Repositórios held-out (cópias limpas em `/tmp`, removidas ao final):**
  1. `ferrum-media-center` (Rust + Python)
  2. `atena` (Python + TypeScript/React)
- **Seleção determinística de consultas (`seed = 20261225`):** 6 consultas (`A..F`) extraídas automaticamente de definições reais de cada repositório.
- **Sequência longitudinal (9 turnos core + 2 verificações):**
  - Fase 1: `A, B, C`
  - Fase 2: `A, D, E`
  - Fase 3: `A, B, F`
  - Fase 4: edição do arquivo `A` em disco + nova consulta `A` (invalidação)
  - Fase 5 (`C_DELTA`): replay com `ack_seq = 1` obsoleto (custo de `resync`)
- **Braços comparados (mesmo binário, mesmo ambiente, `n=3, budget=1500` em `zincos_brief`):**
  - `A_STATELESS`: texto padrão sem `sid` nem envelope.
  - `B_FULL`: sessão explícita (`sid`) com `envelope: true, mode: "full"`.
  - `C_DELTA`: sessão explícita (`sid`) com `envelope: true, mode: "delta"` e `ack_seq` encadeado.

---

## 2. Resultados Brutos

| Repo | Braço | Bytes (9T) | Tok Est. (`B/4`) | Latência (ms) | Peak RSS (KiB) | Hits (`9T`) | Duplicatas | Edição (`stale`) | Custo Resync |
| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `ferrum-media-center` | `A_STATELESS` | 20,702 | 5,176 | 103.1 | 8,980 | 4/9 | 29 | 396 B (`ok=True`) | 0 B |
| `ferrum-media-center` | `B_FULL` | 27,770 | 6,943 | 102.8 | 9,148 | 4/9 | 17 | 969 B (`ok=True`) | 0 B |
| `ferrum-media-center` | `C_DELTA` | **20,320** | **5,080** | **100.5** | 9,156 | **7/9** *(incl. unchanged)* | **0** | 160 B (`ok=False`)* | 968 B |
| `atena` | `A_STATELESS` | 16,928 | 4,232 | **19.3** | 7,480 | 9/9 | 32 | 1,402 B (`ok=True`) | 0 B |
| `atena` | `B_FULL` | 26,419 | 6,605 | 20.0 | 7,612 | 9/9 | 21 | 2,464 B (`ok=True`) | 0 B |
| `atena` | `C_DELTA` | **16,198** | **4,050** | 20.8 | **7,324** | 9/9 | **0** | 1,930 B (`ok=True`) | 2,463 B |

*\*Nota transparente sobre `ferrum-media-center` / `C_DELTA` Fase 4 (`ok=False`): a consulta `A` amostrada por `seed=20261225` apontava para `app/tests/discovery.rs` sem palavra-chave `"test"` na query; como `zincos_brief` não retornou `discovery.rs` no Top 3, a edição em `discovery.rs` não gerou `updated` para essa query específica.*

---

## 3. Análise e Decisão Baseada em Dados

1. **Eliminação de duplicação:** `C_DELTA` reduziu entregas duplicadas de **61** (`A_STATELESS`) e **38** (`B_FULL`) para **0** nos dois repositórios.
2. **Economia líquida:** `C_DELTA` reduziu o tráfego acumulado em **-26.8%** (`ferrum-media-center`) e **-38.7%** (`atena`) em relação ao envelope `B_FULL`, e ainda superou o `A_STATELESS` em bytes totais mesmo pagando o overhead de serialização JSON do protocolo.
3. **Overhead de serialização & RAM:** diferença de latência entre `A`, `B` e `C` ficou dentro de `±2.6 ms` nos 9 turnos; Peak RSS manteve-se na faixa de `7.3–9.1 MiB`.
4. **Resync:** perda de `ack_seq` acionou `requires_resync: true` e `mode: "full"` deterministicamente (`968 B` em `ferrum-media-center`, `2,463 B` em `atena`).
5. **Decisão:** manter `envelope: true` / `mode: "delta"` como contrato opt-in para clientes stateful (e `A_STATELESS` / `delta=true` textual para clientes leves que não precisem de envelope JSON).
