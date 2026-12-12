# Atualizando para o opencode 2.5.1 (port rodin)

Status: **código-completo, aguardando gate e decisões (2026-12-11)** — os batches
abaixo estão integrados na branch canônica **`lts/2.5.1`** (renomeada de `lts/2.4.6`
no fechamento do ciclo); falta o gate verde, o rebuild da WebUI (T3, travado nas
decisões M2/M4) e a release `v2.5.1-rodin.1`. Estado por batch:

- **G1 — FEITO** (`4d344c4`): `assets/openapi.json` recopiado do v2.5.1
  (**212 ops / 612 schemas**; era 207/598), `generated.rs` regenerado
  determinístico (1098 types), `gen.py` com os 2 fixes (`allOf` resolve tipo
  anotado — MCP Apps `SessionID`/`String` em vez de `Value` — e
  `DOUBLE_OPTION` no novo `ConfigPatchAgentsValue`), backend adaptado ao mapa
  `agents`, `env_secret.updated` no `PUBLIC_EVENT_TYPES` (102=102 em ordem),
  5 ops novas respondendo `not_implemented` (F1). Pesquisa em
  `research/openapi-2.5.1.md`.
- **R5 (garimpo 2.4.6 / artifacts) — FEITO** (`b4cc8e4`): comportamentos do
  `f8a1cb8` sobre o nosso store SQL cru — destination pinning (recusa de
  wildcard e adoção quando o provider lê live), permissão `artifact_publish`
  em `<destination>:<visibility>` (policy/reachable-effects), tools aceitando
  `directory` via file access (limites 25 MiB/arquivo, 100 MiB total),
  `console_artifacts` upstream e trait `Host` (`LocalHost`/`PluginHost`/
  `ConsoleHost`). **host.js rebuildado** (`afa546c`): checkout pinado v2.4.6
  (`9f37636`) + `bun install`, bundle com bun 1.4.4 (2,63 MiB, 482 módulos,
  sha256 `484317a3`); os testes de plugin Effect/Promise não pulam mais o guard.

Como foi planejado: triagem somente-leitura (2026-12-10) do compare
`v2.4.6...v2.5.1` em `anomalyco/opencode` — **204 commits** em ~36 h
(08→09/dez), `status: diverged`, `behind_by` 1 (o chore de release). O payload
de arquivos do compare veio truncado em 300 arquivos (inútil para uma lista
completa de arquivos), então este plano se apoia na distribuição de commits
por área/tipo (§3 e Apêndice) e cada batch confere o seu diff no upstream na
hora de executar — nenhum arquivo é afirmado aqui sem essa conferência.
Distribuição por tipo: fix 80 · test 42 · feat 38 · refactor 23 · docs 16 ·
chore 3 · data 1 · release 1. **~101 dos 204 commits não tocam o binário
Rust** (46 de `cli-rs` fora de escopo, 42 test-flakes de harness TS, 16 docs).

## 1. Status e pinos

- **Upstream latest: opencode v2.5.1**, publicada em 09/dez 20:39Z.
- **Nosso binário atual: v2.4.6-rodin.2** (`46802a3`), sobre o pin
  **v2.4.6** (`9f37636`) — o ciclo anterior está fechado e publicado
  (`docs/UPGRADE-2.4.6.md`).
- **Branch canônica única: `lts/2.4.6`** (nome antigo; o conteúdo é o que
  anda — nenhum rename de branch neste ciclo, salvo decisão do dono).
- **Fontes (HOST.md §1):** `anomalyco/opencode` é a **fonte de correção** —
  é contra ela que a paridade 2.5.1 se mede. `sphinxid/ocd` é **fonte de
  peças** garimpáveis em batches próprios, com gates próprios; nada entra
  por osmose.
- Restrições rodin intactas durante todo o port: binário único, `mimalloc`,
  build Arch-glibc/arm64 + `-C target-cpu=cortex-a725` só no job rodin via
  Actions, banner "OpenCode Rodin", linhas de thinking estilo upstream,
  glyph `×` nas abas, superfícies de compatibilidade `opencode` intocadas
  (matriz em `docs/UPSTREAM.md`).

## 2. Contexto do ciclo anterior

- **C7 (Code Mode persistent sessions + psychoscript 0.15) já foi integrado
  em 2026-12-10** (commits `0b0652f` etc. na `lts/2.4.6`). Este plano **não
  o repete** — entra só o delta do 2.5.1 sobre ele.
- O delta é o **psychoscript 0.16** (`b096e68`): entra no batch de Code Mode
  (C0, §4) como **re-gravação de corpus** — mesma disciplina do 0.15 no
  ciclo 2.4.6 (bytes de snapshot são gated por fingerprint por build).
- Seguem deferidos do ciclo anterior, sem reabrir por inércia:
  **C6** (external artifact providers), **rich-media playback** em TUI
  (§5). O `cli-rs` segue fora (consulta via `opencode3` no device).

## 3. Áreas e riscos

Distribuição por área na triagem (detalhe por hash no Apêndice):

| Área | Commits | Destaques | Risco / nota rodin |
|---|---|---|---|
| core | 47 | pool MCP remoto default (`#383873d`); LiteLLM+SSO (`#68347`); identities OIDC (`#68709`/`#7dd7f48`, token no header `#69406`); cluster Google AI Ultra (~8 commits); retry blob-hash (`#9966ca3`); managed config da machine (`#2b6d482`); wire-v3 RTT (`#d390594`); psychoscript 0.16 (`b096e68`) | **Alto e concentrado**: pool-default muda comportamento fora do opt-in (gate de medição, §6); OIDC exige revisão de segurança; Google Ultra portar **só o estado final** do cluster; wire-v3 cai em `oc-machine` **fora se iroh** (deferral mantido, §5) |
| app | 25 | rebuild WebUI; New navigation; MCP Apps UI; Roles; preset | Rebuild é o último passo (T3) — antes, as fundações (config/OpenAPI) precisam existir para o rebuild não degradar em silêncio |
| ai | 21 | Workers AI; Copilot (408/PDF/token); drop temperature; Bedrock sign; transcription/speech entry points; erros tipados; catálogo | Médio: entry points novos de áudio + erros tipados tocam `oc-ai`/`oc-core`; Copilot é lote próprio (P2) |
| codemode | 10 | fetch redirect manual/error; search non-ASCII; execute desc ≤2048; sub-calls interrompidas; repl default local/dev (`b491132`) | **`b491132` NÃO aceitar**: repl segue opt-in como no 2.4.6; default novo em dev/local quebraria a postura do fork. Psychoscript 0.16 = re-gravar corpus (C0) |
| tui | 6 | media viewer key capture; texto de `artifact_publish` | Baixo: espelhos pequenos em `oc-tui` (T1). Playback de mídia segue deferido (§5) |
| server | 4 | paired sessions até a rotação de senha (`#0b5f9c8`) | Segurança de sessão pareada: portar junto ao lote de sessão/instruções (C1), conferindo o ciclo de vida do par |
| client | 3 | revert por posição (twin TS `405dcf2`) | O twin TS vai para `oc-tui` via C1 — o `cli-rs` do mesmo par fica fora, como sempre |
| secrets | **1 commit, 72 arquivos** (`#3f439e4`) | DB `env_secret` + API + evento + redact + injeção em shell + instructions + composer | **Decisão inteira (§6)**: ou porta o commit inteiro (M4) ou defere inteiro. Nada de port parcial — as partes se referenciam (redact protege o que a injeção expõe; evento anuncia o que a API grava) |
| MCP Apps | `1eac5b2` (desktop, 38 arq.) + `e513f4a` (via Code Mode) | Fundação protocol/server/tool separável da UI desktop | Display em TUI sem iframe não existe → **WebUI-only** (§6). Fundação entra em M2; UI desktop fica no rebuild (T3) |
| util | — (hardening) | cross-spawn 7.1.2 | Bump pontual nos sites de spawn; entra na onda de fundação (G1) |

Leitura rodin do conjunto: o grosso do risco não está nos 80 fixes — está em
**quatro decisões** (`#383873d` pool default, `#3f439e4` secrets inteiro,
identities OIDC, MCP Apps display) e em **um cluster** (Google AI Ultra,
~8 commits que se sobrescrevem: portar o estado final, não a história).

## 4. Batches propostos

Ordem de execução: fundação (G) → providers (P) → core/Code Mode (C) →
decisões grandes (M) → TUI/rebuild (T) → bump. Um workflow por vez (§7).

| # | Batch | Área | Esforço |
|---|---|---|---|
| G1 | Assets + codegen OpenAPI: recópia de `assets/openapi.json`, regen de `generated.rs`; ops novas respondem **500 até serem portadas**; bump de hardening cross-spawn 7.1.2 nos sites de spawn | oc-server/assets, oc-util/oc-tools | M |
| G2 | ✅ `b7a693d` (parte independente) — retry da migração blob-hash (`9966ca3`): erro transitório de leitura (`EBUSY/EAGAIN/EMFILE/ENFILE`, Windows sharing) **propaga** e a transação da migration rola back → retry no próximo `Database::open`; `ENOENT/ELOOP/EACCES` etc. seguem dropando com o warn upstream. `is_transient_read_error` + seam `hash_rows_with` p/ teste injetado | oc-storage | S |
| G2b | ⏳ migration `env_secret` (+1 id) **só entra se M4 for aprovado** (§6) — migration órfã sem o resto do commit não é port parcial defensável | oc-storage | S |
| G3 | Config/schema/flags: shapes novas (pool, LiteLLM, identities, secrets se M4) atrás dos gates; **gate do pool-default com medição no device** antes de qualquer default mudar | oc-config/oc-schema | M |
| P1 | ✅ `a57957f` — Workers AI content vazio (`d41bc7a`), Copilot 408 payload-too-large (`8f45ffc`), drop de sampling não suportado (`f40fef5`); Bedrock sign (`892e12f`) **pulado**: nosso Rust já resolve a região uma vez na construção e assina com ela (bug upstream não existe aqui) | oc-ai | S |
| P2 | ✅ `2a3f628` — Copilot: Auto tier variants (`a1464e14`: `/meta` 5s, pool `auto\|auto_discount`, variants=tiers, reroute pós-compaction), PDF só fora do chat (`33478135`), token `COPILOT_GITHUB_TOKEN` (`ec62c170`); 408 já era do P1 | oc-ai/oc-core | M |
| P3 | ✅ `2a3f628` — Google AI Ultra **estado final**: allowance mensal, `plansURL=ai.dev/ultra`/`guideURL=ai.dev/connect`, textos com `/connect`, `google_describe_limit`/`google_duration`; **flag `google_ai_plan` aposentada** (upstream terminou sem ela). Net-zero não portado (terms/banner). **Pulado**: plugin integral `google-ai-plan.ts` (499 linhas, OAuth DPoP) — batch XL próprio, sem twin Rust | oc-ai/oc-core/oc-config | M |
| P4 | ✅ `943711b`+fix de temporários — LiteLLM (`278c16f`): flag + SSO browser completo (`flows/litellm.rs`: discovery `/.well-known/litellm-cli-auth` com validação de origem, registro dinâmico, PKCE loopback, team name, refresh com rotação única, revoke, label), catálogo de deployments (`catalog/litellm.rs`: group/limits/caps/custo/variants, `cacheFormat: anthropic`), runtime por location (`oc-core/src/litellm.rs`: `/v1/model/info`→`/v1/models`, cache por conexão, `needs_auth`, timer 10 min), plugin builtin `opencode.provider.litellm` (106). **Ramo identity adiado → M3** (comentários marcam o encaixe) | oc-ai/oc-core/oc-config | M |
| P5 | ⏭️ **Pulado (library-only)**: `3746faa`/`1e6e8dc` só adicionam entry points de biblioteca sem caller em core/app/cli/tui no v2.5.1 (grep); nosso `modalities.rs` já é TODO explícito "none used by core" — portar criaria surface fantasma de voz | — | — |
| P6 | ✅ `54eea22`+`3328885` — erros tipados: `TimeoutScope`+`AIError::details()` (`2d5e78f`: invalid-output vs provider; timeouts headers/chunk/total/poll), `AnswerCutOff`+`Client::text()` (`b774eac`: output-limit/content-filter com `partial`; sem consumidor interno, como upstream), `JobIncomplete` (`8696908` núcleo; rework de `VideoStatus` **adiado** como batch próprio), refusal→content-filter (`2a8604c`: flag `refused` no lifecycle, streaming OpenAI/Responses). **Pulados**: `491b0b8` (não há validação de outputSchema no dispatch Rust — sem twin) e `680017d` (sem módulos speech/transcription) | oc-ai/oc-core | M |
| P7 | ✅ `4ac8426` — `snapshot.txt` já era byte-idêntico ao v2.5.1; `compiled.json` regenerado (codegen Bun determinístico, 2× mesmo sha): `speeds`/`promotions` no asset (nosso decoder descarta até o batch de código), modelos/custos idênticos. **`crux-alpha` não existe em catálogo** (commit `bed8b00` é normalização server-side; 0 ocorrências no snapshot e no fetch vivo) — não se fabrica dado | oc-ai | S |
| C0 | ✅ `7f7d52a` — fetch redirect manual/error (`527d20d`), search non-ASCII com aproximação documentada (`c139a38`: NFC+combining marks; Han por caractere, sem `icu_segmenter`), execute desc ≤2048 com texto idêntico (`764f507`; variante repl ausente é gap pré-existente), sub-calls interrompidas ≠ erro (`7b47262`, `CallStatus::Interrupted`). **`b491132` (repl default local/dev) NÃO aceitar** — repl segue opt-in | oc-codemode/oc-core | M |
| C0.16 | ✅ `d838ef1`+fix — psychoscript **0.16**: `b096e68` é só bump de versão; a linguagem veio do diff npm 0.15→0.16: `std:` vira módulo de runtime (erro localizado), `Host.getter` lazy/enumerável que **espera** o trabalho na leitura, `cancelCell` atribuído à célula. Fixtures renomeadas a 0.16 (+3 casos `std:`; binárias/limits/function-source idênticas). **Adiado**: sessão/snapshot 0.16 (`trim`, `bindings`, FORMAT 5, string-table) — batch próprio; `repl_0_15_0` corpus segue 0.15 | oc-codemode | M |
| C1 | ✅ `e5b4b93` — **revert por posição** (TUI store/tcache/view/commands; fallback por ID; pending+refetch; 4 testes store + equivalência cache×referência), **paired sessions até rotação de senha** (`0b5f9c8`: cookie Max-Age 400d, `verify_session` só assinatura — rekey revoga; file tickets mantêm expiração) e **instruction delta/rewind/fork** no projector (`78d1c75`: notice com `instructionDelta`, `instruction_state_at(seq)`, rewind com refold mantendo baseline, fork herda estado do pai) | oc-core/oc-tui/oc-server/oc-storage | M |
| M1 | Pool MCP remoto default (`#383873d`) — **só se o gate de G3 aprovar com número medido** (§6) | oc-core/oc-mcp | L |
| M2 | MCP Apps fundação: protocol/server/tool separáveis (`e513f4a` via Code Mode); `ui://` **fora da lista do modelo, obrigatório junto** — recurso de UI nunca vira tool chamável pelo modelo | oc-mcp/oc-server/oc-codemode | L |
| M3 | Identities OIDC (`#68709`/`#7dd7f48`, token no header `#69406`) — **revisão de segurança dedicada** antes de integrar | oc-core/oc-server | L |
| M4 | Secrets (`#3f439e4`, 72 arquivos): DB `env_secret` + API + evento + redact + injeção em shell + instructions + composer — **portar inteiro ou deferir inteiro** (§6) | oc-storage/oc-server/oc-core/oc-tools/oc-tui | XL |
| T1 | ✅ `e96b7b0` — `artifact_publish` mostra destino/visibilidade (PT-BR, `1b864fa`); preview de imagem captura o teclado (`23ae73e`+`8832927` adaptados: não temos MediaViewer fullscreen — leader pré-aberta não completa comando atrás, wheel não rola, `shift+←/→` não pagina, navegar fecha; 6 testes novos) | oc-tui | S |
| T2 | ✅ `e9d797b` — fundação Roles: `Patch.agents` generalizado (Record por agente; `null`=limpar; legado V1 `agent.<id>`/`mode.<id>` editado in-place; poda ao pristine; `small_model` só p/ title) + backend mapeia todas as entradas; flags `model_promotions`/`model_speeds` no registry (promotions ordinária, speeds opt-in-only); preset é client-side no app. **Adiado**: produção de speeds/promoções no catálogo (oc-ai) — chaves já round-trippam | oc-config/oc-backend | M |
| T3 | Rebuild WebUI: pin `9f37636` → **v2.5.1** em `scripts/build-web-ui.sh` + nos 4 workflows — **por último**, depois de G/M/T2, para o app reconstruído não degradar em silêncio contra ops 500 | web (archive) | S |
| V1 | ✅ `cb911a7`+`6de782e` — bump workspace 2.4.6 → **2.5.1** (`Cargo.toml`, goldens cli/e2e/artifacts, README), `Cargo.lock` regenerado (20 crates, `--locked` OK). **Falta o fechamento**: rename `lts/2.4.6`→`lts/2.5.1`, docs de pin (hash upstream `d98c6c1`), tag `v2.5.1-rodin.1` e dispatch do `release-rodin.yml` | workspace/ocd | S |

Notas de ordenação:

- **managed config da machine** (`#2b6d482`) e **wire-v3 RTT** (`#d390594`)
  não ganham batch próprio: entram só na fatia single-machine/`oc-machine`
  que não dependa de iroh (§5); o resto fica deferido com os deferrals.
- Se M4 for deferido, G2 perde a migration `env_secret` e o +1 id — o retry
  blob-hash segue sozinho, sem dependência da decisão.
- Se o gate de G3 reprovar o pool-default, M1 vira deferral documentado e
  o esforço volta para o lote — nenhum default muda sem número.

## 5. Deferrals mantidos

| Item | Postura neste ciclo |
|---|---|
| `cli-rs` (46 commits) | **Fora permanente.** É preview, não o binário de release do upstream; fica como consulta via `opencode3`. O preview `opencode-native` segue monitorado como **ponte futura** (HOST.md §1): se a Anomaly consolidar o Rust dela em release, reavaliamos — até lá, o produto Rust do device é este fork. Twins TS existentes continuam valendo (ex.: `405dcf2` → C1) |
| Machines iroh / peer-links | **Fora**, como nos ciclos 2.4.5/2.4.6. Wire-v3 RTT (`#d390594`) só entra em `oc-machine` se a fatia for single-machine sem iroh; transporte peer-to-peer não se porta |
| C6 — external artifact providers | **Deferido como feature** (Cloudflare/Vercel/S3 e congêneres), igual ao 2.4.6. Única exceção admitida: o retry `bbd424d` **se trivial** — se exigir tocar o resto do C6, defere junto |
| rich_media playback | **Deferido.** Flag continua off em release; o que entra neste ciclo é só o espelho pequeno de T1 (key capture do viewer), sem playback/PiP em ratatui |

## 6. Decisões em aberto (para o dono)

1. **M4 secrets: portar inteiro ou deferir inteiro?** O commit `#3f439e4`
   (72 arquivos) mistura DB `env_secret`, API, evento, redact, injeção em
   shell, instructions e composer. Portar exige XL transversal com revisão
   de segurança; deferir exige só documentar — mas deferir deixa o 2.5.1
   rodin sem a superfície, e qualquer fatia isolada (ex.: só a API) criaria
   um segredo que vaza para instructions/shell sem o redact correspondente.
   Recomendação do plano: decidir antes de G2/G3 começarem, porque os dois
   batches carregam a condicional.
2. **Gate do pool-default (M1): qual número aprova?** O default novo de pool
   MCP remoto (`#383873d`) é exatamente o tipo de mudança que este fork
   existe para medir: PSS/startup e custo de conexões no device antes/depois.
   G3 só fecha com o número medido; sem número, não há M1. Falta o dono
   fixar o critério (teto de regressão aceitável) antes da medição.
3. **MCP Apps display só na WebUI?** A fundação (protocol/server/tool) é
   portável e separável, mas display em TUI sem iframe não tem equivalente
   — a UI do `1eac5b2` (38 arquivos desktop) só existe no rebuild WebUI.
   Proposta: fundação em Rust (M2, com `ui://` fora da lista do modelo),
   display WebUI-only via T3, e a TUI apenas sinalizando que há UI
   disponível no cliente web. Decisão do dono antes de M2.

Decisões já tomadas neste plano (não reabrir sem fato novo): `b491132`
(repl default local/dev) **não** se aceita — repl segue opt-in; cluster
Google AI Ultra porta-se pelo **estado final**; pinos de workflow são
sempre bumpados juntos dos 4 workflows de release + `scripts/build-web-ui.sh`.

## 7. Verificação

Pirâmide vigente (`docs/MODUS-OPERANDI.md` §2), sem exceção nova:

1. **Parse-check** dos arquivos editados (ex.: `rustfmt --check` em arquivo
   único) — subagentes só revisam/escrevem código; nada de cargo local em
   paralelo.
2. **Checkpoint local rápido por crate** (`cargo check -p <crate>`
   incremental, < 60 s, um crate por vez) só para crates leves medidos
   (`oc-config` ~13 s, `oc-util`/`oc-machine` ~8 s, `oc-ai` ~20 s);
   **`oc-core` nunca é checkpoint local** (> 90 s mesmo incremental — foi o
   vetor do incidente térmico) e só anda via Actions. Sensor térmico
   (`thermal_zone0`): parar acima de ~55 °C.
3. **Gate `test-rodin` via `workflow_dispatch` por batch** como juiz final,
   um workflow por vez — `test-rodin`, `release-rodin` e
   `tournament-rodin` são todos manuais, e a personalização rodin é
   mantida sempre (Arch-glibc arm64, `-C target-cpu=cortex-a725`,
   `mimalloc`, dispatch manual). Release só com tag, já no fim do ciclo.
4. **Smoke no device** pós-integração (serve + sessão CRUD + medição de
   PSS/startup) antes de afirmar ganho de qualquer batch — em especial o
   número que fecha o gate de G3/M1.

Uma worktree por batch com `target/` próprio; nunca compartilhar
`CARGO_TARGET_DIR` entre worktrees. O orquestrador integra e commita;
subagentes nunca commitam.

## Apêndice — Triage data

Fonte: triagem somente-leitura de 2026-12-10, compare `v2.4.6...v2.5.1` em
`anomalyco/opencode`. 204 commits em ~36 h (08→09/dez 2026); `status:
diverged`, `behind_by` 1 (chore de release); payload de arquivos truncado
em 300 (inútil para lista completa de arquivos). Por tipo: fix 80 · test 42
· feat 38 · refactor 23 · docs 16 · chore 3 · data 1 · release 1. ~101 dos
204 não tocam o binário Rust (46 `cli-rs` fora de escopo, 42 test-flakes de
harness TS, 16 docs).

Área × commits × crates de destino (classificação da triagem; áreas podem
se sobrepor nos itens transversais — secrets e MCP Apps):

| Área | Commits | Crates / destino |
|---|---|---|
| core | 47 | `oc-core` (principal), `oc-config`/`oc-server`/`oc-machine` conforme o item; psychoscript em `oc-codemode` |
| app | 25 | rebuild WebUI (upstream `packages/app`, sem crate Rust) + fundações em `oc-config`/`oc-server`/`oc-mcp` |
| ai | 21 | `oc-ai` (+ `oc-core` no catálogo/erros) |
| codemode | 10 | `oc-codemode` (+ `oc-core`) |
| tui | 6 | `oc-tui` |
| server | 4 | `oc-server` (+ `oc-core`) |
| client | 3 | `oc-tui` (twin TS) / sessão em `oc-core` |
| secrets | 1 (72 arquivos) | `oc-storage` (DB), `oc-server` (API/evento), `oc-core` (redact/instructions), `oc-tools` (injeção shell), `oc-tui` (composer) |
| MCP Apps | 2 nomeados | `oc-mcp`/`oc-server`/`oc-codemode` (fundação) + rebuild WebUI (display) |
| util | — (hardening) | `oc-util`/`oc-tools` (sites de spawn) |

Commits de risco por hash (os que mudam decisão, default ou superfície):

| Hash | Área | Por que é risco |
|---|---|---|
| `#383873d` | core | pool MCP remoto vira default — muda comportamento fora de opt-in; exige o gate de medição de G3 antes de M1 |
| `#3f439e4` | secrets (72 arquivos) | `env_secret` ponta a ponta (DB+API+evento+redact+shell+instructions+composer); decisão inteiro-ou-nada (§6.1) |
| `#68709`, `#7dd7f48` | core | identities OIDC — superfície de autenticação nova; revisão de segurança dedicada (M3) |
| `#69406` | core | token OIDC trafegando no header — conferir vazamento em log/redact junto de M3 |
| `#68347` | core/ai | LiteLLM+SSO — SSO compartilha fundação com identities; ordenar P4×M3 pelo diff real |
| cluster Google AI Ultra (~8 commits) | core/ai | Commits intermediários se sobrescrevem; portar só o estado final (P3). Hashes não enumerados no resumo da triagem — conferir no diff do batch |
| `#9966ca3` | core/storage | retry blob-hash — entra em G2 independente das decisões grandes |
| `#2b6d482` | core/machine | managed config da machine — só a fatia single-machine é portável neste ciclo |
| `#d390594` | core/machine | wire-v3 RTT — cai em `oc-machine`; **fora se depender de iroh** (§5) |
| `#0b5f9c8` | server | paired sessions até a rotação de senha — ciclo de vida do pareamento (C1) |
| `405dcf2` | client | revert por posição, twin TS → `oc-tui` (C1); o par `cli-rs` fica fora |
| `b096e68` | codemode/core | psychoscript 0.16 — re-gravação de corpus no C0 |
| `b491132` | codemode | repl default local/dev — **NÃO aceitar**; repl segue opt-in (C0) |
| `1eac5b2` | MCP Apps (38 arq., desktop) | UI desktop grande; fundação separável vai para M2, display fica no rebuild WebUI |
| `e513f4a` | MCP Apps via Code Mode | caminho Code Mode da fundação (M2) |
| `bbd424d` | C6 (deferido) | retry de artifact provider — único item C6 admissível, **só se trivial** (§5) |

Sem hash no resumo da triagem (conferir no diff do batch): Workers AI,
Copilot 408/PDF/token, drop temperature, Bedrock sign, transcription/speech
entry points, erros tipados, catálogo `models.dev`, New navigation, Roles,
preset, fetch redirect manual/error, search non-ASCII, execute desc ≤2048,
sub-calls interrompidas, media viewer key capture, cross-spawn 7.1.2.

## Revisões de código (2026-12-11, pós-integração)

Duas revisões read-only (subagentes) sobre os batches recém-integrados. Corrigidos no
commit `9b269c1` (ver o commit para o diff); o que ficou adiado está listado abaixo.

**LiteLLM (P4) — corrigidos:** flag off agora é kill-switch de verdade num HOST vivo
(métodos removidos + runtime fechado: timer/subscription abortados); sem `expect` no
client HTTP (degradação com `FlowError`); `poll` para após recusa definitiva (não
re-posta refresh morto); `baseURL` vazio filtrado; `decodeSignIn` exige os 5 campos
não-vazios; custos negativos/não-finitos rejeitados.
**LiteLLM — adiados (documentados):** primeiro build faz o load síncrono (um proxy
morto segura builds ~1 min); chave de cache OAuth não inclui userID/teamID; discovery
só valida origem (não o path do root prefixado).

**Core (C0.16/C1/T2/R5) — corrigidos:** **CRÍTICO** traversal de escrita no snapshot
(paths de provider/Console normalizados no sink e no refresh; sha do blob URL-safe +
rejeição do listing inteiro) e **ALTO** visibility inválida vira erro de validação nas
tools e na API (nunca fallback silencioso para o default do provider, que pode ser
`public`).
**Core — adiados (documentados):** Getter `Pending`→`block_on` pode deadlockar se o
work depender de jobs (latente; únicos getters reais são `Ready`); boundary de revert
em prompt ainda enfileirado cai no fallback por ID (tcache) e o teste não enfileira de
verdade — corrigir antes de confiar em revert sobre fila; T2 grava model inválido e
reloga com warn+204 (validação de short-ref pendente); `authorize` fail-open na camada
Service (API HTTP publica sem `artifact_publish`; caller é o dono hoje); walk da pasta
sem early-abort e clonagens do bundle (pico de memória em 100 MiB); token paired
equivale à senha até rotação (design #69039 — documentar revogação); lows de
prune/no-op do T2 e adoção por slug.

## 8. Ciclo rodin.2 — decisões autônomas (2026-12-11, delegadas pelo dono)

O dono delegou a escolha ("o que quiser, rodin.2"). As decisões em aberto da §6 foram
fechadas assim, com o plano de execução correspondente:

1. **M4 secrets — DEFERIDO INTEIRO** (documentado). XL transversal (72 arquivos: DB
   `env_secret`, API, evento, redact, injeção em shell, instructions, composer);
   "inteiro ou deferido" sem port parcial. Vai para ciclo dedicado com revisão de
   segurança própria; G2b (migration `env_secret` +1 id) vai junto.
2. **M3 identities — OPÇÃO B** (OIDC sem `CommandEncoded`), em estágios M3.1–M3.5,
   flag `identities` **off por default no release**, com os dois hardenings do
   `research/m3-identities-oidc.md`: `type: "command"` rejeitado com diagnóstico
   nomeado (nunca executa) e `{identity:<id>}` preenchido **só** para a identity
   que o provider/MCP nomeia.
3. **M2 MCP Apps — fundação AGORA; display WebUI-only.** `ui://` fora da lista do
   modelo, tools app-only escondidas do modelo, resultado distribuído em
   `metadata.mcpApp`, rotas experimentais `experimental.mcp.app.{resource,call}`
   servidas pelo HOST com permissão como a do modelo. A UI desktop fica no rebuild
   da WebUI (junto de T3).
4. **M1 pool-default — critério objetivo fixado** (gate de G3): medir no device
   contra o `v2.5.1-rodin.1` (baseline): startup do serviço (5 amostras, mediana) e
   PSS idle após 60 s com os MCPs do dono conectados (5 amostras, mediana).
   Aprova o default novo se `startup ≤ baseline + 5%` **E** `PSS idle ≤ baseline +
   20 MB`; acima disso, pool-default vira opt-in documentado — nenhum default muda
   sem número.
5. **T3 WebUI pin v2.5.1 — ADIADO junto com M4**: o app 2.5.1 exerce ops de
   secrets que o backend (com M4 deferido) não serve; o rebuild degradaria em
   silêncio. O rodin.2 sai com a WebUI 2.4.6, como o rodin.1.

Ordem do ciclo: M3.1→M3.5, M2 (fundação) e M1 (por último, com a medição), cada
batch com parse-check + gate `test-rodin`; um workflow por vez e personalização
rodin sempre.

## 9. Estado do ciclo rodin.2 (2026-12-11, tarde)

- **Gate 22 (`48760202463`, `c564c31`) SUCCESS** — suíte completa verde com M3.1–M3.5,
  M2a/M2b, M1 e os fixes. Gates 20/21 vermelhos foram corrigidos: rota de flags passou
  a reportar `mcp_apps` (`b6d7137`), `trim` de teste do `identity` com `as_ref`
  (`2c8e88f`/`91b6f67`), routing `#69406` removendo `Authorization`/`x-api-key`
  próprios quando a identity nomeia (`292fb77` — bug pego pelos testes), e
  `tokio_util::sync::CancellationToken` (`c564c31`).
- **M3 (identities) completo:** M3.1 schema, M3.2 flow OIDC + sign-in compartilhado
  (`identity:<id>`, 1 conta, `rejected`→needs_auth), M3.3 IdentityService + resolução
  (token fresco por resolve, fill só da nomeada, placeholder AI SDK nunca no fio,
  ramo identity do LiteLLM), M3.4 consumo MCP (`IdentityTokens` injetado, bearer por
  request, sem pool/saved, reconnect por `identity:<id>`), M3.5 TUI (add/rename
  escondidos; sign-out "saiu de <identity> em tudo"). Flag `identities` off no release.
- **M2 (MCP Apps) fundação:** extensão `io.modelcontextprotocol/ui`, `mcp_apps` na
  lista de UI flags, `app_view`/visibility, metadata `mcpApp`, `ui://` fora do modelo,
  rotas `experimental.mcp.app.{resource,call}` com permissão. Display WebUI-only (T3).
- **M1 (pool-default) APROVADO pela medição (§8.4):** o remoto compartilha por default
  (`pool != false`), local segue opt-in. Build de produção na tag temporária
  `v2.5.1-rodin.2-m1test` (`48764257854`, `c564c31`) medido no device contra o
  `v2.5.1-rodin.1` com `scripts/measure-pool-default.sh` (5 amostras, medianas):
  **startup 48 ms vs 48 ms** (limite ≤ +5%) e **PSS idle 411 MB vs 448 MB**
  (limite ≤ +20 MB; ganho de ~37 MB por compartilhar a conexão). Veredito: default
  mantido. Medição complementar observada: o startup mede o retorno do
  `service restart` até a porta responder (~50 ms, ruído de poucos ms), então o PSS
  é o sinal dominante; ambos passaram.
- **M4 secrets e T3 (WebUI 2.5.1) deferidos** para o ciclo do M4 (§8.1/§8.5).

Cuidado ao medir: o script restaura o binário original ao sair e reinicia o serviço;
rodá-lo com o app/cliente aberto derruba a sessão do daemon (o `--version` confirma o
binário ativo antes/depois).

## 10. Revisão de segurança do M3/M2 (2026-12-11, pós-gate 22)

Revisão read-only dedicada (exigida pelo plano para o M3) sobre 14 arquivos + dependências,
contra os critérios §4 do `research/m3-identities-oidc.md`. **Flag `identities` continua off
no release**; o M3 fica atrás dela até os critérios amadurecerem.

**ALTO — corrigidos em `fbc409f`:**
1. **Mídia fazia fallback para a chave própria** com provider que nomeia identity
   (`generate.rs::media_model`): agora **fail-closed** — erro nomeado, nenhuma credencial
   própria vai ao `baseURL` (routing de identity em mídia fica para o M3.6 futuro).
2. **Placeholder AI SDK ia ao fio sem plugin `session.http`** (default): o `HookBridge`
   agora é instalado sempre que o modelo é identity (hook passthrough), então o placeholder
   é strippado e o bearer roteado entra mesmo sem plugin http.
3. **MCP usava fonte de identity stale após `reload_location`**: flip da flag ou rotação de
   issuer/client agora **recria o manager** (e o sign-in compartilhado) no reload, em vez de
   manter o token antigo até `close_location`.

**MÉDIO — corrigidos:** discovery do LiteLLM não duplica mais o bearer (#69406: com header
referenciado não adiciona `Authorization`; sem ele, dropa os auth próprios) e o
`Integrations::resolve` genérico aplica o binding `owns`/`rejected` do sign-in compartilhado
antes de devolver o valor.

**BAIXO — corrigido:** provider com identity não oferece mais os métodos `key`/`env` próprios
(upstream suprime), voltando no próximo build com a flag off.

**Adiados/documentados:** classificação `needs_auth` por substring na fronteira MCP (fail-closed;
tag tipada no futuro), `visibility` não-array tratada como default (paridade upstream),
`app_call` não valida o `inputSchema` localmente (servidor valida; permissão leva os args),
discovery aceita `http://` de issuer configurado (mesmo regime do MCP OAuth; exigir https é
endurecimento futuro), `config.get` expõe `client_secret` a cliente HOST autenticado (risco
aceito §2.2), token `id` opaco sem `exp` é rejeitado (fail-closed), e o método
`identity::headers()` ainda duplica o routing do `resolve.rs` (coberto por testes dos dois lados).

## 11. T3 — WebUI 2.5.1 (2026-12-11)

- **Pin bumpado** de `9f37636` (v2.4.6) para **`d98c6c1` (v2.5.1)** no
  `scripts/build-web-ui.sh` e nos 4 workflows (`release.yml`, `release-glibc2.17.yml`,
  `release-rodin.yml`, `tournament-rodin.yml`), com os docs (`BUILDING`, `MODUS-OPERANDI`).
  O `packageManager` do upstream 2.5.1 é `bun@1.4.4` — o mesmo do workflow.
- **Segurança do rebuild com M4 deferido:** verificado no app 2.5.1 que `env_secrets`
  (tela de secrets) e `mcp_apps` (display) são **gateados pela flag que o servidor
  reporta**; sem as flags (`experimental.flag.get`), as seções ficam ocultas e nenhuma
  op ausente é chamada — sem degradação silenciosa como temida no plano.
- **Validação:** release de teste `v2.5.1-rodin.3-uitest` (`48877032535`) com o job
  `web-ui` SUCCESS (archive 2.5.1) e binário instalado no device; a UI nova é servida
  no HOST (`index-mjZ1NlsZ.js`, 1,12 MB, HTTP 200). Release final `v2.5.1-rodin.3`.

## 12. M3.6 + M4 — 2.5.1 completo (2026-12-11, noite)

**M3.6 — `type: "command"` (CommandEncoded) com os hardenings do research §5:**
- `Identity::Command {name, command}` no schema/normalize (o M3.1 deixou de rejeitar).
- **Gate de origem**: `command` só de config global/overlay pessoal/managed; documento de
  projeto (`.opencode`/repo), `wellknown` remoto e config entregue por integration são
  omitidos com aviso, fail-closed; `oidc` continua de qualquer origem.
- Execução: argv direto (sem shell), `env_clear` + env mínimo, stdout limitado a 1 MiB,
  stderr descartado, timeout 60 s, cache de 5 min process-wide (erro nunca cacheado),
  parse token puro ou JSON `{token, expires_at}`; erros genéricos sem stdout/stderr.
- Command não tem sign-in: `identity_sign_ins` pula; o token chega a provider/MCP/LiteLLM
  pelo `IdentityService` como as demais.

**M4 — env secrets (write-only), port inteiro do `3f439e4`:**
- Tabela `env_secret` (migração `20261209143635_add_env_secret`, schema fresco + migrado
  idênticos), escopos global/project, upsert único por `(scope_key, name)`.
- `EnvSecretService`: list (sem valor), set (write-only, rotação preserva id e aposenta o
  valor anterior), remove, `resolve(project)` (project vence global), `redactor(project)`
  com cache e retired; evento `env_secret.updated` sem valor.
- `Redactor` fiel ao `redact.ts`: variantes (cru/trim/base64/base64url/JSON/URL), MIN 6,
  longest-first, `[REDACTED:<NAME>]`, janela com holdback para paging/streaming.
- Injeção no shell (local; flag on; project>global), scrub central no `registry::run` de
  todas as tools + captura/paging do shell + comando `!` + jobs reattach.
- Tool `request_secret` (permissão, form com metadata `kind:"env-secret"`, already_set/
  set/skipped/cancelled), instructions `core/secrets` (nomes, nunca valores).
- Rotas `experimental.secret.list/set/remove` (403 com a flag off), patch
  `experimental.env_secrets`. **Flag `env_secrets` é opt-in em TODO canal** (inclusive
  local/dev): só `OPENCODE_FLAGS=env_secrets` ou `experimental.env_secrets: true`.
- A WebUI 2.5.1 já tem a UI de secrets (inline bar/dock/settings), gateada pela flag.

## 13. Revisão de segurança do M4/M3.6 (2026-12-12)

Revisão read-only dedicada. **Corrigidos em `8398b40` (+ `4fbb0b5`/`eab98af`):**
- **ALTO**: o `CoreHost` não sobrescrevia `env_secrets`/`env_secret_redactor` (injeção e
  scrub centrais inertes) — overrides implementados; o backend criava um serviço efêmero
  por request (cache/retired se perdiam) — agora usa o `Arc<App.env_secrets>` único.
- **MÉDIO**: capture de automation agora redigida (`result_redacted`); `identity_sign_ins`
  aplica o mesmo gate de origem do `configured` (command de projeto não mexe no sign-in).
- **BAIXOS**: `request_secret` salva `[name]` (não `*`); valor <6 é rejeitado (nunca
  seria scrubbed); variantes hex/base64url-pad/base64-do-trim adicionadas; `max_needle_length`
  em bytes (holdback); erro de validação redigido; cache de command não retém expirados;
  `minimal_command_env` e lock do command corrigidos (gate 28).
- Gate 26/27/28 corrigidos no caminho (`Value::from(String)` no SQL, `#[async_trait]` do
  host, closure/lock do command).

**Adiados/documentados:** resolução da flag `env_secrets` segue o mecanismo geral de flags
do fork (config de projeto pode ligar flags; endurecer a origem é decisão de design —
o gate de origem já vale para `command`); scrub é best-effort contra transformações
(split/reverse escapam); `ToolContent::File` não redige uri/nome (dados, não texto);
`Debug` de estruturas com valor (não há log encontrado); escritas de patch não-atômicas
(mesmo padrão do `load::update`); erros de storage no backend degradam para lista vazia/204
(documentado); injeção só no shell tool (falha segura nos demais caminhos); cache de
command com `expires_at` saturado e descendentes não mortos no timeout (armadilhas
documentadas); canonicalização dos roots do gate M3.6 (hoje lexical, produtores confiáveis).

## 14. rodin.4 — fecho do 2.5.1 (2026-12-12)

- **Release `v2.5.1-rodin.4` (tag `5f1a3ac`) publicado e instalado.** Gate 34
  (`48903521578`) SUCCESS com a suíte completa; release `48906867240` SUCCESS; smoke
  `v2.5.1-rodin.4+5f1a3ac`; serviço na LAN `0.0.0.0:49374`; WebUI 2.5.1; PSS idle
  ~288 MB.
- Gates 26–34: cada falha foi de compilação/teste do M4/M3.6 (crate por crate):
  `Value::from(String)` no SQL, `#[async_trait]` do host, closure/lock/env do command,
  `Arc` no automation, MutexGuard nos testes do backend, `retain`→bool, `format!`
  do redact, contagem de plugins (106) e variantes do redactor. Todas corrigidas.
- **O 2.5.1 está completo no fork**: G1, R5, T1, P1, C0/C0.16, P7, C1, P2/P3, T2, P4,
  G2, G3 (M1 medido), M2 (fundação), M3.1–M3.6, M4, T3, V1. Deferidos conhecidos:
  C6 (external artifact providers), rich_media playback, machines iroh/peer-links,
  cli-rs; e os adiados de segurança do §10/§13.

## 15. Binários PC x86_64 no LTS (2026-12-12)

- A matriz do `release.yml` (disparado no push da tag) publica, além do arm64 do device:
  **`linux-x64`** (genérico, baseline SSE2 — qualquer PC) e, novo neste ciclo,
  **`linux-x64-avx2`** (`-C target-cpu=x86-64-v3`: AVX2/BMI2/FMA para Zen/Haswell+,
  ex. Ryzen 7 5700G). O alvo `windows-x64` foi removido da matriz (não é usado neste fork)
  — era ele que barrava o job `release` inteiro.
- O `release.yml` também builda `darwin-arm64`; o binário do device continua sendo o
  `opencode-rodin-...-linux-arm64` do `release-rodin.yml` (manual, cortex-a725 + mimalloc).
- Assets são anexados ao release da tag (upload com `--clobber`); o SHA256SUMS cobre os
  `ocd-*` (x64, x64-avx2, arm64, darwin) e o `opencode-rodin` é verificado pelo hash
  publicado no release do device.
