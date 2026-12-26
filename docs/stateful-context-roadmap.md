# Zincos --- Stateful Context: Spec e Prompts de Execução

**Status:** proposta executável, não implementação validada.\
**Idioma:** português. Código e identificadores seguem convenções do
repositório.

## 1. Objetivo

Evoluir o Zincos de recuperação stateless para gerenciamento incremental
de contexto em sessões, preservando o motor existente. Este documento é
simultaneamente especificação normativa e pacote de prompts para o
agente de código. Execute uma etapa por vez; não interprete exemplos
como descrição do HEAD.

## 2. Regras normativas

-   Rust `std` puro; zero novas crates e zero novos blocos `unsafe`.
-   Preservar ranking, scores, CLI e MCP existentes, salvo alteração
    explicitamente autorizada.
-   Estado incremental é opt-in; clientes antigos continuam funcionando.
-   Não inventar testes, resultados, arquivos, APIs ou comportamento
    existente.
-   Antes de implementar, ler o código real e adaptar nomes e caminhos.
-   Não executar `git push`, alterar licença, apagar dados ou modificar
    arquivos não relacionados.
-   Não avançar automaticamente após um gate; aguardar autorização do
    usuário.
-   Não tratar economia de tokens como prova de melhor resolução.
-   Commits somente quando solicitados; não reverter mudanças
    pré-existentes.

## 3. Semântica do contexto

Evidência = unidade de conteúdo entregue ao cliente, com chave estável e
revisão verificável. O ledger registra entregas, não garante que o
modelo tenha retido o conteúdo. Uma sessão pertence a um
repositório/índice e a um cliente lógico. Sequência monotônica é local à
sessão. Delta é relativo ao estado confirmado pelo protocolo; se não
houver confirmação explícita, exigir sequência anterior do cliente ou
fornecer full/resync. `removed` só significa remoção do conjunto
acompanhado quando o escopo da consulta está definido; não inferir
exclusão global de evidência porque não apareceu em outra consulta.

## 4. Arquitetura alvo (ilustrativa)

``` rust
struct SessionId(u64);
struct IndexGeneration(u64);
struct ResponseSeq(u64);
struct SessionLedger {
    session_id: SessionId,
    generation: IndexGeneration,
    next_seq: ResponseSeq,
    entries: std::collections::HashMap<EvidenceKey, LedgerEntry>,
    accounted_bytes: usize,
}
```

Tipos são candidatos, não imposição de representação. Verificar IDs,
overflow, escopo de repositório, concorrência e limites. Não usar hash
não especificado como garantia de identidade entre processos.

``` json
{
  "protocol_version": 1,
  "generation": 7,
  "sequence": 3,
  "mode": "delta",
  "added": [],
  "updated": [],
  "removed": [],
  "unchanged_count": 2,
  "requires_resync": false
}
```

Exemplo conceitual, não schema final. Definir envelopes MCP válidos,
erros, negociação e payloads na implementação. Full deve permitir
ressincronização completa.

## 5. Fluxo operacional obrigatório

1.  Ler este documento e verificar `git status`, HEAD e mudanças locais.
2.  Executar apenas a etapa autorizada.
3.  Auditar código e testes antes de editar.
4.  Apresentar desenho adaptado e decisões no relatório; implementar
    dentro do escopo.
5.  Executar testes pertinentes e regressão disponível.
6.  Informar arquivos, comandos, resultados, riscos e pendências.
7.  Emitir gate e parar.

### Prompt mestre (copiar antes de cada etapa)

Você é o agente responsável pela implementação do Zincos. Leia
`docs/stateful-context-roadmap.md` integralmente e execute somente a
etapa indicada. Trate a Spec como contrato; reconcilie com o HEAD real.
Preserve Rust std, zero novas crates, zero novos blocos unsafe e
compatibilidade stateless. Não invente resultados. Não avance para a
próxima etapa nem faça commit sem autorização. Ao concluir, entregue
relatório de gate com evidências e aguarde.

### Formato obrigatório de relatório

``` text
ETAPA: N
HEAD: SHA
STATUS: APPROVED | APPROVED_WITH_NOTES | REJECTED
ARQUIVOS: ...
DECISÕES E DESVIOS: ...
COMANDOS EXECUTADOS: ...
TESTES: ... (resultado real)
INVARIANTES: ...
RISCOS/BLOQUEIOS: ...
PRÓXIMA AÇÃO: aguardar autorização
```

Gate APPROVED exige todos os critérios atendidos com evidência.
APPROVED_WITH_NOTES exige critérios essenciais atendidos e pendências
não bloqueantes explícitas. REJECTED se houver falha essencial, ausência
de validação necessária ou regressão não resolvida.

## 6. Etapas normativas e prompts

### Etapa 00 --- Baseline e auditoria

**Escopo obrigatório**

-   Registrar HEAD, árvore e ambiente
-   Mapear indexação, recuperação, cache, reload e MCP
-   Identificar estados implícitos e mecanismos reutilizáveis
-   Executar testes existentes e registrar falhas

**Entregáveis**

-   docs/stateful-baseline.md

**Gate de aceite**

-   SHA e comandos reproduzíveis registrados
-   Testes executados ou bloqueios documentados
-   Nenhuma mudança semântica

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 00 — Baseline e auditoria.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Registrar HEAD, árvore e ambiente
2. Mapear indexação, recuperação, cache, reload e MCP
3. Identificar estados implícitos e mecanismos reutilizáveis
4. Executar testes existentes e registrar falhas
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 00 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 01 --- Identidade de geração

**Escopo obrigatório**

-   Definir identidade de geração do índice e escopo por repositório
-   Garantir publicação transacional após construção bem-sucedida
-   Preservar geração anterior em falha
-   Testar reload e isolamento entre repositórios

**Entregáveis**

-   Implementação adaptada aos módulos existentes
-   Testes de geração e reload

**Gate de aceite**

-   Reload idempotente quando aplicável
-   Falha não publica índice parcial
-   Consultas não observam geração inconsistente

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 01 — Identidade de geração.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Definir identidade de geração do índice e escopo por repositório
2. Garantir publicação transacional após construção bem-sucedida
3. Preservar geração anterior em falha
4. Testar reload e isolamento entre repositórios
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 01 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 02 --- Ciclo de vida de sessão

**Escopo obrigatório**

-   Criar tipos de sessão e sequência
-   Implementar abertura, consulta e encerramento isolados
-   Definir comportamento de sessão desconhecida e expirada
-   Manter caminhos stateless intactos

**Entregáveis**

-   Lifecycle e testes

**Gate de aceite**

-   Sessões não compartilham estado
-   IDs não reutilizados indevidamente
-   Compatibilidade stateless comprovada

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 02 — Ciclo de vida de sessão.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Criar tipos de sessão e sequência
2. Implementar abertura, consulta e encerramento isolados
3. Definir comportamento de sessão desconhecida e expirada
4. Manter caminhos stateless intactos
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 02 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 03 --- Session Ledger

**Escopo obrigatório**

-   Registrar somente evidências efetivamente entregues
-   Definir chave estável e revisão de conteúdo
-   Implementar orçamento de entradas e bytes
-   Testar duplicatas, eviction e isolamento

**Entregáveis**

-   Ledger em RAM e testes

**Gate de aceite**

-   Nenhuma evidência registrada antes da entrega bem-sucedida
-   Limites obedecidos
-   Sem impacto no ranking

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 03 — Session Ledger.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Registrar somente evidências efetivamente entregues
2. Definir chave estável e revisão de conteúdo
3. Implementar orçamento de entradas e bytes
4. Testar duplicatas, eviction e isolamento
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 03 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 04 --- Context Delta

**Escopo obrigatório**

-   Implementar diff puro entre ledger e resultado atual
-   Definir added, updated, unchanged e removed conforme escopo
    explícito
-   Implementar sequência, resync e modo full
-   Testar repetição, mudanças, perdas e replay

**Entregáveis**

-   Planner e contrato versionado

**Gate de aceite**

-   Reconstrução do estado equivalente ao full
-   Delta opt-in
-   Falhas não avançam sequência

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 04 — Context Delta.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Implementar diff puro entre ledger e resultado atual
2. Definir added, updated, unchanged e removed conforme escopo explícito
3. Implementar sequência, resync e modo full
4. Testar repetição, mudanças, perdas e replay
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 04 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 05 --- Invalidação e evidências

**Escopo obrigatório**

-   Vincular revisões à geração e conteúdo
-   Invalidar contexto obsoleto no reload
-   Definir resync obrigatório quando não houver prova de continuidade
-   Testar alterações, remoções e falhas de reload

**Entregáveis**

-   Registro de evidências e testes

**Gate de aceite**

-   Nenhuma evidência antiga tratada como atual sem validação
-   Invalidação determinística

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 05 — Invalidação e evidências.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Vincular revisões à geração e conteúdo
2. Invalidar contexto obsoleto no reload
3. Definir resync obrigatório quando não houver prova de continuidade
4. Testar alterações, remoções e falhas de reload
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 05 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 06 --- Limites e observabilidade

**Escopo obrigatório**

-   Adicionar limites configuráveis de sessões e memória
-   Expor métricas agregadas sem conteúdo sensível
-   Testar saturação, expiração e concorrência conforme runtime

**Entregáveis**

-   Métricas e testes de limites

**Gate de aceite**

-   Memória limitada
-   Falhas explícitas
-   Sem vazamento entre sessões

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 06 — Limites e observabilidade.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Adicionar limites configuráveis de sessões e memória
2. Expor métricas agregadas sem conteúdo sensível
3. Testar saturação, expiração e concorrência conforme runtime
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 06 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 07 --- Benchmark longitudinal

**Escopo obrigatório**

-   Congelar dataset e protocolo experimental
-   Comparar baseline, ledger full e delta
-   Medir tokens, bytes, latência, RAM e qualidade
-   Publicar resultados brutos e metodologia

**Entregáveis**

-   Relatório reproduzível

**Gate de aceite**

-   Sem regressão inaceitável de qualidade
-   Resultados reais ou bloqueio explícito
-   Decisão baseada em dados

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 07 — Benchmark longitudinal.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Congelar dataset e protocolo experimental
2. Comparar baseline, ledger full e delta
3. Medir tokens, bytes, latência, RAM e qualidade
4. Publicar resultados brutos e metodologia
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 07 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

### Etapa 08 --- Integração e documentação

**Escopo obrigatório**

-   Documentar contrato MCP e exemplos
-   Adicionar testes end-to-end e compatibilidade
-   Atualizar README e changelog somente após validação

**Entregáveis**

-   Documentação e demonstração

**Gate de aceite**

-   Contrato público consistente
-   Gate final aprovado

**Prompt operacional para o agente**

``` text
Leia docs/stateful-context-roadmap.md integralmente.
Execute exclusivamente a Etapa 08 — Integração e documentação.
Verifique HEAD, árvore de trabalho, código real e relatórios dos gates anteriores.
Não assuma que estruturas ilustrativas existem.
Tarefas:
1. Documentar contrato MCP e exemplos
2. Adicionar testes end-to-end e compatibilidade
3. Atualizar README e changelog somente após validação
Implemente somente o necessário para os entregáveis desta etapa.
Preserve as regras normativas e os caminhos stateless.
Execute os testes pertinentes e registre comandos e resultados reais.
Verifique cada critério de aceite da Etapa 08 individualmente.
Se houver ambiguidade semântica que afete compatibilidade ou correção, pare e peça decisão.
Não implemente etapas posteriores, não faça commit e não avance automaticamente.
Emita o relatório obrigatório com veredito fundamentado e aguarde autorização.
```

## 7. Experimento de referência

Sequência ilustrativa: full A/B/C; consulta seguinte A/D/E; terceira
A/B/F. O conjunto acumulado pode ser A--F, mas a validade depende do
escopo e retenção do cliente. Comparar A baseline stateless, B ledger
com full, C ledger com delta. Mesmos dados, tarefas, versão, ambiente e
orçamento. Medir tokens cumulativos, bytes, latência, RAM, duplicação,
localização, sucesso do agente e contexto obsoleto. Registrar custo de
serialização e resync. Não publicar números ilustrativos como
resultados.

## 8. Fora de escopo

Prefetch especulativo, planner preditivo, persistência entre reinícios,
distribuído, LLM embutido e alteração de ranking ficam fora desta fase.
Podem ser especificados posteriormente após gate final.

## 9. Decisões a validar na auditoria

-   Escopo real de `removed` e do conjunto acompanhado.
-   ACK explícito versus confirmação por sequência anterior.
-   Identidade de evidência e revisão determinística.
-   Serialização por sessão versus concorrência.
-   TTL, eviction e semântica de reabertura.
-   Contrato MCP e negociação de capacidade.
-   Caminhos reais, comandos de teste e compatibilidade de versões.

## 10. Comando inicial

Cole o Prompt Mestre e, abaixo dele, o prompt operacional da Etapa 00.
Depois envie cada prompt subsequente somente após revisar e autorizar o
gate anterior.
