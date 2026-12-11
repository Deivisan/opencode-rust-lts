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

- **Uma branch só: `lts/2.5.1`** — a “2.5.1 rodin” (renomeada de `lts/2.4.6` quando o binário
  virou 2.5.1; antes `lts/2.4.5`). Todo trabalho entra como commits atômicos nela;
  branch temporária de experimento, se um dia existir, é mergeada e apagada no mesmo ciclo.
- Pins atuais (2026-12-11): pin de trabalho **v2.5.1** (`d98c6c1`, release v2.5.1 de 09/dez,
  204 commits além da 2.4.6) — port integrado na branch canônica; release rodin
  **v2.5.1-rodin.1** em preparação (tag/dispatch após o gate verde). O binário **instalado
  no device** ainda é `v2.4.6-rodin.2` (`46802a3`) até a instalação do novo — releases rodin
  são nomeadas pela versão do opencode com sufixo `-rodin.N`, não 0.5.x. `main` do ocd
  upstream em `0addc40` (catch-up 2.4.6 completo em 22 commits de 10/dez, **sem release
  novo** — última tag segue `v0.5.5`, 07/dez). Notas do device: [LTS-RODIN.md](LTS-RODIN.md);
  desenho do produto: [HOST.md](HOST.md).

## Via rápida (ocd upstream → esta branch) — histórica, não usar como caminho padrão

> ⚠️ **Mudou em 2026-12-10:** com os dois lados tendo portado a 2.4.6 por conta
> própria, o `merge-tree` desta branch contra `upstream/main` está **sujo
> (96 conflitos medidos)** — merge cego não é mais o caminho. O caminho vigente
> é reconciliação/garimpo seletivo em batches próprios sobre a nossa base
> (ver "Política do fork" abaixo e HOST §8). O procedimento abaixo fica como
> registro do ciclo em que o delta era pequeno, e o `merge-tree` continua útil
> como **diagnóstico** de quanto os dois lados divergiram.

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

Estado em 2026-12-10: a 2.4.6 foi portada **pelos dois lados** — por nós primeiro
(08/dez, via completa) e pelo `sphinxid/ocd` depois (10/dez, 22 commits no `main`,
sem release novo). O delta vivo agora é o mainline **`v2.4.6` → `v2.5.1` (204 commits,
~300 arquivos)**, ainda não portado por ninguém. O próximo ciclo é via completa
sobre esse delta (`docs/UPGRADE-2.5.1.md`), aproveitando seletivamente o que o
`main` do ocd já tiver de novo (garimpo, nunca merge cego — ver política abaixo).
O `packages/cli-rs` segue fora de escopo: preview oficial publicado à mão, não é
o `opencode` de release (no device ele existe só como `opencode3`, referência).

## Política do fork (decisão do dono, 2026-12-10)

Este é um **fork proprietário, de uso próprio** — o produto é o binário como
HOST do POCO X7 Pro ([HOST.md](HOST.md)), não uma contribuição ao upstream.
Por decisão do dono:

- **Sem PRs nem comunicação com o upstream** sobre o que fazemos aqui. O
  `upstream-pr-draft` (PR #8 no ocd, sem resposta do mantenedor) foi arquivado
  (`archive/upstream-pr-draft`) e o assunto, encerrado.
- **Duas fontes, papéis distintos:** `anomalyco/opencode` é a fonte de
  correção (versões e paridade); `sphinxid/ocd` é fonte de peças — o trabalho
  dele entra aqui por **garimpo seletivo em batches próprios adaptados**
  (com gates rodin), nunca por merge de ports paralelos da mesma versão.
- **Até a Anomaly consolidar o Rust dela**, este fork é o produto Rust do
  device (o `cli-rs` é preview, não release). Nosso pulo é manter o fork
  sempre na versão vigente do mainline, com o tuning do aparelho.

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
