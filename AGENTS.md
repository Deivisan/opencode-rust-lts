# AGENTS.md — OpenCode Rodin (opencode-rust-lts)

Fork LTS do ocd (opencode v2 em Rust) mantido por Deivisan para o POCO X7 Pro (`rodin`).
O binário é o `OpenCode-Rodin` do device (TUI + `serve` + ACP). Leia também
`docs/PORTING.md`, `docs/UPGRADE-2.4.6.md` (plano do port atual) e `docs/UPSTREAM.md`.

## Modelo dos subagentes (regra dura)

- **Todos os subagentes usam `opencode/muse-ember-1.1-free`** (Muse Ember 1.1 Free, via OpenCode Zen).
  Ao disparar qualquer subagente, passe esse modelo **explicitamente**.
- `opencode/tinsel-alpha-free` está **depreciado**: matou 3 sessões de subagente em 2026-12-08.
  Nunca usar. O config global do usuário (`~/.config/opencode/opencode.json`) já foi migrado
  (model, small_model e agent `deivicel`); backup em `opencode.json.bak-pre-muse-ember-2026-12-08`.
- Agent principal desta sessão também roda `muse-ember-1.1-free`.

## Regras operacionais (aprendidas com um incidente térmico)

- **Subagentes só revisam e escrevem código.** Proibido rodar `cargo`/`rustc`/build/test local —
  compilações paralelas no aparelho levaram os núcleos a 93 °C. Permitido: ler/editar na worktree
  designada, grep, `git diff`, `rustfmt --check` em arquivo único.
- **Builds e testes rodam no GitHub Actions** (`test-rodin.yml` por ref, `release-rodin.yml` por tag),
  disparados pelo agente principal. Paralelismo é no Actions, nunca local.
- O agente principal integra e commita; subagentes **nunca commitam**.
- **Uma worktree por batch** com `target/` próprio — nunca compartilhar `CARGO_TARGET_DIR` entre
  worktrees (artefatos se sobrescrevem silenciosamente). Empilhar a base quando houver dependência
  (ex.: C5 sobre F7, P5 sobre F8).
- Compilação local do agente principal só em rajada curta de 1 crate, parando se o aparelho esquentar.

## Repo e produto

- **Branch única: `lts/2.4.5`** (a “2.4.5 rodin”; o pin sobe pra 2.4.6 na LTS atual). Nada de branches
  paralelas permanentes — temporária de batch é mergeada e apagada no ciclo.
- Escopo do produto: **CLI/TUI no terminal + `serve` + ACP** (backend do OpenBot e de outros agentes).
  Desktop e o `cli-rs` experimental da Anomaly ficam fora (o `cli-rs` é só consulta; binário deles
  disponível no device como `opencode3`).
- Design Rodin mantido: banner “OpenCode Rodin”, linhas de thinking estilo upstream, glyph `×` nas
  abas, allocator `mimalloc`, build Arch-glibc + `-C target-cpu=cortex-a725` só no job rodin.
- **Superfícies `opencode` nunca mudam** (matriz em `docs/UPSTREAM.md`): pastas de dados/config,
  `opencode.json`, banco `opencode.db`, `OPENCODE_*`, headers `x-opencode-*`, ids de plugin.
  Mudanças de compatibilidade são só aditivas.
- Desempenho é o motivo do fork: meça PSS/startup no device antes de afirmar ganho.
  `docs/LTS-RODIN.md` guarda hardware, torneio de allocator e resultados medidos.
