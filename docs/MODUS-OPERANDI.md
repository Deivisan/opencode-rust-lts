# Modus Operandi — lei permanente de verificação e handoff do fork rodin

Status: **vigente, permanente (atualizado 2026-12-10)**. Este documento é a fonte
única do *como* trabalhamos em **todo** ciclo do fork — não só no port 2.4.6 que o
originou. Complementa `AGENTS.md` (regras duras do repo), `docs/HOST.md` (desenho do
produto), `docs/UPSTREAM.md` (superfícies que nunca mudam) e o plano do ciclo vigente
(`docs/UPGRADE-2.5.1.md`; o do ciclo anterior fica em `docs/UPGRADE-2.4.6.md`).

## 1. Por quê

O port 2.4.6 (186 commits upstream) foi executado com um *juiz externo por batch*:
cada branch de batch rodava `test-rodin.yml` no GitHub Actions (ARM, ~16–22 min/ciclo).
Funcionou — separou ruído de defeito real e gerou os fixes que destravavam várias
branches ao mesmo tempo — mas é caro em tempo de parede: a latência de 20 min por
veredito serializa correções triviais (erro de compilação de 1 linha, expectativa de
teste desatualizada) que um checkpoint local de 10–25 s resolveria.

Ao mesmo tempo, compilar a workspace inteira no aparelho é inviável: foi o que levou
os núcleos a 93 °C no incidente térmico (cargo paralelo + `CARGO_TARGET_DIR`
compartilhada). O desenho abaixo guarda o juiz externo onde ele importa e usa
checkpoints locais curtos onde o custo térmico é comprovadamente baixo.

## 2. A pirâmide de verificação (nesta ordem, sempre)

1. **Parse-check (segundos, zero risco):** `rustfmt --edition 2024 --emit stdout <arquivo>`
   em cada arquivo editado. Pega erro de sintaxe antes de qualquer coisa.
2. **Checkpoint local rápido (< 60 s):** `cargo check -p <crate>` incremental, **um crate
   por vez**, com `timeout` e leitura de temperatura antes/depois. **Se o batch tocou
   testes, use `--tests`** — `cargo check` sem `--tests` não compila alvos de teste e
   deixa passar erro de import que só o gate pega (foi o furo do P1 em 2026-12-10:
   `Value` sem import em `tests/openai_chat.rs`, gate vermelho). Só crates medidos:
   `oc-config` (~13 s), `oc-util` (~8 s), `oc-machine` (~8 s), `oc-ai` (~20 s) — e, por
   extensão e com o mesmo teto, `oc-storage`, `oc-tools`, `oc-server`, `oc-mcp`,
   `oc-codemode`, `oc-tui`, `ocd` quando o diff for pequeno. **Nunca** `cargo test`
   da workspace, **nunca** build paralelo, **nunca** dois cargos ao mesmo tempo.
3. **Teste local focado (quando aplicável e leve):** um único teste de um crate leve
   (ex.: `cargo test -p oc-machine --test driver <nome>`) em rajada cronometrada.
   Se passar de ~45–50 °C no sensor (`/sys/class/thermal/thermal_zone0/temp`,
   milésimos de grau), **para** e deixa o resto pro Actions.
4. **Juiz externo (GitHub Actions):** `test-rodin.yml` por ref — a prova que vale.
   Continua obrigatório como gate de integração e de release. A economia vem de
   *não* gastar um ciclo de 20 min por erro trivial: o checkpoint local filtra a
   maior parte dos erros de compilação/expectativa antes do dispatch.

### Regra dura de temperatura

- `oc-core` **não** é checkpoint local: `cargo check -p oc-core` incremental já
  passou de 90 s (timeout) no aparelho frio — é o crate que frita. `oc-core` só
  via Actions.
- Sensor de referência: `thermal_zone0` (bms). Baseline frio ≈ 38–42 °C.
  - ≤ 45 °C: pode rodar checkpoint curto.
  - 45–55 °C: só terminar o que já está rodando; não iniciar nada novo.
  - \> 55 °C: parar tudo, esperar esfriar. Acima de ~80 °C (regra histórica do
    `AGENTS.md`) é proibido iniciar qualquer compilação.
- Uma rajada = um comando `cargo` de curta duração. Entre rajadas, releia o sensor.
  Se um checkpoint estourar o `timeout`, trate como "crate pesado demais pra cá":
  não repita com timeout maior — mande pro Actions.

## 3. Papéis

- **Subagentes de código** (sessões filhas): só leem/escrevem código na worktree
  designada e fazem parse-check. **Nunca** compilam, **nunca** commitam. Modelo
  padrão: `opencode/muse-ember-1.1-free` (ver `AGENTS.md`).
- **Agente orquestrador** (sessão principal): integra, commita, dispara Actions,
  lê o log de falha (`gh run view <id> --log-failed`), diagnostica pela causa-raiz
  no código/diff upstream, corrige com edição mínima e re-dispara. É o dono do loop.
- **Revisor ponta a ponta** (DeepSeek V4 Flash via OpenCode Go — ver §6): sessão
  especializada que, **depois** que as runs atuais terminarem, revisa o conjunto
  integrado, corrige os erros que os workflows acusarem e roda os checkpoints leves
  pra economizar ciclos de Actions. Não implementa batches novos.
- **Próximo orquestrador** (nova sessão, pós-revisão): lê este documento + os prompts
  de handoff, mantém os watchers, e só então retoma a abertura de workflows — já
  com a pirâmide do §2 (checkpoint local leve primeiro, Actions depois).

## 4. Monitoramento (watchers)

Ferramenta: `~/.local/bin/watch-rodin-run <run-id>` (sonda `gh` a cada 45 s; ao
concluir, imprime branch/resultado/URL e, se falhou, as linhas
`FAILED`/`error`/`panicked` do `--log-failed`). Um sondador em background por run
ativo. O término de cada sondador é o aviso automático de conclusão/erro — o
orquestrador colhe, diagnostica e corrige sem o dono precisar perguntar.

Regras:

- Todo `gh workflow run` novo ganha um watcher imediatamente.
- Watcher que volta `failure` ⇒ ler o log, classificar (ruído conhecido × erro
  próprio), corrigir, re-dispatchar a mesma ref, plantar watcher novo.
- Não acumular watchers de runs já superadas (canceladas por re-dispatch): elas
  terminam sozinhas e são ignoradas.

## 5. Integração (o que já foi feito — estado em 2026-12-08 19:15 UTC, pós-revisão)

Branch canônica `lts/2.4.6`, **27 commits locais à frente do remoto, SEM push**
(último commit de código `41dae37`; o commit deste documento vem em seguida).
> **Estado superado (2026-12-08, noite):** o push único foi feito, o gate final passou e o
> release saiu como `v2.4.6`; a branch foi renomeada `lts/2.4.5` → `lts/2.4.6` e todas as
> worktrees de batch foram removidas. O texto abaixo fica como registro da integração;
> o estado final consolidado está em `docs/STATE.md`. Integrados nesta ordem (cherry-pick de commits únicos; verificados
verdes ou "verdes de fato" no Actions):

`T5 a8f7366` → `P1 4c2c9ec+fe8bcb6` → `C3 2f8ec86` → `P6 98fa532` →
`T4 1ef5785+e17f82d` → `F5 9ed0a65` → `P2 8c81037` → `F7 7d029c6` →
`C1 cfe622b+16576c9+ba2e86f` → `C4 3660db8+683a32d` → `P4 7476d00` → `F4 7a5e6c3` →
`T1 f02d39f` → `F8 4a9be9f` → `P5 91515d4` → `C5 d58adc6+78da2ef` → correções da
revisão (`8ae6b55` gate do teste de account models, `41dae37` provider canônico
nos testes do C5).

Conflitos resolvidos (padrão: o lado que subsome a semântica vence):

- **P4 × P2** (`prompt.rs`/`compaction.rs`/`runner.rs`): mantidas a assinatura com
  `api` e o orçamento base A/V 60 MiB/4→30 MiB/2 do P2 **e** o `bound()` generalizado
  + limites aprendidos (`MediaLimit.Bounds`) do P4 — exatamente a forma do upstream
  (`model-request.ts:359 boundMedia(messages, overrides?)`).
- **F4 × fundação** (`artifact.rs` + testes): tomado o table-store do F4 por inteiro
  (`Visibility` tipada, `inline_files`, `source` live/snapshot real); removido o parse
  duplicado de audiences que a fundação tinha deixado.

Todos os batches planejados estão integrados; nenhum workflow novo foi disparado
depois do freeze (ver §7). Verdes: fundação (`48119532621`), P4 (`48119504107`),
C4 (`48119565445`), F4 (`48119707387`), C1 (`48120590082`), T1 (`48120811643`),
P5 (`48120914893`), T5 e P1 (gerações anteriores). As runs F8 (`48120617482`) e
C5 (`48123431757`) falharam por expectativa de teste, não por código; ambas foram
corrigidas na revisão ponta a ponta (evidência em `docs/UPGRADE-2.4.6.md`,
"Estado operacional").

## 6. Sequência de handoff (ordem obrigatória)

> **Concluída em 2026-12-08:** revisão DeepSeek, push único, gate final e release `v2.4.6`
> feitos; branch renomeada p/ `lts/2.4.6`. Esta seção fica como registro do processo —
> num próximo catch-up, o passo 4 (push único pós-revisão) continua valendo como regra.

1. **Freeze de dispatch (vale já):** nenhum `gh workflow run` novo até o passo 3.
2. **Colher as runs atuais:** quando os watchers de F8/T1/P5/C5 voltarem, registrar
   o veredito de cada uma (verde × só-ruído-da-fundação × erro próprio) no
   `docs/UPGRADE-2.4.6.md`. Corrigir erro próprio **só por edição de código**
   (parse-check + checkpoint leve quando o crate permitir), sem re-dispatchar.
3. **Revisão ponta a ponta (DeepSeek) — CONCLUÍDA em 2026-12-08** (correções
   `8ae6b55`/`41dae37` e provas registradas em `docs/UPGRADE-2.4.6.md`). O prompt
   vivo é `docs/prompts/deepseek-reviewer.md`. Escopo: revisar o HEAD integrado
   (a branch canônica vigente, hoje `lts/2.5.1`) + os erros colhidos das runs; corrigir o
   que for erro de código; rodar checkpoints leves; **não** implementar batches
   novos; **não** disparar workflow; commitar as correções na branch canônica local.
4. **Push único:** o orquestrador (ou o dono) faz `git push origin lts/2.4.6` uma
   vez, com o conjunto corrigido.
5. **Nova sessão orquestradora:** usar `docs/prompts/next-orchestrator.md`. Ela lê
   este documento, o estado dos watchers (se restar algum) e retoma os dispatches
   com a pirâmide do §2.
6. **Integração final + prova:** `test-rodin` na `lts/2.4.6` integrada (pública,
   pós-push) como gate; smoke em sandbox (serve, sessão CRUD) com o binário da
   release — medindo RAM/startup antes de afirmar ganho.

## 7. O que NÃO fazer (erros já pagos)

- Compilar `oc-core` (ou a workspace) localmente "só pra ver se passa".
- Dois `cargo` ao mesmo tempo, ou subagente compilando.
- Compartilhar `CARGO_TARGET_DIR` entre worktrees (artefatos se sobrescrevem em
  silêncio e geram falso-verde/falso-vermelho).
- Disparar workflow por batch quando um checkpoint leve de 10–20 s já responde.
- Corrigir expectativa de teste sem provar no código/diff upstream que a
  expectativa é que está errada (o juiz é o comportamento upstream, não o verde).
- Big-bang: integrar tudo no fim sem checkpoints intermediários.
- Push contínuo da `lts/2.4.6` durante a integração local — push é um evento só,
  no passo 4 do §6.

## 8. Prompts de handoff

- `docs/prompts/deepseek-reviewer.md` — sessão DeepSeek V4 Flash (OpenCode Go):
  revisão completa + correções dos erros colhidos, checkpoints leves, sem batches
  novos, sem workflows.
- `docs/prompts/next-orchestrator.md` — próximo agente principal: retomar o loop
  (watchers → diagnóstico → correção → dispatch com pirâmide) no próximo ciclo de
  catch-up (o ciclo 2.4.6 terminou na tag `v2.4.6`, branch `lts/2.4.6`).

## 9. Referências

- `docs/HOST.md` — desenho do produto (binário como host do dispositivo) e gaps conhecidos.
- `AGENTS.md` — modelo de subagentes, regras térmicas duras, superfícies intocáveis.
- `docs/UPGRADE-2.5.1.md` — plano e estado do ciclo vigente (2.5.1).
- `docs/UPGRADE-2.4.6.md` — ciclo anterior (plano F/T/P/C, batches, deferrals — C7 já integrado em 2026-12-10).
- `docs/UPSTREAM.md` — matriz de compatibilidade `opencode` e política do fork.
- `~/.local/bin/watch-rodin-run` — sondador de runs (não versionado; vive no device).
- Upstream 2.5.1: `anomalyco/opencode` tag `v2.5.1` = `d98c6c1` (WebUI pinada em
  `d98c6c1` desde o T3); checkout de referência em `~/.cache/tmp/opencode/up-2.5.1`
  (blob sob demanda) e diffs em `~/.cache/tmp/opencode`.
