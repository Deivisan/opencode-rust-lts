> **This branch (`lts/2.5.1-pocoserver`) is the PocoServer edition for the POCO X5 5G.** It is not
> the rodin/X7 Pro build: the binary is generic aarch64 against glibc 2.17 and the product is named
> **OpenCode PocoServer Rs** (binary `PocoServer`). Build, install and verify:
> [README-POCOSERVER.md](README-POCOSERVER.md). Everything below describes the rodin edition on
> `lts/2.5.1`; its `-C target-cpu=cortex-a725` build is not produced from this branch.

# OpenCode Rodin

**OpenCode Rodin is Deivisan's LTS fork of [ocd](https://github.com/sphinxid/ocd) — [opencode](https://github.com/anomalyco/opencode)
v2, the terminal AI coding agent, rewritten in Rust — tuned for the POCO X7 Pro (codename `rodin`, Dimensity 8400-Ultra,
Cortex-A725).**
It has the same CLI, TUI, HTTP API, config files and data folders as opencode, and it starts faster and uses far less
memory. This repository is the day-to-day OpenCode of that device: upstream (ocd and opencode mainline) changes are
ported here and shipped as the `OpenCode-Rodin` binary — see [upstream policy](docs/UPSTREAM.md) and
[the rodin LTS notes](docs/LTS-RODIN.md).

- **Drop-in:** it reads your `opencode.json`, `.opencode/`, `~/.config/opencode`, sessions, credentials, plugins
  and `OPENCODE_*` variables. The binary ships as `OpenCode-Rodin` (the `opencode` name is kept as a symlink on the
  device); every `opencode`-named surface — data folders, config, database, `OPENCODE_*` env, HTTP headers — stays
  exactly as upstream so the official Android app and tooling keep working.
- **Up to date:** the single canonical branch, `lts/2.5.1` (the "2.5.1 rodin"), tracks opencode **2.5.1**
  (tag `v2.5.1`, commit `d98c6c1`) — release **v2.5.1-rodin.1** in preparation; the device runs
  `v2.4.6-rodin.2` until the new binary is installed (see [UPSTREAM.md](docs/UPSTREAM.md)) — and is compared
  against the official binary side by side ([how](docs/COMPATIBILITY.md#how-it-is-compared)). How new upstream
  commits land here: [docs/UPSTREAM.md](docs/UPSTREAM.md).
- **One self-contained binary:** TUI, server and web UI, built for ARMv9 (`-C target-cpu=cortex-a725`) with the
  `mimalloc` allocator — the tournament winner on-device (139 MiB retained after a burst vs 334 MiB for glibc).
- **Device host:** the background service (`serve --service`) is the product surface — one shared server (sessions, credentials, MCPs, permissions) serves every client on and off the device (TUI, WebUI, official Android app, OpenBot, ACP, other machines on the owner's trusted interfaces). Design, measured state and code-vs-goal gaps: [docs/HOST.md](docs/HOST.md). Proprietary single-device fork: no upstream PRs; `anomalyco/opencode` is the correctness source, `sphinxid/ocd` a source of parts ported selectively, and the Anomaly `cli-rs` a preview monitored as a future bridge until it consolidates.

> [!WARNING]
> OpenCode Rodin uses the **same data folder as opencode**: your real sessions and credentials, with the v2 database
> migrations applied. To try it without touching them, use the [sandbox](docs/USAGE.md#try-it-safely).

## Install

**On the POCO X7 Pro (`rodin`):** download the `opencode-rodin-*-linux-arm64.tar.gz` asset (Arch glibc, built for
Cortex-A725) from this repo's [Releases](https://github.com/Deivisan/opencode-rust-lts/releases), verify it against
`SHA256SUMS`, and install it as `OpenCode-Rodin`:

```sh
tar xzf opencode-rodin-<version>-linux-arm64.tar.gz
install -m755 opencode-rodin-<version>-linux-arm64/OpenCode-Rodin ~/.local/bin/OpenCode-Rodin
ln -sf OpenCode-Rodin ~/.local/bin/opencode   # the name every tool on the device already calls
```

Update by repeating the above; restart the background service with `opencode service restart` so it picks up the new
binary. Details and the measured experiments: **[docs/LTS-RODIN.md](docs/LTS-RODIN.md)**.

**Generic platforms (upstream ocd — not this fork's product):** the script below installs the latest
**upstream ocd** release as `~/.local/bin/ocd`. On the POCO X7 Pro, use the rodin build above instead
(see [UPSTREAM.md](docs/UPSTREAM.md)):

```sh
curl -fsSL https://raw.githubusercontent.com/sphinxid/ocd/main/scripts/install.sh | bash
```

No curl? Use `wget -qO- https://raw.githubusercontent.com/sphinxid/ocd/main/scripts/install.sh | bash`.
The script installs the latest ocd release for your system as `~/.local/bin/ocd` (no root needed).

| Platform | Supported |
|---|---|
| Linux x86_64 and ARM64 | glibc 2.17 or newer: RHEL/CentOS 7+, Ubuntu 14.04+, Debian 8+ (not Alpine/musl) |
| macOS | Apple silicon |
| Windows x86_64 | Download the `.zip` from [upstream Releases](https://github.com/sphinxid/ocd/releases) |

Installer options, manual installs and upgrading: **[docs/INSTALL.md](docs/INSTALL.md)**.

## Quick start

```sh
opencode auth login                       # sign in to a provider (or use /connect in the TUI)
opencode                                  # open the TUI in the current project
opencode run "explain this repo" -m provider/model
opencode serve                            # HTTP API and web UI in the foreground
opencode --help
```

(`opencode` here is the `OpenCode-Rodin` binary; the crate still builds a binary named `ocd` — see the branding
phases in [docs/UPSTREAM.md](docs/UPSTREAM.md).)

The TUI starts a background server that keeps running after you quit, like upstream's, so later runs connect
instantly. Manage it with `opencode service status|stop|restart`, or run `opencode --standalone` to skip it. More in
**[docs/USAGE.md](docs/USAGE.md)**.

## Speed and size

Linux x86_64, the official opencode 2.4.5 release binary and the ocd v0.5.5 release binary, the same mock model and
isolated folders; medians of 9 runs (5 server starts), measured 2026-12-07:

| Measure | opencode 2.4.5 | ocd v0.5.5 |
|---|---:|---:|
| `run` with one tool call | 2.07 s | **0.71 s** |
| Server ready after start | 383 ms | **79 ms** |
| Idle server memory | 141 MB | **35 MB** |
| Peak memory during `run` | 298 MB | **245 MB** |
| Binary size (web UI included) | 272 MB | **113 MB** |

On the POCO X7 Pro itself (Dimensity 8400-Ultra, sandbox folders, 2026-12-07/08): server ready in 31–181 ms,
**32.6 MiB PSS idle** (115 MiB warm, after the first session) against 282–316 MiB for the Bun upstream, and a
139 MiB retained PSS after a burst with `mimalloc` against 334 MiB with the system allocator. Full numbers and
method: **[docs/LTS-RODIN.md](docs/LTS-RODIN.md)**.

## Compatibility at a glance

| Status | Areas |
|---|---|
| ✅ **Same as upstream** | Sessions and history, the agent loop, permissions, built-in tools, Code Mode, agents/commands/skills, config and policies, all chat providers and sign-in methods (API keys, OAuth, ChatGPT, GitHub Copilot, Azure, AWS and Google cloud credentials, the Claude Agent provider), MCP servers, server plugins and AI SDK packages, the editor integration (ACP), the full TUI (Markdown math and Mermaid diagrams included) and `ocd mini`, web UI, HTTP API (207 operations / 598 schemas), `/goal`, session warming, background compaction, background service, push notifications for the mobile apps, git and worktrees, Mercurial, the desktop browser attachment, `--wizard`, v1 history import, and the opt-in features of 2.4.3–2.4.6 (full Code Mode, Code Mode agents, MCP skills, home memory, SQLite FTS and others) |
| 🟡 **Small differences** | Plugins run in a Bun helper that is downloaded on first use; a few error texts; code-block colours in `ocd mini`; the whole user interface (TUI, mini and CLI) is in PT-BR (rodin) — command/flag names stay as upstream |
| ⛔ **Not yet** | TUI plugins, speech models, machines beyond HTTP and WebSocket (iroh, peer links), resuming a Code Mode script after a restart, a few other experimental features |
| ✨ **Different on purpose** | A working status line in the TUI, `upgrade` still points at upstream ocd releases (branding phase 1 pending in [UPSTREAM.md](docs/UPSTREAM.md)) and is blocked on the device (`ocup`) |

364 of 380 side-by-side scenarios produce identical output against opencode 2.4.5 (measured during the 2.4.5
catch-up, 2026-12-06; the 2.4.6 cycle was verified by prioritized review sampling plus the rodin gates — see
[docs/LTS-RODIN.md](docs/LTS-RODIN.md) and [docs/STATE.md](docs/STATE.md)); the others differ by the renames,
timing, event order and the random push notification key. Details: **[docs/COMPATIBILITY.md](docs/COMPATIBILITY.md)**.

GitHub Actions carries this fork (all rodin workflows are manual `workflow_dispatch`: `test-rodin.yml` gate,
`release-rodin.yml` release by tag input, `tournament-rodin.yml` for on-device A/B experiments):
`release-rodin.yml` builds the Arch-glibc, Cortex-A725 binary inside an
Arch Linux ARM container (the device's glibc) and `test-rodin.yml` runs the test suite on ARM runners; the
side-by-side comparison with upstream runs on Linux x86_64.

## Build from source

```sh
git clone https://github.com/Deivisan/opencode-rust-lts.git && cd opencode-rust-lts
git checkout lts/2.5.1                # the single canonical branch ("2.5.1 rodin")
cargo build --release -p ocd          # needs Rust 1.88+ and a C compiler; the crate is still named ocd
./target/release/ocd --version        # OpenCode Rodin Rs v2.5.1+<sha> (opencode 2.5.1)
```

For the device itself, prefer the Actions build (`release-rodin.yml`, Arch glibc + Cortex-A725 + mimalloc) over a
generic local release build — see **[docs/LTS-RODIN.md](docs/LTS-RODIN.md)**.

Web UI, version stamping, tests and releases: **[docs/BUILDING.md](docs/BUILDING.md)**.

## Documentation

| Guide | What's in it |
|---|---|
| [Device host](docs/HOST.md) | The product design: one `serve --service` hosts the device for every client; auth, interfaces, measured state, code-vs-goal gaps |
| [Install and upgrade](docs/INSTALL.md) | Installer options, release files, manual install, `ocd upgrade` and update checks |
| [Using OpenCode Rodin](docs/USAGE.md) | Commands, the background service, sandbox, environment variables, certificates, troubleshooting |
| [Upstream policy](docs/UPSTREAM.md) | Remotes, pins, how ocd/opencode updates land here, and the Rodin branding phases |
| [Compatibility](docs/COMPATIBILITY.md) | What matches upstream, what differs and what's missing, and how it's compared |
| [Building and contributing](docs/BUILDING.md) | Building, web UI, testing, releases, repository layout |
| [Parity results](docs/PARITY.md) | The side-by-side comparison with upstream, scenario by scenario |
| [Porting rules](docs/PORTING.md) and [state](docs/STATE.md) | How the port is done, and where it stands |

## License

MIT, see [LICENSE](LICENSE). OpenCode Rodin is a derivative of ocd, which is a derivative of opencode (also
MIT-licensed, copyright opencode), see [LICENSE-opencode](LICENSE-opencode).
