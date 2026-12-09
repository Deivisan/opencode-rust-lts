# Migration notes — opencode 2.4.5 → 2.4.6 (ocd Rust port)

How the fork ported 186 upstream commits (`891bb1b` → `9f37636`, +64084/−18020
incl. site/docs/tests) in atomic, individually-gated batches. Full plan,
per-area triage and batch table: `docs/UPGRADE-2.4.6.md` on `lts/2.4.5`.

## Method

1. Four read-only area reviews of the tree diff (foundation, core/Code Mode,
   providers/MCP, TUI/CLI/ACP/web) classified every change; `packages/cli-rs`
   (unshipped experiment) out of scope except where a TS twin exists.
2. Batches F/T/P/C (see COMMITS.md subjects) implemented in dependency order:
   foundation wave (assets/codegen/flags/DB) → small independents →
   artifact/policy/media → speeds removal + catalog → web rebuild last.
3. One worktree + one branch per batch; CI (`test-rodin.yml`, ARM runner)
   per batch branch as judge; integration onto `lts/2.4.5` by cherry-pick
   with conflict resolution favoring the semantically-subsuming side,
   always re-checked in the upstream source.
4. Verification pyramid: `rustfmt` parse-check → local `cargo check` only
   for measured light crates (`oc-util`, `oc-tools`, `oc-tui`, `oc-config`,
   `oc-ai`; never `oc-core`, thermal rule) → Actions as final gate.

## Upstream commits worth knowing (highlights)

- `e1ab2c8` session context usage/raw endpoints — ported as pure core module
  (`context_usage.rs` + classify split mirroring upstream) + backend overrides.
- `bf67184` image magic-byte sniff + base64 validation; `57f28ac`
  `Pdf.needsPassword` (R2–R6, AES-256 hardened) — ported with upstream PDF
  fixtures; `Pdf` lives in `oc-util` (crypto deps already present there).
- `95389f6` `model_speeds` removal — catalog (F8/P5), config registry (F2)
  and TUI selector (T3) all deleted; persisted prefs tolerate legacy keys.
- `a099236` media-limit recovery; P2×P4 conflict resolved to upstream
  `boundMedia`/`measureMedia` shape (base A/V budget 30 MiB/2 + learned caps).
- `8688d2f` Code Mode REPL + suspend producer — **deferred** (C7): the
  producer only fires for opt-in `full_codemode` (off in release); C1 ports
  every consumer-side fix so observable behavior is interrupted-but-reported.
- `7556739` artifact 404 `ProviderNotFoundError`; `2345def` remote-access
  policy (`experimental.server.pair`).

## Verified evidence (Actions, ubuntu-22.04-arm, test-rodin)

- Integrated pre-push gate: `48133431006` success (2026-12-08).
- Per-batch greens include P3 `48141976772`, F6 `48149203798`,
  T3 `48149211423`, T6 `48149219945` (+ `plugin-host 48145354084`),
  R1 renames `48154581143`. Final integrated gate `48160424699` and version-bump gate `48165029098`
green; release builds `48189262989` (rodin) + `48189263186` (full) for tag `v2.4.6` (same commit first released as `v0.5.9`, then renamed to opencode-version naming). On-device smoke
(sandbox serve + session CRUD + context-usage/raw on the release
binary): all OK; warm PSS at parity vs v0.5.8, cold idle/startup heavier
— numbers and caveat in BENCHMARKS.md.

## Known divergences (documented, deliberate or pre-existing)

- `Artifact::get` snapshot/live merge for provider *plugins* is deferred
  with C6 (local/Console providers return the full set, so observable
  behavior matches today).
- Session-context read uses the local history loader (skips undecodable
  rows with a warning) instead of propagating `MessageDecodeError`
  (matches this codebase's `session.context` behavior).
- Mentioned-media dedupe in context usage counts pdf/A-V duplicates that
  upstream drops (mirrors the existing local `lower` predicate; pre-existing).
- `isValidBase64` uses ASCII whitespace (JS `\s` also matches NBSP/FEFF).
- Warm REPL caps deferred with C7 would need device-appropriate limits
  well below upstream's 64 sessions/256 MiB if ever built here.
