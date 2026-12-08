# upstream-pr/ — draft PR to sphinxid/ocd (NOT opened)

Status: **PR opened 2026-12-08: https://github.com/sphinxid/ocd/pull/8** (after upstream re-check confirmed `main` still at `dbe2549`).
Nothing in this folder is merged into `lts/2.4.5` product history — it lives
only on branch `rodin/upstream-pr-draft`.

## Why this exists

Our fork (`Deivisan/opencode-rust-lts`, branch `lts/2.4.5`) completed the
opencode **2.4.6** catch-up port. Upstream `sphinxid/ocd@main` is still at
`dbe2549` (opencode 2.4.5, release v0.5.5, 2026-12-07) with no public 2.4.6
work. This folder packages everything needed to offer the port upstream —
commits, migration notes, evidence, and what to exclude — so the maintainer
can take it via cherry-pick/merge if he wants it. No pressure intended:
the text offers alternatives (whole branch, cherry-picked batches, or just
the notes as reference) and explicitly welcomes a "no thanks".

## Contents

- `PR_MESSAGE.md` — the draft PR title/body (English, upstream-facing).
- `COMMITS.md` — every commit in `dbe2549..f9934a1`, split into
  pre-port Rodin LTS work vs the 2.4.6 port, with Rodin-only items flagged.
- `MIGRATION_NOTES.md` — how the port was done: batch plan, upstream commit
  mapping highlights, conflicts resolved, deferrals, known divergences,
  verification evidence (Actions run ids).
- `RODIN_ONLY.md` — what to drop or adapt before merging upstream
  (allocators/workflows/UI identity/naming/docs), itemized by commit.
- `BENCHMARKS.md` — on-device measurements (Rust port vs upstream Bun):
  PSS idle/warm, MCP-attached tree, allocator tournament, conditions.
- `THANK_YOU.md` — short bridge note to the maintainer (gratitude +
  standing contribution offer; AI drafting disclosed in the text itself).

## Before opening (owner review checklist)

- [ ] Read `PR_MESSAGE.md` for tone/scope; adjust ask (PR vs issue-first).
- [ ] Fill `[..]` placeholders: final integrated gate run id, smoke numbers.
- [ ] Decide delivery shape: PR from this fork vs a dbe2549-based branch
      containing only the port commits (cleaner for cherry-pick).
- [ ] Confirm the Rodin-only exclusions list matches what we want to give away.
