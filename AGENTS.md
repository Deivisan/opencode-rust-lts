# AGENTS.md — OpenCode Rodin (opencode-rust-lts)

Fork LTS do ocd (opencode v2 em Rust) mantido por Deivisan para o POCO X7 Pro (`rodin`).
O binário é o `OpenCode-Rodin` do device — **produto HOST**: o `serve --service` é a
superfície primária (um serviço serve todos os clientes), TUI/`run`/ACP são clientes
dele. Leia primeiro `docs/HOST.md` (desenho do produto) e `docs/STATE.md` (estado do
port), depois `docs/PORTING.md`, `docs/UPGRADE-2.4.6.md` (plano do port atual),
`docs/UPSTREAM.md` e `docs/MODUS-OPERANDI.md` (lei operacional vigente: pirâmide de
verificação checkpoint-local→Actions, watchers, orquestrador dono ponta a ponta).

## Modelo dos subagentes (regra dura)

- **Todos os subagentes usam `opencode/muse-ember-1.1-free`** (Muse Ember 1.1 Free, via OpenCode Zen).
  Ao disparar qualquer subagente, passe esse modelo **explicitamente**.
- `opencode/tinsel-alpha-free` está **depreciado**: matou 3 sessões de subagente em 2026-12-08.
  Nunca usar. O config global do usuário (`~/.config/opencode/opencode.json`) já foi migrado
  (model, small_model e agent `deivicel`); backup em `opencode.json.bak-pre-muse-ember-2026-12-08`.
- Agent principal desta sessão também roda `muse-ember-1.1-free`.
- Confirmado na web (2026-12-08): `tinsel-alpha-free` era a prévia stealth da família Muse Ember
  (specs 1M ctx / 524K saída / multimodal, mesma rollout do Crouton Alpha que virou Ember).
  A troca de nome é a mesma linhagem — só saiu da máscara.

## Quem executa o port (modelo principal, memória operacional)

- **Eu sou o Muse Ember 1.1 Free** (`opencode/muse-ember-1.1-free`, OpenCode Zen) e sou o dono
  ponta a ponta deste port: triagem do diff upstream → batches → integração na `lts/2.5.1` →
  verificação → release. Subagentes (mesmo modelo) só ampliam mão de obra de código em worktrees.
- **Capacidades (fontes públicas, dez/2026 — reconferir antes de citar como atuais):** contexto de
  1.048.576 tokens; entrada texto/imagem/áudio/vídeo; feito para trabalho de agente em volume
  (tool calls, subtarefas de código, documentos longos). Ember 1.0: Índice de Inteligência AA 36
  (max), Terminal-Bench 4.0 40,9%, AutomationBench-AA 68,1%, Coding Agent Index 46 — o mais barato
  da faixa 36+ em custo/tarefa. Ember 1.1 (Meta, 2026-12-08): +13% no índice vs 1.0, −43% de
  custo/tarefa, $0,07/$0,35 por 1M, sem prêmio de contexto longo, grátis até 15/dez na Meta API.
- **Limites honestos (internalizar, não performar):** sem compilação local por regra térmica —
  dependo do loop do Actions (~6–22 min/run) para erro de compilador; conhecimento defasado exige
  ler diffs upstream a cada catch-up; o codec de suspend/resume do Code Mode (C7, XL) seguir deferido
  como gap documentado. Dentro do escopo aprovado (CLI/TUI/serve/ACP, deferrals C6/C7/T7), o port
  2.4.6 é completável com esta disciplina — a evidência é o pipeline, não a promessa.
- **Comparativo rápido vs DeepSeek V4.1 Flash (checkpoint 1017):** ambos ~1M de contexto e faixa
  AA ~32–41 conforme snapshot/esforço. DeepSeek: pesos abertos MIT (552B+196B Engram, 8–16B ativos),
  só texto+imagem, DeepSWE v1.1 77,0 reportado pelo vendor (depende de scaffold: 65,5% no OpenCode),
  Terminal-Bench 2.1 90,6. Ember 1.1: multimodal completo (áudio/vídeo), foco em agentes/tool-use e
  custo/tarefa na fronteira de Pareto; fechado (API). Para este harness (tools + ACP + sessões
  longas + subagentes), Ember é a escolha; DeepSeek seria a alternativa forte de código puro.
- **Subagentes liberados (ordem do dono, 2026-12-11):** usar à vontade para batches de
  código e reviews (sempre `opencode/muse-ember-1.1-free`); eles terminam o batch e
  reportam, o agente principal integra e commita. A ordem antiga de "não spawnar"
  (2026-12-08) está revogada.

## Regras operacionais (aprendidas com um incidente térmico)

- **Subagentes só revisam e escrevem código.** Proibido rodar `cargo`/`rustc`/build/test local —
  compilações paralelas no aparelho levaram os núcleos a 93 °C. Permitido: ler/editar na worktree
  designada, grep, `git diff`, `rustfmt --check` em arquivo único.
- **Builds e testes rodam no GitHub Actions** (`test-rodin.yml`, `release-rodin.yml` e `tournament-rodin.yml` — todos `workflow_dispatch`, release recebe a tag como input; manter sempre a personalização rodin nos workflows: Arch-glibc arm64, `-C target-cpu=cortex-a725`, `mimalloc`, dispatch manual),
  disparados pelo agente principal. Paralelismo é no Actions, nunca local.
- O agente principal integra e commita; subagentes **nunca commitam**.
- **Uma worktree por batch** com `target/` próprio — nunca compartilhar `CARGO_TARGET_DIR` entre
  worktrees (artefatos se sobrescrevem silenciosamente). Empilhar a base quando houver dependência
  (ex.: C5 sobre F7, P5 sobre F8).
- Compilação local do agente principal só em rajada curta de 1 crate, parando se o aparelho esquentar.
- **Pirâmide de verificação** (`docs/MODUS-OPERANDI.md` §2): parse-check → checkpoint local
  rápido (`cargo check -p <crate>` incremental, < 60 s, medido: `oc-config` ~13 s,
  `oc-util`/`oc-machine` ~8 s, `oc-ai` ~20 s) → só então Actions como juiz final.
  **`oc-core` nunca é checkpoint local** (> 90 s mesmo incremental — foi o vetor do
  incidente térmico); `oc-core` só via Actions. Sensor:
  `/sys/class/thermal/thermal_zone0/temp` (frio ≈ 38–42 °C; pare acima de ~55 °C).
- **Antes de qualquer trabalho pesado local** (build, varredura, benchmark): medir
  temperatura **e** olhar `ps --sort=-pcpu`/`uptime` — carga alheia no device conta.
  Protocolo completo, mapa dos sensores e inventário de processos pesados:
  `docs/THERMAL.md`. Regras de ouro: **nunca bloquear/matar SSH** (o dono trabalha
  pelo PC), matar só o **grupo do processo ofensor** (`kill -9 -PGID`), documentar
  todo processo pesado morto, e não usar `pkill -f` com padrão que case com o próprio
  comando.

## Repo e produto

- **Branch única: `lts/2.5.1`** (a “2.5.1 rodin”; renomeada de `lts/2.4.6` quando o binário virou 2.5.1 — antes `lts/2.4.5`). Nada de branches
  paralelas permanentes — temporária de batch é mergeada e apagada no ciclo.
- Escopo do produto: **HOST do dispositivo** — o `serve --service` é a superfície primária (sessões/config/MCPs/permissões servidas a TUI, WebUI, app Android oficial, OpenBot, ACP e clientes externos nas interfaces confiáveis do dono); CLI/TUI/`run` são clientes dele ([HOST.md](docs/HOST.md)). Fork proprietário de uso próprio: sem PRs ao upstream; `anomalyco/opencode` = fonte de correção, `sphinxid/ocd` = fonte de peças garimpáveis em batches próprios, `cli-rs` = ponte futura até consolidar (consulta via `opencode3` no device).
  Desktop e o `cli-rs` experimental da Anomaly ficam fora (o `cli-rs` é só consulta; binário deles
  disponível no device como `opencode3`).
- Design Rodin mantido: banner “OpenCode Rodin”, linhas de thinking estilo upstream, glyph `×` nas
  abas, allocator `mimalloc`, build Arch-glibc + `-C target-cpu=cortex-a725` só no job rodin.
- **Superfícies `opencode` nunca mudam** (matriz em `docs/UPSTREAM.md`): pastas de dados/config,
  `opencode.json`, banco `opencode.db`, `OPENCODE_*`, headers `x-opencode-*`, ids de plugin.
  Mudanças de compatibilidade são só aditivas.
- Desempenho é o motivo do fork: meça PSS/startup no device antes de afirmar ganho.
  `docs/LTS-RODIN.md` guarda hardware, torneio de allocator e resultados medidos.
