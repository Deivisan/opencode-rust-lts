# Catching up with opencode 2.4.6 (rodin port)

Status: **feature-complete and released (2026-12-08)** — batches não-deferidos integrados e verdes no Actions; release `v2.4.6` publicada (tag em `8e9dab6`, mesmo commit do antigo nome `v0.5.9`; ver Estado operacional e o addendum de rename no fim dele). The ocd upstream (`sphinxid/ocd@main` = `dbe2549`,
2026-12-07) has **not** ported 2.4.6 — this fork ports it itself, on the canonical branch
`lts/2.4.6` (renamed from `lts/2.4.5` when the binary/release took the 2.4.6 name — superseding
the earlier "branch name stays, pin moves" plan). Rodin design
constraints throughout: single binary, `mimalloc`, Arch-glibc/Cortex-A725 build via Actions,
upstream-look thinking rows / OpenCode Rodin banner / tab `×` glyph kept, `opencode`-named
compat surfaces untouched. Baseline before the port: CI `test-rodin` run `48104272464` on
`37b132a`; local smoke 2026-12-08 (OpenAPI 205 ops on the 2.4.5 pin, session CRUD in sandbox).

How it was planned: four read-only area reviews of the tree diff `v2.4.5..v2.4.6`
(upstream `891bb1b` → `9f37636`, 186 commits, 1520 files, +64084/−18020 including site/docs/tests):
foundation/API+storage+config, core/jobs/Code Mode, providers+MCP, TUI/CLI/ACP/web.
`packages/cli-rs` (upstream's experimental Rust client, unshipped) stays out of scope except
where a TS twin exists — same rule as the 2.4.5 catch-up. All four area reviews are in
(2026-12-08); batches F/T/P/C below are the implementation plan.

## Estado operacional (2026-12-08, 16:07 horário local — pós-push, gate verde)

- **Push único feito** (orquestrador, pós-revisão): `lts/2.4.6` em `f91074d`,
  **sincronizada com o remoto** (ahead 0). O gate público da branch integrada
  passou **verde**: run `48133431006` (após o fix de compilação de teste
  `f91074d` — helper `media_part` duplicado na fusão P2×P4). A integração abaixo
  descreve o estado **antes** desse push.
- **Integração completa até C5/P5** na `lts/2.4.6` (27 commits no push único).
  Ordem: fundação (F1+F2+F3) → T5 →
  P1 (+fix) → C3 → P6 → T4 (+fix) → F5 → P2 → F7 → C1 (+2 fixes) → C4 (+fix) →
  P4 → F4 → T1 → F8 → P5 → C5 (+fix) → correções desta revisão → docs. Conflitos
  P4×P2 e F4×fundação resolvidos a favor da semântica que subsome a outra
  (conferido no upstream `model-request.ts`/`artifact.ts`).
- **Vereditos colhidos (freeze, `em_voo=0`):** verdes: fundação `48119532621`,
  P4 `48119504107`, C4 `48119565445`, F4 `48119707387`, C1 `48120590082`,
  T1 `48120811643`, P5 `48120914893` (+ T5/P1 em gerações anteriores). Falhas:
  **F8 `48120617482`** (1 erro próprio: `account_models.rs:156`) e
  **C5 `48123431757`** (2 erros próprios: `automation.rs:903` e `automation.rs:320`).
- **Classificação das duas falhas (expectativa de teste, não código), com prova:**
  - **F8** — o teste afirmava o estado intermediário (lista do models.dev antes da
    lista da conta) logo após o primeiro build, mas o carregamento é assíncrono; o
    `before` veio já filtrado pela conta (log imprimiu
    `["gpt-5.6-sol", "gpt-5.6-sol-fast"]`). O delta do F8 é inerte nesse caminho
    com `model_speeds` off: `get()` = `get_with(false)` e `normalize_with(input,
    false)` produz os mesmos modelos que `normalize(input)` (só o campo inerte
    `experimental` difere); o mesmo teste passou 5/5 na run do C5. O mock agora
    segura a resposta (`Notify`) e a garantia real fica determinística.
  - **C5** — o harness definia o provider `test` sob a chave legada `provider`,
    que passa pelo `ConfigMigrateV1`: o modelo do V1 não tem `type`
    (`core/src/v1/config/provider.ts`) e `migrateModel` (`v1/config/migrate.ts`)
    não o emite — fiel ao upstream —, então `painter` (image) e `judge` (decision)
    chegavam como chat. A chave canônica `providers` carrega `type`; o harness
    passou a usá-la (variants na forma `[{id}]`).
- **Correções desta revisão (commits atômicos):** `8ae6b55` gate do load da conta
  em `crates/oc-core/tests/account_models.rs`; `41dae37` provider canônico em
  `crates/oc-core/tests/automation.rs`, com provas novas em
  `crates/oc-ai/tests/catalog_2_1.rs` e `crates/oc-config/tests/config.rs`;
  `9db06a1` (do C5) preserva `kind` no `overlay_model` do `oc-config`.
- **Provas rodadas localmente (pirâmide §2, um cargo por vez, sensor ≤ 40,1 °C):**
  `cargo test -p oc-ai --test catalog_2_1` (build 30 s, teste < 0,1 s) prova o
  catálogo por tipo; `cargo test -p oc-config --test config` (15 s/1 s) prova
  loader → `Info` → serialização; `rustfmt --edition 2024 --emit stdout`
  (parse-check) nos 4 arquivos editados. Nenhum `oc-core` local.
- **Revisão vs upstream 2.4.6 (amostragem prioritária):** P4×P2 confere com
  `model-request.ts` (`boundMedia`/`measureMedia`/`mediaBytes`/`unsupportedParts`;
  25/15 MiB imagens, 60/4 → 30/2 A/V, limites aprendidos ¾, hard gate
  `generate-content`/`interactions`, notas de remoção) e `media_limit.rs`
  (target 75%, rota explícita compartilhada × por-sessão halving, `clear` em
  compaction). C1/C4: textos exatos (`Interrupted by server restart.`,
  `Worker answered … with an unexpected result`) conferem; P5 cache v5 com
  evicção v1–v4 consistente. F4: `Visibility`, `inline_files` (64 KiB/256 KiB,
  entry primeiro, UTF-8) e `source` live/snapshot conferem.
- **Desvio documentado (não corrigido; escopo C6, deferido):** `Artifact::get`
  salva a leitura live como snapshot e a devolve direto; o upstream mescla o
  snapshot (mantendo `artifact.json`/arquivos de servidor) com os assets live sob
  o diretório `assets` do manifesto. Para os providers que embarcam (local e
  Console) o read devolve o conjunto completo, então o resultado observável é o
  mesmo; a mesclagem só importa para providers-plugin (C6). `update` mantém
  arquivos omitidos sem o recorte `sameLayout`/assets do upstream pelo mesmo
  motivo.
- **Nota:** `overlay_model` do `oc-config` preserva `kind` (correto), mas o
  catálogo usa as seções `providers` cruas (`ConfigProviders::from_documents`),
  então essa linha não era a causa das falhas do C5 — o ajuste ficou no teste.
- **Pendente / próximo passo:** smoke no device (serve + sessão CRUD,
  RAM/startup) e retomada com `docs/prompts/next-orchestrator.md` (nova sessão
  orquestradora, já com a pirâmide checkpoint-local→Actions). Batches de feature
  ainda fora: P3, F6, T3, T6, C6, C7, T7 (deferrals documentados).

## Estado operacional (2026-12-08, tarde — port completo, bump em curso)

- **Batches restantes integrados e verdes no Actions:** P3 (`48141976772`, após checkpoints
  locais `oc-util`/`oc-tools` verdes), F6 (`48149203798`; 4 correções de compile/build:
  dedupe `prompt_tokens`, `input_schema` já `Value`, chave de `to_llm_message`, re-export de
  `GlobalPaths`; + teste empty-session corrigido p/ preparar com `keep_text` por chamada),
  T3 (`48149211423`, check local `oc-tui` verde), T6 (`48149219945` + `plugin-host 48145354084`
  — bundle arm64 byte-idêntico ao rebuild x64 do CI; pinos `9f37636` nos 4 workflows de release)
  e R1/issue #1 (`48154581143` — strings visíveis `OpenCode Rodin Rs`, token `OpenCode-Rodin`;
  goldens de wizard/cli corrigidos pelo output real). Todos os batches não-deferidos do plano
  estão integrados na `lts/2.4.6`; C6/C7/T7 seguem deferidos documentados.
- Push da `lts` em `767aafd` (ahead 0); bump do workspace p/ **2.4.6** em `f9934a1`/`8e9dab6`
  (+ goldens de versão e docs de pin), release renomeada p/ **`v2.4.6`** (tag em `8e9dab6`) e
  binário instalado no device (`OpenCode Rodin Rs v2.4.6+8e9dab6 (opencode 2.4.6)`, com backups
  `.bak` anteriores). Smoke/gate finais registrados na seção de batches acima. ISO estilo
  DeiviArch com o binário renomeado é frente separada (lado DeiviArch), pós-release.
- **Addendum de rename (2026-12-08, noite):** branch `lts/2.4.5` → **`lts/2.4.6`** (local +
  origin, default do GitHub; commit de docs `5bb3eb8`); todas as worktrees `ocd-*` e branches
  `rodin/*` de batch removidas/apagadas (local + origin) após auditoria `git cherry`
  (patch-equivalentes integrados; F4/P4 integrados em substância). O pacote de draft do PR
  upstream ficou arquivado na tag `archive/upstream-pr-draft` (`e96bcaa`); o PR #8 em
  `sphinxid/ocd` está aberto. Logs de época neste documento que dizem `lts/2.4.5` referem-se a
  esta mesma branch com o nome antigo. Estado final consolidado: `docs/STATE.md`.

## Operating rules (aligned 2026-12-08 after a thermal incident)

The phone hit 93 °C when three local `cargo` builds ran at once (main + two subagents sharing one
target dir). The rules from here, no exceptions:

- **Subagents review and write code only.** No `cargo`/`rustc` locally — ever. Allowed: reading,
  editing their worktree, `grep`/`git diff`, single-file `rustfmt --check`. Verification results
  come back from Actions and are fixed as code edits.
- **Verification follows the pyramid in `docs/MODUS-OPERANDI.md` §2:** parse-check → quick
  local checkpoint (`cargo check -p <crate>` incremental, < 60 s, one crate at a time)
  for measured light crates (`oc-config` ~13 s, `oc-util`/`oc-machine` ~8 s, `oc-ai` ~20 s)
  → GitHub Actions (`test-rodin` per ref, `release-rodin` per tag) as the final judge/gate.
  **`oc-core` is never a local checkpoint** (> 90 s even incremental; `oc-core` only via
  Actions). The main agent commits and integrates; subagents never commit.
- **Local compiles by the main agent only**, one crate at a time, short bursts, paused when hot
  (stop starting new work above ~55 °C on `thermal_zone0`; historic hard stop ~80 °C).
  One worktree per batch; per-worktree `target/` dirs — never a shared `CARGO_TARGET_DIR`
  across worktrees (it silently swaps build artifacts).
- **One canonical branch** at the end (`lts/2.4.6`, renamed from `lts/2.4.5` — the actual
  branch rename superseded the "renamed by pin" wording), Rodin design
  kept (banner, thinking rows, tab glyph, mimalloc, Arch/Cortex-A725), `opencode` compat surfaces
  untouched. Documented deferrals: C7 suspend/resume codec + REPL, C6 external artifact providers,
  T7 rich-media playback.

## What changes upstream

### TUI / CLI / ACP / web (triagem concluída)

14 commits touch `packages/tui/src` + `packages/cli/src`; the rest is web app (`packages/app`,
rebuild-only) or `cli-rs` (ignore, classified per-commit in the review).

- **Prompt shortcut hints setting** (`bd37a06`): config `prompt.hints` (default true) gates the
  `shift+tab agents` / `ctrl+p commands` footer hints; settings dialog gains Input → "Shortcut hints".
  Mirror (S).
- **Slash commands listed once** (`4c358e7`): aliases collapse into one autocomplete row; searching
  an alias shows that alias (`/quit` not `/exit`) with the ×2 prefix bonus. Ours emits one item per
  name+alias today — mirror (S).
- **Go usage rows** (`9b7204c`): `/usage` dialog lists OpenCode Go windows (5-hour/weekly/monthly)
  before Console rows, from the pre-existing `info.go` field. Mirror TUI half (S).
- **`provider.go-access` error** (`ba6f638`): Go refusals classify separately from `provider.auth`
  (403 + Console metadata). TUI: joins prompt-recall/free-limit handling, upsell stays free-limit-only,
  notifications suppressed. Foundation half: `oc-core` errors must emit the new type (then ACP mapping
  is automatic). Mirror (S, blocked on foundation).
- **Rich media** (`68e00d8` + `c72e7b1`): flag `rich_media` (off in release builds), unified media
  gallery, fullscreen viewer with `<video>` playback/PiP, pasted-video `[Video N]` attachments,
  `session.media.view` moves `<leader>v` → `<leader>i`. **Rodin verdict: subset only** — flag +
  Experiments entry + settings defaults, images viewer on `<leader>i`, `[Video N]` attach semantics,
  video as file tiles; no playback/PiP in ratatui (defer indefinitely, behavior-preserving since the
  flag is off in release). Optional batch (M–L).
- **`model_speeds` removed** (`95389f6`): upstream deletes the experimental flag, `Model.experimental.speed`,
  the speed selector/dialog/keybinds/commands and the `· <speed>` prompt segment. Reverse of our S12:
  delete across oc-tui/oc-ai/oc-config + foundation flag/OpenAPI; old `model.json` `speed` keys are
  simply ignored. Mirror as removal (M).
- **ACP goal reporting** (`8ef5538`): `rpc.opencode.goal.changed` subscribed on the ACP event stream;
  attached sessions get `session_info_update` with `_meta.opencode/goal`, per-send failures ignored,
  malformed events dropped (one update lost, stream survives). Mirror in `crates/ocd/src/acp.rs` (S).
- **CLI `--server` scheme inference** (`283d590`): bare host → `http://` loopback / `https://` otherwise;
  explicit scheme validated to http/https only; error text `Expected an http(s) server URL or a host such
  as example.com`. Global flag only — strict parsing stays for `--url` flags. Help goldens unchanged (S).
- **Managed policy for remote access** (`2345def`): new policy action `experimental.server.pair`;
  CLI pre-checks in `pair --remote` / `service set remote true` fail closed with
  `Blocked by configuration policy: remote access is turned off`; server half (403s, middleware,
  tunnel refusal) is foundation. Mirror CLI half (S).
- **`OSC7577_TOKEN` scrub** (`bb0f639`): TS startup deletes the env var so children never inherit it.
  One line in `ocd` main (S).
- **Web app**: rebuild-only against `9f37636` (pin bump in the three release workflows +
  `scripts/build-web-ui.sh`), **after** foundation lands `model_speeds` removal + automation
  `running` field (`0cf4bec`) + `provider.go-access`; otherwise the rebuilt app degrades silently.

### Foundation / API / storage / config (triagem concluída)

- **API 205 → 207 ops** (+2 paths, 579 → 598 schemas; verified by parsing both `packages/protocol/openapi.json`
  documents): `GET /api/experimental/session/{id}/context/usage` and `.../context/raw` (`e1ab2c8`, not
  flag-gated, session-scoped with live-location fallback to plain read). Changed: artifact get/delete/update
  gain 404 `ProviderNotFoundError` (`7556739`); `server.pair`/`server.connect` declare 403 `ForbiddenError`
  under the remote-access policy (`2345def`). `Model.Speed` + `Model.Info.experimental.speed` removed
  (`95389f6`). Artifact schemas gain `Visibility`, required `audiences`/`defaultAudience`,
  `Content.{omitted,source}` with 64 KiB-file/256 KiB-total caps; `Automation.Info` gains computed
  `running`; automation subagent target gains optional `model` (session variant rejects it).
- **DB 70 → 74 migrations, 26 → 30 tables**: `20261125001949_artifact` (new `artifact` table, KV
  `artifact:item:` rows migrated in-range and deleted), `20261125002931_artifact-provider`
  (`visibility`/`destination`/`manifest`/`receipt` + backfill), `20261206024613_codemode_repl`
  (3 REPL blob/session tables, FK cascade) + `..._metadata` (drop `mode_key`/`binding_names`, add
  `metadata`). Our `oc-storage` consumes `assets/sql/*` generically — recopy + ids + `schema.sql`
  regen, no `migrate.rs` change. Port upstream's artifact-KV migration test.
- **Flags/config**: registry 16 → 17 — `model_speeds` removed; `codemode_repl` added *opt-in-only*
  (effective only with `full_codemode`); `rich_media` added (standard channel rule). New config key
  `experimental.machine_relays` (`string[] | false`, `RelayUrl` validator; iroh transport stays
  excluded but the shape must parse). New policy action `experimental.server.pair` (server half:
  403 `"<policy>: remote access is turned off"` for non-loopback or pairing-credential requests;
  password wins over pairing).
- **Events: none.** All event-manifest files byte-unchanged; no SSE/schema event work. Session fork
  also copies the REPL snapshot (with the REPL batch).
- **Verbatim assets**: `assets/openapi.json` wholesale (then regen `generated.rs` + `QUERY_NUMERIC`
  for `topItems`, bool-from-string for `includeText`/`includePrompt`), 4 new `assets/sql/migration/*.sql`
  (statements from upstream `.ts`, joined by `-->` breakpoint), `migration_ids.txt` 70 → 74 (artifact
  pair inserted after `..._space`, REPL pair appended), `schema.sql` regenerated. Plugin helper
  `host.js` rebuilt against 2.4.6 in the release batch.

### Core / jobs / Code Mode (triagem concluída)

Headline: 2.4.6 wires the planned-handoff **producer** (suspend running Code Mode scripts before the
persistent-PTY handoff ticket, #68168 + fixes #68387/#68400/#68401/#68402/#68959) but **does not close
our gap**: our interpreter has no serializable continuation, so actual suspend/resume remains the
already-recorded 30–45-day item. Consumer-side fixes are portable now and keep user-visible outcomes
(interrupted, correctly woken/reported) unchanged when snapshots can't be taken. Deferral is safe for
the release build: suspend only applies to `full_codemode` runs (off by default), and `codemode_repl`
is opt-in-only *and* requires `full_codemode` — see the C7 decision below. Psychoscript 0.11 → 0.15
changes language semantics/corpora (re-record in the Code Mode batch; snapshot bytes are
fingerprint-gated per build anyway).

- **Settlement fixes (port now, S)**: coordinator refuses to join a settled-but-not-stopping execution
  (`0d0dd19`); restart wake predicate for unresumable codemode jobs — wake idle owner iff session exists,
  not a worker, `full_codemode` on at its location (`b6dd1d3`; our restart path admits-only today, the
  exact bug); caller-cancelled codemode jobs now deliver a cancelled notice, teardown cancels stay
  silent (`bd362df`); parked-job settlement on failed handoff = `"Interrupted by server restart."`;
  new full-codemode executes refused during handoff with the exact restart text (two sites);
  `opencode.session.interrupt` ungated from `full_codemode` (`71ef74d`).
- **Instruction texts (verbatim, cheap)**: catalog lists newly-shown tools as superseding (`cb94979`);
  llm-only agents-guide prepend (`ea886377`); execute description dependent-steps sentence (`e3d94d7`);
  system-prompt parallel-calls line (`95234dc`); oversized automation return text (`d101442`).
- **Compaction**: hook-supplied native window stamped with trigger/session model (`aaef390`, 1 line,
  ours stamps the compaction agent's); A/V token estimates by base64 size (`38432af`, was 0).
- **Media-limit recovery** (`a099236`): internal `TrimMedia` step outcome, learned per-route caps
  (explicit shared / halved per-session, target 75% of trigger), per-(session,route) byte budgets,
  cleared on compaction; `payload-too-large` routes to overflow recovery instead of retry. (With P4.)
- **home_memory fixes** (`21afa58`): pending watermark (commit `last` only after prompt accepted),
  maintenance sessions tagged+excluded by metadata, head+tail message cut (`1600…4000` → `1500+\n[cut]\n+2500`),
  no shared lock during plugin setup (deadlock), interrupt-aware logging.
- **classify tool** (`f1e5f7b`): new `opencode.tool.classify` registered only while a decision model is
  available (re-evaluated on `model.updated`); exact error/output texts; `"decision"` joins the models
  tool `type` enum. Backend `generate_decisions` already exists in ours.
- **Automations pick subagent model** (`f79e084`): optional `model` on subagent targets and
  `CodeResult.send.to`, shared `Model.resolveRef` precedence target > agent > owner, adoption mismatch
  rejected, summary line gains `on <model>`. Schema-additive only.
- **Machines (single-machine path) hardening** (`70791b6`): `disconnect` ≠ `close`; proven-key carriage
  + `UnknownKey` refusal; per-call reply-shape validation + contract-gated refusals
  (`Worker answered ${call} with an unexpected result`); staged-write `chmod & 0o777`, temp cleanup,
  `spawnToFile` hardening (noclobber, `command -p`, umask 077, dash-command refusal). Peer-link/iroh
  revocation design excluded with peer links, as in S15.
- **Code Mode REPL** (`8688d2f` et al.): whole feature (flag opt-in-only + `full_codemode`, SQLite blob
  store, warm eviction 64 sessions/256 MiB upstream, projector fork/delete/revert hooks, reset notice).
  Deferred with C7 (below); if ever built, Rodin warm caps must start far below upstream's.

**Scope decisions (2026-12-08):** C7 (suspend/resume codec + REPL) is **deferred as a documented
PARITY gap**, same stance as 2.4.5's "no snapshot codec needed" but now explicit: the producer only
fires for `full_codemode` runs, off in release builds, and C1 ports every consumer-side fix so our
observable behavior under the flag is interrupted-but-correctly-reported instead of resumed.
C6 (artifact *provider* plugins — Cloudflare/Vercel/S3) is **deferred as a feature**; F4 ports the
table store + wire shape for local/Console artifacts. T7 rich-media playback likewise deferred
(flag off in release). Everything else in F/T/P/C batches ships in the 2.4.6 LTS.

### Providers / MCP (triagem concluída)

Headline: **no chat-protocol reshaping** — headers, thinking signatures, reasoning replay and error
texts are unchanged across the big `packages/ai` refactor (19 commits touch the package; recordings
prove it: the only request bytes that change are Responses tool-call replays). Real deltas:

- **Wire micro-fixes**: replayed Responses tool calls gain `status: "completed"` (`7d1900c`, 15 recordings
  re-recorded — 10 we carry); continuation invariant treats `max_output_tokens` *presence* as chain
  state, value may change (`9b77387`); decision choice options without description send `""` (`3d34003`);
  Google key env chain gains `GEMINI_API_KEY`/`GOOGLE_API_KEY` fallbacks (`b1134be`).
- **Media-limit classification + recovery** (`a099236`): new `media-limit` error kind (codes + 9 text
  patterns, gated by status), payload patterns reordered before context-overflow, and a learned-bounds
  service in core (`boundMedia`/`measureMedia`, runner `TrimMedia` retries ≤4 before durable output,
  compaction text fallback). New service + runner outcome — the biggest providers-area batch (L).
- **MIME essence everywhere** (`fdd6da7`, `2014096`, `bf67184`): MCP file parts, stored-media
  classification and webfetch now use the bare type (`image/png; charset=binary` → `image/png`);
  our code has the raw-mime bug verbatim at four sites. Plus Dropbox exact-host in MCP query rejection.
- **Audio/video**: new sniffer (AVI/AIFF/EBML-matroska/ID3v2–4/ADTS/Theora, Layer-I false positive
  killed) in both of our duplicated sniffers; read tool + AISDK extract A/V gated to
  `generate-content`/`interactions` APIs even when the model lists the modality; 60 MiB/4-item trigger
  budgets with `read … again` notes; compaction token estimates for A/V (was 0).
- **Image sniffing + PDF passwords** (`bf67184`, `57f28ac`): inline images magic-checked at lowering
  and tool normalization with exact error texts (`Cannot read … Inform the user.`); sniffed type
  replaces declared mime; `Pdf.needsPassword` port (R2–R6 incl. AES-256) with its replacement text —
  new module + fixture PDFs upstream.
- **Catalog**: snapshot refresh only (`cde2c61`): +5/−4 providers, 10,662 → 10,554 models, **no new key
  paths** — recopy `snapshot.txt` and regenerate `compiled.json` (ours is still the 2.4.3 snapshot +
  2.4.5-extracted compiled). Speeds removal reshapes compiled/KV formats (`95389f6`): `{base, dateCosts[]}`,
  no `speeds`; KV cache v4 → **v5** (gzipped-normalized + app version, evict v1–v4 on boot).
  Bundled per-provider catalogs + `Usage.cost` object shape (`4ce9196`) are library-only — **no core
  parity impact** (core pricing still via `Model.Info.cost`).
- **Go refusal decode** (`ba6f638`, foundation cross-ref): lenient envelope decode → `provider.go-access`
  (see T2). One-liner: compaction window stamp uses trigger/session model for hook-supplied windows (`aaef390`).

## Batches

| # | Batch | Area | Effort |
|---|---|---|---|
| T1 | Prompt hints setting + slash dedup + Go usage rows (oc-tui) | TUI | S |
| T2 | `provider.go-access` (oc-tui half; needs foundation classify) | TUI/core | S |
| T3 | `model_speeds` removal (oc-tui + oc-ai + oc-config + foundation flag/OpenAPI) | cross | M |
| T4 | ACP goal-change push (`crates/ocd/src/acp.rs`) | ACP | S |
| T5 | CLI: `--server` inference, remote-policy pre-checks, OSC7577 scrub (`crates/ocd`) | CLI | S |
| T6 | Web UI archive rebuild at `9f37636` + pin bumps (needs T3 + foundation) | web | S |
| T7 | Rich media subset (optional; full playback deferred as PARITY gap) | TUI | M–L |
| F1 | Assets + codegen: openapi 207, regen `generated.rs`, query validators; new ops 500 until F6 | oc-server/assets | S |
| F2 | Flags/config: −`model_speeds`, +`codemode_repl` (opt-in) +`rich_media`, `machine_relays` + `RelayUrl`, policy action schema | oc-config | S |
| F3 | DB assets: 4 migrations + schema.sql + ids; fresh/upgrade storage tests + artifact-KV migration test | oc-storage | S |
| F4 | Artifact store: KV → `artifact` table, Visibility/audiences/Content caps, provider 404s | oc-core/oc-backend | M |
| F5 | Remote-access policy: middleware/`pairedRequest`, pair/connect 403, tunnel skip (CLI half = T5) | oc-server/oc-backend/ocd | M |
| F6 | Session context usage/raw endpoints (core port ~1150 lines + tests) | oc-core/oc-backend | L |
| F7 | Automation schema plumbing: `Target.model`, `Info.running` (types/validation) | oc-schema/oc-core | S |
| F8 | `model_speeds` removal (foundation slice; catalog/TUI deletion in T3) | oc-config/oc-ai | S |
| C1 | Settlement fixes: coordinator fresh-run, restart wake predicate, cancel delivery, handoff refusal text, ungate `session.interrupt`, instruction texts | oc-core | S |
| C2 | Compaction/media recovery core side: hook-window stamp, A/V estimates, `TrimMedia` service+runner (with P4) | oc-core | M |
| C3 | `home_memory` fixes: pending watermark, maintenance tag/exclusion, head+tail cut | oc-core | S |
| C4 | Machines single-path hardening: disconnect/close, proven key, reply validation, staged-write/spawn hardening | oc-machine | M |
| C5 | `classify` tool + automation subagent `model` (shared `resolveRef`) + oversized-return text | oc-core | M |
| C6 | Artifact provider plugins (Cloudflare/Vercel/S3) — **deferred feature** | oc-core/plugins | L |
| C7 | Code Mode suspend/resume codec + REPL — **deferred PARITY gap** (30–45 d item; C1 ports consumers) | oc-codemode/oc-core | XL |
| P1 | Wire micro-fixes: Responses `status`, continuation invariant, decision `""`, Google env fallbacks, Dropbox MCP host | oc-ai/oc-mcp | S |
| P2 | Media essence at all sites + new A/V sniffer (both copies) + A/V read/budgets/AISDK + compaction estimates | oc-tools/oc-util/oc-core/oc-ai | M |
| P3 | Image sniff/base64 validation + `Pdf.needsPassword` port (+ upstream PDF fixtures) | oc-core/oc-tools | M |
| P4 | Media-limit recovery: classification, learned-bounds service, runner TrimMedia, compaction fallback | oc-ai/oc-core | L |
| P5 | Catalog: snapshot recopy + compiled regen + speeds removal (catalog slice of T3) + KV cache v5 | oc-ai | M |
| P6 | Go-refusal decode (`provider.go-access`, foundation for T2) + compaction window stamp + optional `"<redacted>"` key guard | oc-core/oc-ai | S |

Suggested order: F1+F2+F3+F8 (foundation wave, unblocks compile) → T5/T4/P1/C1/C3/P6 (small
independents) → F4/F5/F7/P2/P3/C5 → P4/C2, F6, C4 → P5/T3 (speeds+snapshot) → T6 last.

## Rodin design decisions (kept vs taken)

| Upstream change | Decision |
|---|---|
| Home/logo/epilogue, thinking rows, tabs | **Keep ours** (banner, live Thinking row, tab `×`) — no upstream diff in range |
| Prompt hints (`bd37a06`) | Take theirs (default on; Rodin footer unchanged by default) |
| `model_speeds` removal | Take theirs (delete segment + tests) |
| Rich media viewer/PiP | Keep ours by deferring (no PiP; viewer on existing dialog surface if subset lands) |
| cli-rs quiet-chrome/pixel ring | Ignore (not TS behavior; conflicts with Rodin footer) |
| Web app New navigation | Take theirs (ships in rebuilt archive; Rodin design is TUI-only) |

## Safely ignored (TUI/CLI area)

Test/CI-only commits, docs-only commits, version bumps, perf-only unmount-on-resize (`39f59e0`),
all `packages/cli-rs` except where a TS twin exists (each classified in the triage), Windows-only
packaging, Storybook/dev fixes.
