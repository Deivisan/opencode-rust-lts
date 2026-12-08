# DRAFT — PR message to sphinxid/ocd (review before opening)

Title: opencode 2.4.6 catch-up — batch-ported on our LTS fork, offered for cherry-pick/merge

---

Hi — first of all, thank you for ocd. Our fork (Deivisan/opencode-rust-lts,
branch `lts/2.4.5`) exists because of your port, and we've been maintaining
the 2.4.x LTS line on it for the POCO X7 Pro.

I noticed `main` is still at `dbe2549` (opencode 2.4.5 / v0.5.5), so I wanted
to offer the 2.4.6 catch-up we just completed, in case it's useful to you.
No rush and no hard feelings either way — if the shape doesn't fit, feel
free to close this; the migration notes in `docs/UPGRADE-2.4.6.md` (on our
branch) describe the whole process and might still help as a reference.

## What this is

A port of upstream opencode `891bb1b` (v2.4.5) → `9f37636` (v2.4.6),
186 commits triaged in four area reviews (foundation/API+storage+config,
core/jobs/Code Mode, providers+MCP, TUI/CLI/ACP/web) and implemented in
atomic batches. Branch tip: `f9934a1`; base: your `dbe2549`.

Highlights:

- **Foundation**: OpenAPI 205 → 207 ops (session context usage/raw),
  DB 70 → 74 migrations (artifact table, artifact-provider columns,
  Code Mode REPL tables), flags/config updated (`model_speeds` retired,
  `codemode_repl`/`rich_media` added, `experimental.machine_relays`,
  `experimental.server.pair` policy).
- **Core**: artifact table store with typed `Visibility`/audiences;
  automation `running` + subagent model resolution; `classify` tool for
  decision models; settlement/restart-wake fixes; Code Mode instruction
  texts verbatim; session context-usage computation ported (~1k lines).
- **Providers/MCP**: media-limit classification + learned-bounds recovery,
  MIME essence sniffing (incl. A/V formats), image magic-byte validation
  with `Cannot read …` replacement notes, `Pdf.needsPassword`
  (R2–R6 incl. AES-256) with upstream fixtures, `provider.go-access`.
- **TUI/CLI/ACP**: prompt hints setting, slash dedup, Go usage rows,
  `model_speeds` selector removal, CLI `--server` scheme inference,
  ACP goal reporting.
- **Catalog**: models.dev snapshot 2.4.6 + compiled regen, KV cache v5.

Documented deferrals (same stance as our LTS): Code Mode suspend/resume
codec + REPL (C7, the large item — consumer-side fixes are ported, so
behavior is interrupted-but-correctly-reported), artifact provider plugins
beyond local/Console (C6), rich-media playback in TUI (T7; flag off in
release builds).

Conflicts worth knowing if you cherry-pick: media recovery (P4) × media
essence/A-V (P2) in `prompt.rs`, and the artifact table store (F4) ×
foundation — resolved in favor of the side that subsumes the semantics,
checked against upstream `model-request.ts`/`artifact.ts`.

## Performance note

This is a parity port, not an optimization branch — but since the Rust
build is the point of ocd, one measured data point from the device this
fork targets (POCO X7 Pro): idle PSS 32.6 MiB cold / 115 MiB warm versus
282–316 MiB for the upstream Bun build, and ~40–45% less memory with four
MCP servers attached. Full tables, conditions and caveats:
`BENCHMARKS.md` in this package. The 2.4.6 tree is gated not to regress
them: warm PSS at parity (+~4% after session create), cold idle/startup
heavier — see BENCHMARKS.md for the honest table, including that caveat.

## Taking it

Commits are atomic per batch and ordered for cherry-pick (full inventory
with short SHAs is in `COMMITS.md` on our branch, under `upstream-pr/`).
Some commits are Rodin-specific and **not** meant for upstream — proofs:
mimalloc/Arch/cortex-a725 release workflows, banner/thinking-row/tab-glyph
UI identity, and our product renaming. The visual customization is ours
alone, for this device; your UI identity and taste stay exactly as they
are — nothing visual is being proposed here. Those items are spelled out
in `RODIN_ONLY.md` (same folder) so you can drop them cleanly; everything
else is the straight 2.4.6 port on top of your `dbe2549`.

If a whole-branch merge is too much, happy to split this into per-batch
PRs, rebase onto a newer base, or just leave the notes. Whatever is
easiest on your side works for us.

## Verification

- GitHub Actions (ubuntu-22.04-arm) `test-rodin` green per batch and on
  the integrated branch (final gates: `48160424699` integrated,
  `48165029098` version bump; release `48169610759`). On-device smoke of
  the release binary: session CRUD + new context endpoints OK; warm
  memory at parity, cold-start overhead noted in BENCHMARKS.md.
- Port gates were per-batch branch runs plus checkpoint checks on light
  crates; `oc-core` was only ever built in CI.

Thanks again for maintaining ocd — happy to adjust anything here.

— Deivison Santana (Deivisan/opencode-rust-lts)
