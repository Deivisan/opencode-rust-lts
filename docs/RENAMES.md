# Renames on `lts/2.5.1-pocoserver`

Everything user- or developer-facing on this branch says **PocoServer**. Compatibility
identifiers are untouched on purpose.

## Renamed

| What | From | To | Where |
|---|---|---|---|
| Product display name (`--version`, help, wizard, upgrade texts) | `OpenCode Rodin Rs` | `OpenCode PocoServer Rs` | `crates/ocd/src/cli/spec.rs:230` |
| Command token: usage lines, completions, ACP terminal-auth, shipped binary | `OpenCode-Rodin` | `PocoServer` | `crates/ocd/src/cli/spec.rs:233` |
| TUI splash wordmark beside the `OpenCode` block glyphs | `RODIN` | `POCOSERVER` | `crates/oc-tui/src/ui/view_helpers.rs:47,58,68` (and the 50-column centering in `app/tests.rs`) |
| Slash command label | `Atualizar o rodin` | `Atualizar o PocoServer` | `crates/oc-tui/src/app/commands.rs:281` |
| ACP sign-in method name/description | `Entrar com OpenCode Rodin Rs` | `Entrar com OpenCode PocoServer Rs` | `crates/ocd/src/acp.rs:1357` |
| Temp dirs | `opencode-rodin-plugin-add-*`, `opencode-rodin-upgrade-check-*` | `pocoserver-*` | `crates/ocd/src/commands/plugin.rs:502`, `crates/ocd/src/release.rs:629` |
| Shell completion assets (bash, zsh, fish, powershell) | generated for `OpenCode-Rodin` | generated for `PocoServer`; byte-identical to the new binary's `--completions` output | `crates/ocd/assets/completions/*` |
| Golden fixtures | `OpenCode-Rodin` strings | `PocoServer` | `crates/ocd/tests/golden/{cli,parse,wizard}.json` |
| CI | `release-rodin.yml`, `tournament-rodin.yml`, `test-rodin.yml` | `release-pocoserver.yml` (new, generic arm64 + glibc 2.17), `test-pocoserver.yml` (renamed); the two rodin-only workflows removed; `release.yml` no longer builds the `cortex-a725` arm64 asset on this branch | `.github/workflows/` |
| Docs | rodin-only repo README | banner pointing to `README-POCOSERVER.md`; `docs/POCOSERVER.md` added | root and `docs/` |

## Kept as-is (compatibility, do not rename)

- Command name `opencode` (the symlink every tool and the device already call) and the
  crate binary target `ocd`.
- Data and config paths: `~/.local/share/opencode`, `~/.config/opencode`, `opencode.db`,
  `OPENCODE_*` environment variables, the database schema, ACP protocol names, and every
  existing flag/subcommand.
- `oc_util::version::VERSION` stays `2.5.1` (user agent and protocol compatibility).
- `docs/LTS-RODIN.md`, `docs/STATE.md`, `docs/THERMAL.md`, the rest of `docs/` and
  `AGENTS.md`: they document the POCO X7 Pro (`rodin`) edition on `lts/2.5.1`. Renaming
  them here would describe hardware and tuning this branch does not ship.
- Historical code comments that referred to the "rodin fork" were renamed to
  "pocoserver fork"; no `rodin` string remains in `crates/` at all (verified with
  `grep -ri rodin crates`, zero hits).
