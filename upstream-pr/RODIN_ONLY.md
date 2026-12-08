# Rodin-only — exclude or adapt before merging upstream

Everything in `dbe2549..f9934a1` NOT listed in COMMITS.md's port section,
plus the items below inside port-era commits. If cherry-picking, drop or
adapt these; the rest is the straight 2.4.6 port.

## Pre-port Rodin LTS work (all of COMMITS.md section 1, 26 commits)

- Allocator tournament + mimalloc default; Arch Linux ARM chroot release
  builds (device glibc), `tournament-rodin.yml`, `test-rodin.yml`,
  `release-rodin.yml` workflows; Cortex-A725 `-C target-cpu` flags;
  binary shipped as `OpenCode-Rodin` inside `opencode-rodin-*` tarballs.
- UI identity (**fork-only by design — do not cherry-pick**): "OpenCode Rodin"
  banner, upstream-look thinking rows, tab `×` glyph (commits
  `2a87707`/`df00e70`, the uifix merge `71eb21d`, and its test follow-up
  `e542b90`). These are the fork owner's visual modifications for his own
  device; upstream's look and feel are the maintainer's own taste and stay
  untouched by this offer.
- `docs/LTS-RODIN.md`, fork README identity, `AGENTS.md` owner/operator
  rules, `docs/MODUS-OPERANDI.md`, `docs/prompts/*` handoff prompts.

## Inside the port range — drop/adapt

- **R1 renames** (`27dae40`, `767aafd`): user-visible strings become
  "OpenCode Rodin Rs" / token `OpenCode-Rodin` (completions assets,
  `--version`, wizard, release prose, goldens). Upstream should keep
  `ocd` — revert these two commits wholesale on cherry-pick.
- **Bump commit** (`f9934a1`): version strings/docs of *this fork's*
  pins; the functional part is `Cargo.toml` workspace `2.4.5 → 2.4.6`
  plus version goldens — keep those, adapt docs lines as needed.
- **Process docs commits** (`docs(rodin): ...` in COMMITS.md): port
  operating rules, reviewer/orchestrator handoffs, owner memory —
  reference only, drop.
- **Release plumbing**: `release-rodin.yml`/`tournament-rodin.yml` pin
  bumps ride along in T6 (`f3778e1`); upstream-relevant pin files are
  `release.yml` + `release-glibc2.17.yml` (same commit — cherry-pick
  will carry the rodin files too; simply drop those two files).
- **Updater quirk (pre-existing, unchanged by the port)**: `release.rs`
  still polls `sphinxid/ocd` releases (`API` const) while this fork
  publishes Rodin builds under `Deivisan/opencode-rust-lts`. Flagging
  for honesty; upstream needs no change here.
