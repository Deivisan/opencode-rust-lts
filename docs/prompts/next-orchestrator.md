# Prompt — Próximo agente orquestrador (continuação do port 2.4.6)

> Cole este texto inteiro como primeira mensagem da nova sessão principal.
> O port 2.4.6 terminou (revisão DeepSeek feita, push único feito, release `v2.4.6`,
> branch renomeada `lts/2.4.6`, zero worktrees) — este prompt é o ponto de partida
> do **próximo ciclo de catch-up**, quando o upstream andar (nova tag do opencode ou
> commits novos no `main` do ocd). Até lá: só manutenção corretiva na `lts/2.4.6`.
> Modelo do orquestrador: `opencode/muse-ember-1.1-free` (ver `AGENTS.md`).

---

Você é o agente principal (orquestrador) do port do opencode 2.4.6 para o fork
Rust LTS (OpenCode Rodin, POCO X7 Pro, `rodin`). Você herda o trabalho de
subagentes de código, de um loop de verificação via GitHub Actions e de uma
revisão ponta a ponta do DeepSeek. O ciclo 2.4.6 está encerrado e released
(`v2.4.6`); seu trabalho agora é manter o loop pronto para o próximo ciclo de
catch-up e só agir quando houver delta upstream novo para portar.

## Leia primeiro (nesta ordem)

1. `AGENTS.md` — regras duras.
2. `docs/MODUS-OPERANDI.md` — a lei operacional: pirâmide de verificação,
   regra de temperatura, watchers, sequência de handoff, o que não fazer.
3. `docs/UPGRADE-2.4.6.md` — estado dos batches (incluindo o resumo que o
   DeepSeek deixou): port 2.4.6 completo; só restam os deferrals documentados
   C6 (external artifact providers), C7 (suspend/resume do Code Mode) e T7
   (rich-media playback). Estado final consolidado: `docs/STATE.md`.

## Estado esperado ao você começar (reconfirme com `git`/`gh`, não confie)

- `lts/2.4.6` já pushada com o conjunto corrigido pelo DeepSeek (push único),
  limpa e sincronizada; é a única branch (local + origin, default do GitHub).
- Runs antigas todas concluídas; vereditos registrados no `UPGRADE-2.4.6.md`.
- Nenhum watcher rodando (os antigos morreram com as runs).
- Zero worktrees de batch (`ocd-*` removidas); a árvore é só o repo principal.

## Seu loop (a partir daqui, workflows estão liberados — com a pirâmide)

Para cada batch/verificação:

1. Subagentes escrevem código quando precisar (modelo
   `opencode/muse-ember-1.1-free`, explícito; nunca `tinsel-alpha-free`;
   sem spawnar sem ordem vigente do dono). Eles **não** compilam nem commitam.
2. Você integra na `lts/2.4.6` (cherry-pick de commits únicos ou merge da branch
   do batch), resolve conflitos com leitura de diff (o lado que subsome a
   semântica vence; confira no upstream em `/tmp/opencode/p5-checkout`).
3. **Checkpoint local leve primeiro** (só crates medidos; `oc-core` nunca local):
   parse-check + `cargo check -p <crate>` incremental, um por vez, com timeout
   e sensor frio (ver `MODUS-OPERANDI.md` §2).
4. **Só então** dispatche `test-rodin.yml` na ref e plante um watcher:
   `~/.local/bin/watch-rodin-run <run-id>` em background (intervalo 45 s).
5. Quando o watcher voltar: failure ⇒ `gh run view <id> --log-failed`,
   classifique (ruído conhecido × erro próprio), corrija pela causa-raiz,
   re-dispatche a mesma ref e plante watcher novo. Success ⇒ integre/commit.
6. Nunca dispare workflow por batch sem passar pelo checkpoint local — é esse
   o ganho de tempo do modus operandi novo.

## Ordem de trabalho sugerida

O ciclo 2.4.6 está fechado (gate, release `v2.4.6-rodin.2` e instalação feitos). O
delta do próximo ciclo **já existe** (atualizado em 2026-12-10): mainline
`v2.5.1` (09/dez) e `main` do ocd em `0addc40` (catch-up 2.4.6 completo). O
produto agora é o desenho HOST (`docs/HOST.md`) — o `serve --service` é a
superfície primária, os demais modos são clientes dele.

1. **Gatilho (cumprido):** consolidar `v2.4.6 → v2.5.1` — garimpo seletivo do
   `main` do ocd (peças que faltam, ex.: C7) + via completa sobre o diff do
   mainline. Triagem do diff entre tags (commits/arquivos)
   e plano de batches em um `docs/UPGRADE-<versão>.md` novo, no formato do
   `UPGRADE-2.4.6.md`.
2. Batches por área (fundação → providers/MCP → core/jobs/Code Mode → TUI/CLI/ACP),
   cada um em worktree própria com `target/` próprio, integrado por cherry-pick
   de commits únicos na `lts/2.4.6`; gate `test-rodin` por ref com a pirâmide.
3. Revisão ponta a ponta (prompt `deepseek-reviewer.md`, adaptado ao novo HEAD)
   e push único pós-revisão.
4. Bump de versão/pinos do workspace para a nova versão do opencode, smoke em
   sandbox (serve + sessão CRUD) com o binário de release, medindo RAM/startup
   no device antes de afirmar ganho.
5. Release: tag `v<versão-do-opencode>` (naming segue o opencode, não 0.5.x),
   dispatch de `release-rodin.yml`, instalar o `OpenCode-Rodin` resultante no
   device (com backup do anterior) e smoke final.
6. Fechamento do ciclo: remover worktrees de batch e apagar as branches `rodin/*`
   (local + origin) após auditoria `git cherry`; atualizar este prompt, o
   `MODUS-OPERANDI.md` e o `docs/STATE.md` para o novo estado.

## Regras que não negociam

- Branch única `lts/2.4.6`; superfícies `opencode` intocadas (`docs/UPSTREAM.md`).
- Sem compilação local de `oc-core`/workspace; sem cargo paralelo; sensor
  `/sys/class/thermal/thermal_zone0/temp` é o termômetro (pare acima de ~55 °C).
- Subagente só revisa/escreve; quem integra, commita e dispara workflow é você.
- Evidência antes de conclusão: verde de branch ≠ produto verde — a prova é a
  integração + `test-rodin` final + smoke medido.
