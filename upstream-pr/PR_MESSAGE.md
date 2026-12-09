Hi — thanks for ocd. This PR comes from our fork
(Deivisan/opencode-rust-lts), where we maintain the 2.4.x LTS line for
the POCO X7 Pro.

I noticed `main` is still at `dbe2549` (opencode 2.4.5 / v0.5.5), so I'm
offering the 2.4.6 catch-up we just finished on our branch, in case it's
useful. Take it wholesale, cherry-pick the batches, use just the notes,
or close it — no hard feelings either way.

## What this is

A port of upstream opencode `891bb1b` (v2.4.5) → `9f37636` (v2.4.6):
186 commits triaged in four area reviews (foundation/API+storage+config,
core/jobs/Code Mode, providers+MCP, TUI/CLI/ACP/web) and implemented in
atomic batches. Port tip: `f9934a1`; base: your `dbe2549`.

Highlights:

- **Foundation**: OpenAPI 205 → 207 ops (session context usage/raw),
  DB 70 → 74 migrations (artifact table, artifact-provider columns,
  Code Mode REPL tables), flags/config (`model_speeds` retired,
  `codemode_repl`/`rich_media` added, `experimental.machine_relays`,
  `experimental.server.pair` policy).
- **Core**: artifact table store with typed `Visibility`/audiences;
  automation `running` + subagent model resolution; `classify` tool for
  decision models; settlement/restart-wake fixes; Code Mode instruction
  texts verbatim; session context-usage computation (~1k lines).
- **Providers/MCP**: media-limit classification + learned-bounds recovery,
  MIME essence sniffing (incl. A/V formats), image magic-byte validation
  with `Cannot read …` replacement notes, `Pdf.needsPassword`
  (R2–R6 incl. AES-256) with upstream fixtures, `provider.go-access`.
- **TUI/CLI/ACP**: prompt hints setting, slash dedup, Go usage rows,
  `model_speeds` selector removal, CLI `--server` scheme inference,
  ACP goal reporting.
- **Catalog**: models.dev snapshot 2.4.6 + compiled regen, KV cache v5.

Documented deferrals: Code Mode suspend/resume codec + REPL (C7, the
large item — consumer-side fixes are ported, so behavior is
interrupted-but-correctly-reported), artifact provider plugins beyond
local/Console (C6), rich-media playback in TUI (T7; flag off in release
builds).

Conflicts worth knowing if you cherry-pick: media recovery (P4) × media
essence/A-V (P2) in `prompt.rs`, and the artifact table store (F4) ×
foundation — both resolved toward the side that subsumes the semantics,
checked against upstream `model-request.ts`/`artifact.ts`.

## Performance note

Parity port, not an optimization branch — one measured data point from
the device this fork targets (POCO X7 Pro): idle PSS 32.6 MiB cold /
115 MiB warm for the Rust server versus 282–316 MiB for the upstream Bun
build, and ~40–45% less memory with four MCP servers attached. Full
tables, conditions and caveats in `upstream-pr/BENCHMARKS.md`. The 2.4.6
tree was smoke-tested against our previous release: warm PSS at parity
(+~4% after session create), cold idle/startup heavier — the honest
table, including that caveat, is in BENCHMARKS.md.

## Taking it

Commits are atomic per batch and ordered for cherry-pick (inventory with
short SHAs in `upstream-pr/COMMITS.md`). Some commits are Rodin-specific
and **not** meant for upstream, namely: mimalloc/Arch/cortex-a725
release workflows, banner/thinking-row/tab-glyph UI identity, and our
product renaming. The visual customization is ours alone, for this
device; your UI identity stays exactly as it is — nothing visual is
being proposed here. `upstream-pr/RODIN_ONLY.md` itemizes what to drop;
everything else is the straight 2.4.6 port on top of your `dbe2549`.

Happy to split into per-batch PRs, rebase, or leave just the notes —
whatever is easiest on your side.

## Verification

- GitHub Actions (ubuntu-22.04-arm) `test-rodin` green per batch and on
  the integrated branch (final gates: `48160424699` integrated,
  `48165029098` version bump; release `48189262989`/`48189263186`
  for tag `v2.4.6`). On-device smoke of
  the release binary: session CRUD + new context endpoints OK.
- `oc-core` was only ever built in CI; light crates also got local
  checkpoint builds.

Process note, for transparency: this port was produced with AI coding
agents under my direction — subagents wrote code in isolated worktrees,
CI judged every batch, and I integrated and reviewed the result. Errors
happened along the way (compile fixes, two wrong test expectations of
mine); each was caught by a gate and fixed. Final tree is green.

Thanks for maintaining ocd — happy to adjust anything here.

— Deivison Santana (Deivisan/opencode-rust-lts)
