# Commit inventory — dbe2549..f9934a1 (75 commits)

Base upstream: `sphinxid/ocd@main` = `dbe2549` (2026-12-07, "Move to rsa 0.10", ocd v0.5.5).
Head: this fork's `lts/2.4.5` @ `f9934a1` (opencode 2.4.6 bump).

## Before the 2.4.6 port — earlier Rodin LTS work (not part of this PR) (26)

- `4ab54a4` ci: build linux-arm64 for Cortex-A725 (rodin) in Release
- `3e76580` docs: record rodin LTS research and on-device results
- `8ff62b1` ci: add rodin-only arm64 release workflow (dispatch, ~17min vs ~42min full pipeline)
- `e96ac04` ci: fix rodin workflow YAML (step name) and setup-node pin
- `0467e1e` ci(rodin): ship binary as OpenCode-Rodin (device edition)
- `860234b` ci(rodin): fix release-create glob for renamed asset
- `283f653` ci: add allocator tournament workflow (dispatch-only)
- `9e98b6b` ci(rodin): build in Arch Linux ARM chroot (device glibc)
- `12ba8ba` ci(rodin): keep rootfs filename so md5sum verification passes
- `64b3963` ci(rodin): public DNS in Arch chroot + populate pacman keyring
- `ac45d53` ci(rodin): Azure resolver + proc/dev mounts in Arch chroot
- `3c90bf5` ci: cache web-ui archive + cargo registry across runs
- `a15c3b7` ci(rodin): build in Arch Linux ARM container (device glibc)
- `600c093` ci(rodin): disable pacman sandbox in Arch container (landlock EPERM)
- `64f8d17` ci(rodin): insert pacman sandbox-off via awk + heredoc stdin build
- `33cb112` ci(rodin): avoid SIGPIPE from ldd|head under pipefail
- `6a5371c` docs(lts): allocator tournament results (mimalloc wins) + Arch glibc build
- `df00e70` feat(rodin): upstream-look thinking, OpenCode Rodin banner, tab close glyph
- `04b32c6` ci: add arm-only test workflow (dispatch)
- `325174b` ci: add arm-only test workflow (dispatch)
- `2a87707` feat(rodin): upstream-look thinking, OpenCode Rodin banner, tab close glyph
- `e542b90` test(rodin): fix busy-thinking delta + epilogue name expectations
- `7b10ddb` docs(lts): engrave v0.5.8 promotion (mimalloc + Arch glibc + uifix)
- `71eb21d` Merge rodin-uifix into lts/2.4.5 (rodin UI fix)
- `21f741e` Merge sphinxid/ocd main into lts/2.4.5 (rodin)
- `37b132a` docs(rodin): make the fork its own — README identity, upstream policy, touch ocd only where factual — process/docs

## The 2.4.6 port (da43c3b..f9934a1) (49)

- `da43c3b` docs(rodin): plan the 2.4.6 catch-up — four area reviews, batches F/T/P/C — process/docs
- `66aa8e2` feat(rodin): 2.4.6 foundation assets (F1+F3) — OpenAPI 207, 74 migrations
- `ff3a5f7` docs(rodin): operating rules for the 2.4.6 port — subagents write code, Actions builds — process/docs
- `6ed991d` feat(rodin): 2.4.6 flags/config (F2) — retire model_speeds, add codemode_repl/rich_media/machine_relays, server.pair policy
- `88353bb` docs(rodin): oc-config README — 2.4.6 flag registry — process/docs
- `869f67d` fix(rodin): foundation artifact providers gain audiences/defaultAudience + route count 207
- `3558b3f` docs(rodin): AGENTS.md — subagent model rule (muse-ember-1.1-free via Zen) + operating rules — process/docs
- `329d638` docs(rodin): owner memory — Muse Ember 1.1 Free runs the port (capabilities, limits, vs DeepSeek V4.1 Flash 1017) — process/docs
- `e7de4f1` fix(rodin): artifact Content gains omitted/source (2.4.6) + provider expectations
- `5ccdf3f` feat(rodin): T5 CLI — --server scheme inference + OSC7577_TOKEN scrub (2.4.6)
- `2790b96` feat(rodin): P1 wire fixes — Responses status, continuation invariant, decision descriptions, Google env chain, Dropbox MCP host (2.4.6)
- `1d3d276` fix(rodin): wire_2_4_3 expectations gain status completed (Actions 48109559103)
- `97c0cf7` fix(rodin): home_memory pending watermark, maintenance tag, head+tail cut (C3, 2.4.6)
- `80b9a54` feat(rodin): provider.go-access classification + TUI half (P6+T2, 2.4.6)
- `38c7a58` feat(rodin): ACP goal-change reporting (T4, 2.4.6)
- `a9cc476` fix(rodin): goal_meta helper lifetime in ACP goal test (Actions 48111147058)
- `6b4453b` feat(rodin): remote-access managed policy (F5+T5-2b, 2.4.6)
- `6d7479e` feat(rodin): media essence + A/V sniff/read/gate + compaction estimates (P2, 2.4.6)
- `21948a6` feat(rodin): automation model plumbing (F7, 2.4.6)
- `d958c35` fix(rodin): session/job settlement (C1, 2.4.6)
- `73db1b2` fix(rodin): drop coordinator-test mutex guard before await (Actions 48114238203)
- `41cca88` fix(rodin): sweep keep() retains idle/worker running jobs (test expectation)
- `cecda8a` fix(rodin): machines single-path hardening (C4, 2.4.6)
- `a6edc1e` fix(rodin): closed-machine test accepts dropped outbox (Ok(None))
- `a1076af` feat(rodin): media-limit recovery (P4, 2.4.6)
- `5624137` feat(rodin): artifact table store (F4, 2.4.6)
- `0051ae0` docs(rodin): modus operandi — pirâmide checkpoint-local→Actions, watchers, handoff DeepSeek→orquestrador — process/docs
- `09a19ca` feat(rodin): prompt hints setting, slash dedup, Go usage rows (T1, 2.4.6)
- `c3c9e97` feat(rodin): remove model_speeds from catalog (F8, 2.4.6)
- `9d403cc` feat(rodin): catalog snapshot 2.4.6 + compiled regen + KV cache v5 (P5)
- `2854337` feat(rodin): classify tool + automation model resolution/running (C5, 2.4.6)
- `9db06a1` fix(rodin): preserve configured model type through config overlay (C5)
- `8ae6b55` fix(rodin): gate the ChatGPT account-list load in its test (F8, run 48120617482)
- `41dae37` fix(rodin): express image/decision models via canonical providers in C5 tests (run 48123431757)
- `8c7bc2e` docs(rodin): confirma opencode-go/deepseek-v4.1-flash como modelo da sessão revisora — process/docs
- `5ef5881` docs(rodin): estado do port pós-revisão — vereditos, correções e pendências — process/docs
- `f91074d` fix(rodin): merge duplicated media_part test helper from P2×P4 fusion (gate 48132238445)
- `6431d83` docs(rodin): gate público verde 48133431006 — push único sincronizado em f91074d — process/docs
- `c485853` feat(rodin): image sniff/base64 validation + Pdf.needsPassword (P3, 2.4.6)
- `a66191b` fix(rodin): drop unused sha2::Digest import (P3)
- `4e15bc3` feat(rodin): session context usage/raw endpoints (F6, 2.4.6)
- `bef395d` fix(rodin): F6 compile — dedupe prompt_tokens, input_schema Value, to_llm_message key
- `5743000` feat(rodin): remove model_speeds from TUI (T3, 2.4.6)
- `f3778e1` build(rodin): bump upstream pin to v2.4.6 (9f37636) + rebuild plugin host (T6)
- `54b7436` fix(rodin): re-export GlobalPaths from context_usage (F6)
- `c8a02e8` fix(rodin): F6 empty-session test prepares raw with keep_text (mirrors per-call prepare)
- `27dae40` feat(rodin): rename user-visible ocd strings to OpenCode Rodin Rs (R1, issue #1) — **Rodin-only (naming)**
- `767aafd` fix(rodin): R1 goldens — about line display name, wizard erase counts, e2e expectation — **Rodin-only (naming)**
- `f9934a1` build(rodin): bump workspace to opencode 2.4.6 + version goldens/docs pins

