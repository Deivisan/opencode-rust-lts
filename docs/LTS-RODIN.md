# LTS rodin — OpenCode 2.5.1 em Rust p/ POCO X7 Pro

Registro do fork `Deivisan/opencode-rust-lts` (fork de `sphinxid/ocd`), pinado no
opencode **2.5.1** (upstream `d98c6c1`, tag `v2.5.1`). Branch única `lts/2.5.1` (renomeada de
`lts/2.4.6` em 2026-12-11, quando o binário/release assume o nome 2.5.1 — ver
"Branch única, upstream e identidade" abaixo) = tag ocd `v0.5.5` (`6271af7`) + commits LTS deste fork; releases rodin são
nomeadas pela versão do opencode (última instalada no device: `v2.5.1-rodin.4` — 2.5.1 completo: M4 secrets + M3.6 command + WebUI 2.5.1, 2026-12-12; ciclo em `docs/UPGRADE-2.5.1.md`), não pelo esquema 0.5.x do ocd. Objetivo: binário linux-arm64 otimizado para
este aparelho, com server HTTP completo (app Android oficial) e ACP (editor).
O modo `serve --service` é a superfície primária do produto — um serviço só
serve todos os clientes do aparelho e das máquinas do dono; desenho, estado
medido e gaps: [HOST.md](HOST.md).

## Hardware/kernel verificados no aparelho (2026-12-07)

- SoC MediaTek **Dimensity 8400-Ultra (MT6899)**, TSMC 4 nm — **all-big-core**:
  8× Cortex-A725 (ARMv9.2-A): 4× @2.1 GHz (L2 256 KB), 3× @3.0 GHz (L2 512 KB),
  1× @3.25 GHz (L2 1 MB); L3 6 MB, SLC 5 MB, LPDDR5X-8533.
- Extensões confirmadas em `/proc/cpuinfo`: `aes pmull sha1 sha2 sha3 sm3 sm4
  sha512 crc32 dotprod bf16 i8mm sve sve2` (+ variantes SVE crypto), MTE, BTI.
  SVE VL = 128 bits em todos os núcleos (mesma microarquitetura → sem risco de
  SIGILL por migração entre clusters).
- Kernel **EronXCore 6.6.163** (OSS MiCode `bsp-rodin-v-oss` sobre GKI
  android15-6.6 + módulos MTK): scheduler **BORE v7**, I/O **ADIOS v3.3**,
  KernelSU-Next + SuSFS. Config local: páginas de **4K**, THP modo **MADVISE**,
  **MGLRU ligado**, `IO_URING=y`, governor `schedutil` nas 3 policies,
  zram default `lzo-rle`, swappiness 50.
- GPU **Mali-G720 MC7** ~1.3 GHz (Vulkan 1.3): **irrelevante p/ este binário** —
  TUI ratatui renderiza células em memória e escreve sequências ANSI; server é
  tokio/HTTP. Nenhum caminho GPU no ocd.
- Runtime atual: proot Arch (glibc 2.43, aarch64). Binário `linux-arm64` padrão
  (glibc ≤ 2.35 do runner) roda; variante glibc2.17 também serve.

## Perfil de build (histórico: releases v0.5.6+ do esquema antigo; vigente: `-rodin.N` sobre o pin do opencode)

O profile upstream já é agressivo (`lto=fat`, `codegen-units=1`, `strip`).
Este fork adiciona, **só no job linux-arm64 do Release** (via `RUSTFLAGS` no
workflow, p/ não envenenar testes/builds genéricos em runners ARMv8):

```text
-C target-cpu=cortex-a725 -C target-feature=+aes,+sha2,+sha3
```

- `cortex-a725` liga tuning do core + LSE (atomics p/ tokio) + SVE2/DotProd p/
  autovetor. O `ring` já faz runtime detection (HWCAP) de AES/SHA2 — as flags
  `+aes/+sha2/+sha3` são p/ código `cfg(target_feature)` de outras crates.
- `panic` segue **`unwind` (default), nunca `abort`**: o server usa
  `catch_unwind` p/ responder 500 sem cair; com abort o guard vira código morto.
- Portabilidade: este asset arm64 é **rodin-only** (SIGILL em ARMv8 sem SVE2).
  Os demais assets do Release continuam genéricos.
- Ganho esperado do target-cpu: poucos % (server I/O-bound) — medir em A/B,
  não presumir. O ganho grande já vem da troca Bun→Rust (abaixo).

## Resultados dos testes no device (binário pré-compilado v0.5.5, sandboxes isolados)

| Teste | Resultado |
|---|---|
| Server smoke | startup 0,031–0,181s; OpenAPI **205 ops** = upstream 2.4.5; sessão via API OK |
| RAM idle (PSS) | **32,6 MiB** frio / **115 MiB** quente (após 1ª sessão) vs Bun 282–316 MiB |
| MCPs reais (4) | 4/4 connected ~2s, 65–72 tools; árvore **399–411 MiB PSS vs ~700–750 MiB do Bun (−40–45%)** |
| ACP | handshake completo (initialize/session-new/list/authenticate), protocolVersion 1 |
| Pair/service/push | pair local OK no sandbox; 9 ops de push confirmadas; `--remote`/OpenTunnel **não validado** contra relay real |

Ressalvas: chamada MCP autenticada não foi provada ponta-a-ponta (fonte de keys
no ambiente de teste); config real usa formato legado `mcp.<nome>` e o teste
usou o v2 — validar na troca real; SIGTERM no ocd deixou o node do github
órfão nos testes (observar no restart do service).

## A/B pendente (nesta ordem)

1. Asset genérico v0.5.5 (upstream) vs `rodin` v0.5.6 deste fork: startup,
   PSS idle/quente/com-MCPs — sua adoção exige não-regressão.
2. `MALLOC_ARENA_MAX=2` no binário atual (glibc: 8 arenas × 8 cores retêm RSS).
3. Allocator: `mimalloc` (e se RSS pós-pico persistir, `tikv-jemallocator`).

## Operação no aparelho

- Porta padrão do service (49374) já é do Bun real: trocar exige parar o
  service Bun ou `ocd service set port <n>`; service sobe em 127.0.0.1 —
  p/ app de outro device: `service set hostname 0.0.0.0` ou `--url`/forward.
- O binário compartilha config/banco/service com o upstream (mesmos caminhos).
  Testar sempre com `XDG_*_HOME` em sandbox antes da troca real no PATH.

## Torneio de allocator + build Arch glibc (2026-12-08)

### Resultado do torneio (medianas de 3 reps, config remota atual)

| Variante | Startup | PSS pos-burst | PSS retido (+5s) | AnonHugePages |
|---|---:|---:|---:|---:|
| mimalloc (default) | 56 ms | 139 MiB | 139 MiB | 0 |
| jemalloc (tikv, background_threads) | 58 ms | 264 MiB | 154 MiB | 0 |
| system (glibc) | 57 ms | 334 MiB | 334 MiB | 0 |

Vencedor: mimalloc (ja era o default do fork, nenhuma mudanca de codigo na promocao).
O jemalloc decai bem (264 para 154 MiB) mas parte de pico maior; o glibc retem tudo (334 MiB).
Nenhuma variante capturou THP sob madvise neste workload (AnonHugePages = 0 nas tres).

### Build oficial rodin

O workflow release-rodin.yml builda dentro do container menci/archlinuxarm (Arch Linux ARM
rolling, glibc 2.43, a mesma do chroot do device), publica o binario como OpenCode-Rodin e
asserta teto de simbolos GLIBC_2.43 no binario (medido no v0.5.6: 2.39). Parede medida do
run Arch v0.5.6: 16,3 min. Caches CI ativos: web-ui por commit upstream e registry do cargo.

## Promocao v0.5.8 (2026-12-08)

- Binario vencedor: mimalloc (torneio) + Arch glibc (container) + target-cpu cortex-a725 + fixes de UI (thinking upstream-look, banner OpenCode Rodin, x nas abas).
- Builds Arch e testes arm-only verdes; asset staged em ~/.local/bin/OpenCode-Rodin. Rollback: OpenCode-Rodin.v0.5.7.bak / .tourney.bak.

## Branch única, upstream e identidade (2026-12-08)

- `rodin-uifix` foi mergeada na `lts/2.4.6` (merge `71eb21d`, suíte `oc-tui` 674/674) e as branches
  `rodin-uifix`, `rodin-experiments` e `main` foram apagadas (local + origin). A `lts/2.4.6` é a
  única branch e a default do fork — a “2.4.6 rodin”.
- O `main` do ocd (`sphinxid/ocd`) foi mergeado no mesmo dia (`21f741e`): README v0.5.5 + bump
  `rsa` 0.9→0.10 (GHSA-c38w-74pg-36hr); dry-run via `merge-tree` limpo, `google_adc` 12/12.
- Mainline `anomalyco/opencode` já tem a **v2.4.6** (186 commits / 300 arquivos além da v2.4.5):
  decisão tomada e executada — portamos os batches nós mesmos (catch-up completo em
  [UPGRADE-2.4.6.md](UPGRADE-2.4.6.md)) e oferecemos o delta ao ocd no PR #8 de `sphinxid/ocd`.
- **Rename p/ 2.4.6 (2026-12-08, noite):** com o binário já em 2.4.6 (`OpenCode Rodin Rs
  v2.4.6+8e9dab6`), a branch única foi renomeada `lts/2.4.5` → `lts/2.4.6` (local + origin,
  default do GitHub) e o release renomeado `v0.5.9` → `v2.4.6` (mesmo commit `8e9dab6`).
  Todas as worktrees `ocd-*` e branches `rodin/*` (batches) foram removidas/apagadas
  local + origin após auditoria `git cherry` (equivalentes integrados); o rascunho
  `upstream-pr-draft` ficou arquivado na tag `archive/upstream-pr-draft`. Referências
  históricas a `lts/2.4.5` nos logs de época descrevem esta mesma branch com o nome antigo.
- Política completa de remotes, via rápida/completa de update e fases para aposentar o nome
  `ocd` (sem tocar nas superfícies `opencode` de compatibilidade): [UPSTREAM.md](UPSTREAM.md).
