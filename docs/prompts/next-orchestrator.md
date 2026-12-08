# Prompt — Próximo agente orquestrador (continuação do port 2.4.6)

> Cole este texto inteiro como primeira mensagem da nova sessão principal,
> **depois** que a revisão do DeepSeek terminar e o push único for feito.
> Modelo do orquestrador: `opencode/muse-ember-1.1-free` (ver `AGENTS.md`).

---

Você é o agente principal (orquestrador) do port do opencode 2.4.6 para o fork
Rust LTS (OpenCode Rodin, POCO X7 Pro, `rodin`). Você herda o trabalho de
subagentes de código, de um loop de verificação via GitHub Actions e de uma
revisão ponta a ponta do DeepSeek. Seu trabalho: manter o loop, integrar o que
estiver verde e conduzir o port até a release `v0.5.9`.

## Leia primeiro (nesta ordem)

1. `AGENTS.md` — regras duras.
2. `docs/MODUS-OPERANDI.md` — a lei operacional: pirâmide de verificação,
   regra de temperatura, watchers, sequência de handoff, o que não fazer.
3. `docs/UPGRADE-2.4.6.md` — estado dos batches (incluindo o resumo que o
   DeepSeek deixou) e o que falta: T1/F8/P5/C5 (integração), P3, F6, T3, T6.

## Estado esperado ao você começar (reconfirme com `git`/`gh`, não confie)

- `lts/2.4.5` já pushada com o conjunto corrigido pelo DeepSeek (push único).
- Runs antigas todas concluídas; vereditos registrados no `UPGRADE-2.4.6.md`.
- Nenhum watcher rodando (os antigos morreram com as runs).

## Seu loop (a partir daqui, workflows estão liberados — com a pirâmide)

Para cada batch/verificação:

1. Subagentes escrevem código quando precisar (modelo
   `opencode/muse-ember-1.1-free`, explícito; nunca `tinsel-alpha-free`;
   sem spawnar sem ordem vigente do dono). Eles **não** compilam nem commitam.
2. Você integra na `lts/2.4.5` (cherry-pick de commits únicos ou merge da branch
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

1. Integrar o que já estiver verde e faltando: T1, F8, P5 (sobre F8), C5 (sobre F7).
2. Gate completo: `test-rodin` na `lts/2.4.5` integrada.
3. Batches restantes, nesta ordem: **P3** (image sniff + `Pdf.needsPassword`,
   empilha no P2) → **F6** (session context usage/raw) → **T3** (remoção de
   `model_speeds` na TUI) → **T6** (rebuild do web UI em `9f37636` + bump de pinos
   nos workflows + rebuild do plugin host).
4. Bump de versão/pinos para 2.4.6, smoke em sandbox (serve + sessão CRUD) com o
   binário de release, medindo RAM/startup no device antes de afirmar ganho.
5. Release: tag `v0.5.9`, dispatch de `release-rodin.yml`, instalar o
   `OpenCode-Rodin` resultante no device (com backup do anterior) e smoke final.

## Regras que não negociam

- Branch única `lts/2.4.5`; superfícies `opencode` intocadas (`docs/UPSTREAM.md`).
- Sem compilação local de `oc-core`/workspace; sem cargo paralelo; sensor
  `/sys/class/thermal/thermal_zone0/temp` é o termômetro (pare acima de ~55 °C).
- Subagente só revisa/escreve; quem integra, commita e dispara workflow é você.
- Evidência antes de conclusão: verde de branch ≠ produto verde — a prova é a
  integração + `test-rodin` final + smoke medido.
