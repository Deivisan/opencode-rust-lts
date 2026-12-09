# Upstream e identidade — como este repo vive

Este repositório (`Deivisan/opencode-rust-lts`) é o **OpenCode do POCO X7 Pro (`rodin`)**:
o fork LTS, de mantenedor único, do [ocd](https://github.com/sphinxid/ocd) (opencode v2 em Rust),
buildado pelo GitHub Actions como `OpenCode-Rodin` e usado no device como o `opencode` diário
(TUI + service em `~/.local/bin/OpenCode-Rodin`, symlink `opencode -> OpenCode-Rodin`).

## Remotes e branch única

| Remote | Repo | Uso |
|---|---|---|
| `origin` | `Deivisan/opencode-rust-lts` | push; branch default |
| `upstream` | `sphinxid/ocd` | fetch only — é daqui que vêm os ports Rust prontos |
| (API) | `anomalyco/opencode` | referência mainline: tags `v2.x` e a branch `2.0`, consultadas via API/clone separado, nunca mergeadas |

- **Uma branch só: `lts/2.4.6`** — a “2.4.6 rodin” (renomeada de `lts/2.4.5` quando o binário virou 2.4.6). Todo trabalho entra como commits atômicos nela;
  branch temporária de experimento, se um dia existir, é mergeada e apagada no mesmo ciclo.
- Pins atuais (2026-12-08): opencode **2.4.6** (`v2.4.6`, `9f37636`), rodin **v2.4.6** (releases rodin nomeadas pela versão do opencode, não 0.5.x);
  `main` do ocd upstream segue em 2.4.5 (`dbe2549`). Notas do device: [LTS-RODIN.md](LTS-RODIN.md).

## Via rápida (ocd upstream → esta branch)

É o caminho padrão e é rápido porque o delta Rodin sobre o ocd é pequeno
(mimalloc, workflow Arch/cortex-a725, banner/thinking de UI, `OpenCode-Rodin` como nome do asset):

```sh
git fetch upstream
git merge-tree --write-tree --name-only lts/2.4.6 upstream/main   # dry-run: tem que sair limpo
git checkout lts/2.4.6
git merge --no-ff upstream/main -m "Merge sphinxid/ocd main into lts/2.4.6 (rodin)"
cargo test -p oc-tui --locked                                     # suíte da UI (674 testes)
# + testes dos crates tocados pelo merge, ex.: cargo test -p oc-ai --locked --test google_adc
git push origin lts/2.4.6
```

Verificado em 2026-12-08: dry-run limpo, merge dos 2 commits pós-v0.5.5 aplicado sem conflito,
`google_adc` 12/12 e `oc-tui` 674/674. Depois do push, o binário novo sai pelo workflow
`release-rodin.yml` (dispatch manual, Arch Linux ARM, ~16 min) e é instalado em
`~/.local/bin/OpenCode-Rodin` com backup dos `.bak` anteriores.

## Via completa (mainline opencode → port Rust)

Quando o ocd atrasa em relação ao `anomalyco/opencode`, o catch-up é o processo dos
`docs/UPGRADE-*.md`: triagem do diff entre tags (commits via `gh api repos/anomalyco/opencode/compare/<a>...<b>`),
clone read-only do upstream fora do repo (`/tmp/opencode/src/opencode`), port em batches por área
(fundação/APIs, storage, providers, MCP, TUI/CLI, Code Mode…), regras em [PORTING.md](PORTING.md),
comparação lado a lado via `scripts/parity.py`.

Estado em 2026-12-08: **`v2.4.6` já existe no mainline — 186 commits e 300 arquivos além da
`v2.4.5`** (inclui trabalho de `packages/cli-rs`, que os catch-ups anteriores deixaram fora de escopo).
Decisão pendente: esperar o release do ocd que a porte (via rápida) ou portar itens selecionados
nós mesmos (via completa, começando por um `docs/UPGRADE-2.4.6.md`).

## Branding: o que sai, o que fica

O objetivo é tirar o nome `ocd` da frente sem quebrar nada que o device, o app Android oficial
ou o upstream chamam pelo nome antigo.

**Fica `opencode` para sempre (superfícies de compatibilidade — mudar quebra tudo):**
pastas de dados/config (`~/.local/share|config/opencode`), `opencode.json`, banco
`opencode.db`, variáveis `OPENCODE_*`, headers `x-opencode-*`, ids de plugin
(`opencode.tool.…`), protocolo HTTP/SSE/ACP e o nome do symlink `~/.local/bin/opencode`.

**Já é Rodin:** nome do asset/binário (`OpenCode-Rodin`), banner “OpenCode Rodin” na TUI,
este README, [LTS-RODIN.md](LTS-RODIN.md), workflows `release-rodin`/`test-rodin`,
allocator `mimalloc` e `-C target-cpu=cortex-a725` só no job rodin.

**Fases seguintes para apagar o `ocd` (uma por batch, testando cada uma):**

1. **Versão e upgrade**: `--version` passar a `OpenCode-Rodin v<…>` e o `upgrade`
   apontar para os releases deste fork (`crates/ocd/src/release.rs` hoje baixa do
   `sphinxid/ocd`); `scripts/install.sh` idem.
2. **Binário**: `[[bin]] name = "opencode-rodin"` em `crates/ocd/Cargo.toml`
   (`cargo build --release -p ocd` continua funcionando; muda só o artefato em `target/release/`).
   Mexe em golden tests de CLI/completions — rodar a suíte inteira do crate.
3. **Logo**: “opencode-d” → marca Rodin nos breakpoints da TUI (`view_helpers`), com captura comparada.
4. **Crate**: renomear `crates/ocd` é cosmético e quebra paths em CI/docs por todo lado — por último,
   se um dia valer a pena.

## Foco permanente

- **Memória em background**: allocator vencedor já está no binário; pendências registradas em
  [LTS-RODIN.md](LTS-RODIN.md) (A/B genérico vs rodin, PSS com MCPs reais, órfão do node do GitHub no SIGTERM).
- **Velocidade**: startup do server, `run` e o caminho quente da TUI, medidos no device, nunca presumidos.
- **Actions como fábrica**: build Arch glibc + testes ARM; releases do fork são a fonte do `upgrade` (fase 1 acima).
- **Coisas minhas neste repo**: binários e esquemas úteis ao device (MCP remoto, plugins nativos,
  configs) entram como arquivos/commits nossos, separados do delta de port, pra não encarecer o próximo merge upstream.
