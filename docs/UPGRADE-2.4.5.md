# Catching up with opencode 2.4.5

[← Compatibility](COMPATIBILITY.md)

Status: done (2026-12-07); ocd now reports 2.4.5, and its releases, web UI and plugin helper are built from the
`v2.4.5` tag (commit `891bb1b`). Before, ocd tracked opencode 2.4.3 ([UPGRADE-2.4.3.md](UPGRADE-2.4.3.md)).
Upstream released 2.4.4 (commit `5b84793`) on Dec 2 and 2.4.5 (commit `891bb1b`) on Dec 4.

How it was planned: six read-only reviews of the tree diff `v2.4.3..v2.4.5` (436 commits), one each for core, Code
Mode and automations, providers and MCP, the TUI and CLI, machines and the rest, and the Code Mode language
(psychoscript 0.3.0 → 0.11.0, read from the npm packages). Items two reviews both found are counted once. This time
the opt-in features are ported in the same catch-up: the ones 2.4.1 and 2.4.3 left, and the new ones. Upstream's
own Rust client (`packages/cli-rs`) is still not shipped in a release (it has its own `cli-rs-v*` prerelease
workflow and no tags), so it stays out of scope. Anything that opens a non-HTTP path (iroh, QUIC, peer links) or
posts to a real push relay is excluded whatever the flag.

## What changes upstream

- **Database**: 5 migrations (65 → 70): a `blob_v2` catalog that adopts, SHA-256s and hard-links the existing blob
  files, `session_inbox.wake_on_restart`, and a `(parent_id, time_updated)` index.
- **API**: 195 → 205 operations and 561 → 579 schemas, none removed. Blob routes rebuilt (`list`, `create`,
  `content` with ranges and ETags, `update`, `remove`; `get` now returns JSON), `automation.run`, 4 machine routes
  (403 in a release build), one new durable event `session.tool.durable`.
- **Flags**: `recommended_api` removed (its behaviour is now the default: 29 Gemini models move to the
  `interactions` API); `google_ai_plan` added as local-only, so never on in a release build. No new Code Mode flags.
- **Code Mode language**: psychoscript 0.11.0. Failures read like Node's uncaught errors (`Type: msg` with
  `at name (<program>:L:C)` frames), real `ArrayBuffer` and `DataView`, number arrays sort by value, value depth 256,
  function source text from `toString`, and about ten smaller changes.
- **Code Mode and automations**: the catalog lists only namespaces and pinned tools (every Code Mode prompt with
  unpinned tools changes), `// @input:` blocks in every mode, exact search matches, `automation.run`, automations
  confined to the local environment. The suspend/resume work is behind `full_codemode` and never resumes anything
  in a release build (only tests write snapshots), so ocd needs no interpreter snapshot codec.
- **Session and tools**: blob store v2, parent wakes that survive a restart, a failing tool stopping its siblings,
  live streamed text in message reads, the newest session's model as the default, shell output that keeps both ends
  (`fullOutputPath`, `(no output, exit code 0)`), ripgrep 16.0.0, policy actions `experimental.tool.auto` and
  `experimental.permission.save`, `.opencode` inside the global config folder, plugin session forms, `http.request`
  hooks that answer a request, plugin push hooks, server auth hardening; 2.4.3's unarchive-on-prompt is reverted.
- **Providers and MCP**: MCP resilience on by default (saved tool lists for 30 days, reconnect with backoff, "may
  already have run" for lost replies), thinking blocks replayed exactly as streamed with a `requireSignature` retry,
  new route labels and content-filter text, the ChatGPT and OpenRouter account model lists, sign-in revokes. Most of
  the `packages/ai` rewrite is a TypeScript reshuffle with the same wire bytes and needs no port.
- **TUI and CLI**: Markdown math rendered by a built-in `opencode.latex` plugin, finding sessions by ID, redo after
  undo, client store fixes, `-p` for `--prompt`, `run` waiting for Code Mode jobs, `opencode api` streaming,
  approval policies honouring `metadata.required`, OpenTUI 0.9.13 (nothing ocd draws changes).
- **Machines** (flag `machines`, off in release): file routes with signed ticket URLs, `/api/shell` on a machine,
  copy/move through the server, a worker update call. Still no worker in the repo; the wire protocol is still 3.

## Batches

On by default:

| # | Batch | Days |
|---|---|---|
| S0 | Foundation: flags, OpenAPI 205/579, the 5 migrations, plugin ids (`opencode.tool.cancel`, `google-ai-plan`), the agent rule removal, the unarchive revert, 409s, `agents.title.model`, the 4 machine routes answering as release, server auth hardening, download headers | 3.5 |
| S1 | Blob store v2 | 2 |
| S2 | Session correctness (11 fixes) | 4 |
| S3 | Tools, policy and plugins: shell output, ripgrep 16, policy actions, config folders, Windows path case, worktrees, plugin session forms, `http.request` responses, plugin push hooks, `/api/shell` 503 | 6.5 |
| S4 | Code Mode surface and automations: catalog, input blocks, search, value depth, `automation.run`, confinement, PTY handoff cache, durable event schema; a re-recorded corpus | 5.5 |
| S5 | Providers: AI wire (recommended API, thinking signatures, labels, content filter, baseURL rule), catalog and auth (account model lists, revokes), `contextTokens`; re-recorded Gemini scenarios | 9 |
| S6 | MCP: resilience, lost replies, the small OAuth/session fixes | 8.75 |
| S7 | TUI, CLI and ACP | 4.75 |
| S8 | Code Mode language (psychoscript 0.11.0) and its corpora | 15 |

Opt-in (ported now; each stays off unless its flag is on, as in a release build):

| # | Batch | Days |
|---|---|---|
| S9 | `full_codemode`: execute as jobs with `timeout`/`background`, the `Bun` global, durable execute and durable direct tool calls (without snapshots), restart cleanup, the snapshot sweep, the `cancel` tool, `run` waiting, automation shell timeouts, 2.4.1's leftovers | 18 |
| S10 | `codemode_agents`: `agent()`, `agent.start()` workers, `llm()`, JSON Schema structured output (after S9) | 11.5 |
| S11 | Core: `sqlite_fts`, `home_memory`, `project_overlay`, `compaction_jobs`, Console watches and artifacts | 10 |
| S12 | `mcp_skills` and `model_speeds` (after S6) | 8.75 |
| S13 | TUI: find in session, TUI tools | 5 |
| S14 | `browser_stream_tunnel` | 4.5 |
| S15 | Machines, the HTTP parts only (`machines`): identity, joins and invites, the WebSocket link with its Noise XX handshake, the machines service, the driver, an environment layer so the file and shell tools can act on a machine, the `cd` tool and machine instructions, file routes with signed tickets, `/api/shell` on a machine, copy/move between this server and a machine; tested against a stand-in worker on loopback, since upstream ships none | 31 |

TUI rendering (decided 2026-12-05):

| # | Batch | Days |
|---|---|---|
| S16 | Markdown math (upstream's built-in `opencode.latex`, on by default) and Mermaid diagrams fitted to the Markdown width (a gap since before 2.4) | 22.5 |

Last: S17, the release batch: version 2.4.5, the web UI and plugin helper rebuilt from v2.4.5, side-by-side checks,
docs. 4.5 days.

About 63 days on by default, 22.5 for TUI rendering, 58 opt-in and 31 for machines: about 175 in all. S15, S16, S8
and S9 are half of it.

Order: S0; then S1, S2 and S5 side by side, with S8 started alongside (it stays inside the interpreter); then S3,
S4 and S6 (S4 re-records the Code Mode corpus before S8 records 0.11's); then S7; then the opt-in batches, S9 before
S10 and S6 before S12, and S9 before S15 (machines reuse the run and job plumbing); S16 alongside any of them (it
stays in the TUI); S8's corpus last among the language work; then S17.

Excluded: iroh (QUIC/UDP) and peer links (copy/move between two machines, port forwards), worker pull mode, real push relays,
the worker's self-update, `google_ai_plan` (local-only), interpreter suspend/resume (unreachable in 2.4.5; 30–45
days if upstream wires it up).

## Checks

Filled in as batches land.

- **S0 and S1** (done): the flag registry follows 2.4.5 (`recommended_api` gone, `google_ai_plan` local-only and so
  never on, three descriptions reworded). The 5 migrations apply (70); an upgrade gives each file the old store wrote
  a `blob_v2` row, names it by its SHA-256 (hard-linked, copied where links fail), drops the old names and the table,
  and the schema matches a database the 2.4.5 binary made and one it migrated. The OpenAPI document is regenerated
  (205 operations, 579 schemas). The 4 machine routes answer as a release build: 403, with a file read refused for
  missing auth (401) before its ticket is looked at. `automation.run` is wired: an active timer automation runs once
  now through its normal action, without moving its schedule (a paused one is a 400, an event one runs only when its
  event arrives); the rest of its 2.4.5 behaviour comes with S4. The built-in plugin list has
  `opencode.provider.google-ai-plan` and `opencode.tool.cancel` (104), the default agent no longer asks before a
  versioned skill, prompt, command, skill and shell no longer unarchive a session, an import whose message IDs repeat
  or already exist and a permission request whose ID is pending are 409s, the config patch sets and clears
  `agents.title.model` (keeping comments and siblings, and writing an empty title over a legacy `small_model`), the
  server's auth exemptions and file download headers follow 2.4.5, `ocd machine list` shows a worker's version and
  `ocd machine update` asks workers to update (help, completions and errors captured from the 2.4.5 binary). Blob
  store v2: create (streamed, its session checked when given), list (newest first, by session and MIME prefix,
  base64url cursors both ways), get, content (ranges, `If-Range`, `If-None-Match`, `immutable` caching, a sandboxing
  CSP), patch (name, metadata of at most 100 KB) and delete, one file per hash shared by blobs with the same bytes and
  removed with the last of them, no 7-day sweep, generated videos labelled with their session and name. Upstream's
  blob store, migration, config patch, permission and import tests are ported. Side by side with the 2.4.5 binary
  (56 requests over blobs, machine routes, `automation.run`, duplicate permission and import IDs, the config patch and
  health): all 56 identical once the two runs' folder names are allowed for. Left to later batches: agents a plugin
  adds still ask before a versioned skill until the plugin helper is rebuilt (S17); `-p` and the other CLI changes
  (S7); the rest of `automation.run` (S4); `session.tool.durable` is in the event list but nothing emits it yet (S4,
  S9); machines themselves (S15).
- **S2** (done): session correctness, 11 fixes. A report delivered to a parent marks its notice to wake the parent
  after a restart (`session_inbox.wake_on_restart`); the parent's terminal retires the marks of what it already took,
  a user's stop retires them all, and the next start wakes the sessions still marked. A turn a restart interrupted
  continues with only steers reachable, so prompts queued meanwhile wait for its end. An assistant whose step never
  published a terminal settles with the execution (and at resume), a late `step.failed` leaves a finished step alone,
  and provider data the publisher rejects (a repeated tool start once input began, a renamed call) settles the
  assistant with that defect and is no longer retried; a repeated start before any input is ignored. The first tool
  call to fail (a decline, an interruption, a defect) stops its siblings, and a decline stops the execution as the
  user's stop, so it settles as interrupted and releases its claim instead of resuming after a restart. A
  content-filter finish goes through the retry policy and hooks as a `ContentPolicyError` (the error texts stay as
  they are until S5). A committed revert re-derives the idle summary from the newest terminal message left. An idle
  session moves at once (closing its model transport) instead of through the inbox. Deleting a session, or moving it
  to another location, cancels its pending forms and rejects its permission requests. Message reads overlay the text
  streamed so far onto the open text part. A manual rename during title generation wins, even one that keeps the
  same text. Without a configured model, the default is the model of the newest unarchived top-level session across
  projects, and a session without a model stays on the model its last step ran on. Upstream's tests ported:
  session-live-text, the catalog's default-model test, the projector's two revert-summary tests, the restart cases
  for a user stop retiring a report wake, recovering a parent wake after acknowledgement and a queued prompt parked
  through a continued turn, and the session-move changes; focused tests cover the rest. Side by side with the 2.4.5
  binary (new `session245` group): a message read mid-stream (list and single message) and the delete/move
  settlement are identical; the default model is identical after every session change, and differs only before any
  session has a model, where the first available free OpenCode model comes from the bundled catalog (S5, S17). Left:
  the client and TUI store halves of the live-text and title changes (S7).
- **S4** (done): the Code Mode catalog shows only namespace lines and pinned listings (an inline budget of 0, #68086),
  and a catalog of only pinned tools is complete, so the system prompt now reads `automation (5 tools, none shown)` as
  2.4.5's does. Given a budget, selection skips a listing that does not fit and goes on round-robin (#67441), and an
  update restates a new namespace with the summary's own selection, adding tools to existing namespaces within the
  1 000-token budget only while the catalog is partial (#67483). `search` with a tool's exact path or call returns that
  tool alone, whatever the offset (#67470). Input blocks (`// @input: name <<'TAG'` … `TAG`, #67579, #68369, #67627)
  work in every mode, automation code included: the blocks are bound as raw strings in `inputs`, blank lines keep the
  program's line numbers, and a duplicate name, an unclosed block or a program line equal to a block's tag fails with
  2.4.5's diagnostics. `fetch`'s display uppercases the method (#68313, part). The persistent-PTY handoff route shares
  one run, cached for 120 s, and a failure or `persistentPty.shutdown` starts it over (#68329, route part). The durable
  event schema has `session.tool.durable` and a running tool's `data`, projected as 2.4.5 does (only S9 emits it).
  Automations: `automation.run` follows 2.4.5 in full (a manual run of an `at` leaves it due unless a code result says
  `done`); the scheduler logs a failed pass and tries again after its 30 s sleep instead of stopping (#68145); a session
  in a workspace environment cannot create automations, is not offered the automation tools or `/automation`, and a
  shell or code action whose session moved into one pauses with 2.4.5's reason (#67211, #67632). The `eq_op` in
  `stdlib/math.rs` is gone (same IEEE operation). Upstream's tests ported: catalog (the golden re-recorded from the
  2.4.5 source, 35 summaries and 306 updates), instructions, codemode-input-blocks, codemode's exact search,
  automation (#68145, runNow), tool-automation and automation-shell (the workspace pause), and the projector's durable
  data. Side by side with the 2.4.5 binary: `providers245`, `wire241`, `providers243` and `clientmcp231`, 16
  scenarios, are now all identical, among them those S5 and S6 left differing in the catalog line. `automation`,
  `codemode230`, `codemode231`, `providers231`, `auth230`, `mcp241`, `mcpopt231` and `mcp245`, 33 scenarios, give 32
  identical. `automation_command` differs as it did before this batch: the harness waits for idle from the first
  turn's terminal, and the debug build has not finished the automation's turn within the 1 s settle. The 5 `fcm231`
  scenarios differ in what S9 adds (durable execute, `cancel`, the background notice). Left: the shell tool's
  `handoffPrepared(id)` (#68329, oc-tools), the skill's `api/automation.md` (ocd ships no skill API files), parsing
  before a job starts and reading the handoff signal (S9).
- **S5** (done): the AI wire follows 2.4.5. A model's models.dev `recommended_api` is its route when ocd has that
  protocol (not on Google Vertex), and its variants come with it. Thinking a gateway streams with an empty signature
  goes back with `signature: ""`. Once a route rejects it, the step is resent without it, and that route requires
  signatures from then on (`compatibility.requireSignature`). Error texts name the API (`google/interactions`,
  `openai/chat-completions`). A content-filter finish carries the provider's detail. NewAPI's
  `sensitive_words_detected` 500 counts as content policy. An OpenAI-compatible model of any kind needs a base URL.
  MiniMax video runs on `/v2` only, with Hailuo v1 removed. Interactions has `system_input`, dormant as upstream has
  it. A server-side fallback reports the context tokens of the attempt that answered, and usage is priced from the
  billed tokens and stored at context size. Gemini and DeepSeek models wait 10 minutes for headers. The catalog
  follows too. The Sign in with ChatGPT (token sharing) account's own `/models` list narrows `openai`, and so do the
  speeds it offers. OpenRouter's `/models/user` narrows `openrouter` and keeps configured models; it refreshes when
  the configured key or base URL changes and falls back to the whole catalog when the call fails. The disabled-models
  list is gone. Removing a GitLab, xAI or DigitalOcean sign-in revokes its token. A declined browser sign-in shows the
  "Authorization cancelled" page. An empty models.dev catalog is ignored, and `If-None-Match` is sent only when a
  digest is stored. Shared-cache freshness counts from delivery, and refresh timers wait for the load. Both SAP AI
  Core packages build their own URL. The local agent CLI shows its limit reset in local time. Upstream's tests are
  ported (wire fixtures as bytes, revokes, the cancelled page, models.dev refreshes, account lists and OpenRouter
  against a mock on 127.0.0.1, the slow shared-cache load, the thinking-signature retry). Side by side with the 2.4.5
  binary, in the new `providers245` group (5 scenarios) and the rerun `wire241`, `providers243`, `providers231` and
  `auth230` groups (16), 21 in all: 11 are identical, among them the Gemini routes and the thinking-signature retry.
  The 10 that differ, differ only in the Code Mode catalog line of the system prompt (`automation (5 tools, none
  shown)`), which is S4's. Their error texts, request bodies and events match. Left: oc-mcp's cancelled page (S6), the
  AI SDK host's family timeout and the snapshot refresh (S17), Interactions tool updates (core sends none).
- **S6** (done): MCP resilience is on, as in 2.4.5. Each server saves the tools and instructions it lists (KV rows
  `mcp/tools/<sha256>`, pruned once per process after 30 days) and offers them from the next start before it connects.
  A server that drops, fails to reconnect, needs a sign-in or whose session expired keeps its last tools;
  `mcp.tools.changed` and `mcp.skills.changed` fire when they appear or vanish. A call, prompt, resource read or event
  subscription reconnects it after a backoff (1 s doubling to 10 s). A server that never connected retries from the
  step loop (2 s·4ⁿ, six times) without holding a step. One that isn't there (missing command, 404/410) is not
  retried and loses its saved tools. A credential switch swaps to the new account's saved tools. A call cut off by our
  own reconnect, or whose reply stream ended unresumed, fails saying it may already have run; one an expiry refused is
  sent again. Also: a 400 `No valid session ID provided` is an expired session, a 401 at connect after a refresh (or
  to the `auto` probe) needs a sign-in, a rejected refresh ahead of expiry keeps the login, the modern list-change
  listen is reopened with backoff, and attached clients' instructions replace a configured server's of the same
  name. Stdio close already didn't wait for a spawn (ocd spawns synchronously). Upstream's resilience, cache, quirk
  rows, list-changed, attach, events and OAuth tests are ported (`tests/resilience.rs` and others). Side by side with
  the 2.4.5 binary: the new `mcp245` group (drop, saved tools across a restart, 400 session quirk with a probe 401)
  identical, and the earlier MCP groups 20 of 21 (the other differs only in which Code Mode tools the catalog
  shows, S4's change). Left for S12: `mcp_skills` (skills are saved and retained as an
  empty list until then).
- **S3** (done): tools, policy and plugins. Shell output keeps the first and last lines of a long result with a note
  naming the cut part and its size, an empty result reads `(no output, exit code N)` to the model, the structured
  output's `outputPath` is `fullOutputPath`, and a command evicted past 25 keeps its output file. ripgrep 16.0.0 with
  its hashes (the musl build on musl arm64), downloaded into `<bin>/ripgrep/16.0.0/` through private folders and a
  temporary file, `OPENCODE_RIPGREP_PATH` honoured; an rg already there goes on the shell tool's PATH, and the shell
  never downloads one. Input repair renames a shell `cwd` to `workdir`, a denial keeps the policy's reason or the
  user's feedback, a `tool.execute.after` hook's plain error is normalized, and write takes the file lock like edit.
  The policy actions `experimental.tool.auto` (a deny asks every time with `metadata.required`, no Allow always, and
  denies when nobody is present) and `experimental.permission.save` (a deny neither saves nor replays approvals);
  `tool.use` is decided in the evaluation. File rules ignore case for Windows paths on any host and never for a POSIX
  workspace sandbox, other actions only on Windows, and the wildcard's case flag overrides the Windows default; a
  project-relative resource whose first segment is reserved (`local:`, `wrk_…:`) stays escaped with machines off. The
  global config folder as cwd reads its own nested `.opencode` only. The automation scheduler logs a failed iteration
  and tries again; a worktree whose start command fails is rolled back, one whose project checkout is gone needs a
  forced removal, and refresh still prunes rows that are gone; shared cache freshness counts from delivery. Plugins
  get `ctx.session.form` and `ctx.experimental.push.{hook,send,clear}`; `push.send` hooks also run on OpenCode's own
  notifications (a clear while one runs stops the send); an `http.request` hook may answer with `response`, which skips
  the provider on the native and AI SDK routes while `http.response` still runs (the plugin helper is rebuilt). A
  phone registers with any https callback URL without credentials. `POST /api/shell` resolves its cwd like a file
  path and answers 503 `{service: "shell"}` when the command can't start. `Patch.derive` keeps a trailing blank line.
  Upstream's case-rule, push registration, policy and worktree cases are ported; focused tests cover the rest (push
  hooks through the local mock relay only). Side by side with the 2.4.5 binary (new `tools245` group): 4 of 4
  identical; `push243` differs only by the random server key of the URLs now accepted. Left: shell `retain` (full
  Code Mode only); promise-plugin adapters for forms and push (S17); `run --auto` and the ACP filter (S7); the
  provider refresh loop (S5); a stream cut on the AI SDK route settles as interrupted instead of being retried, a gap
  S2 exposed in oc-ai (S5).
- **S7** (done): TUI, CLI and ACP. An Esc armed during one run no longer interrupts the next: it clears when the run
  stops and on submit, clear or stash. `/redo` and the revert banner's redo take back the prompt text an undo put into
  the composer or a draft, keeping text typed after it. `#7` attaches one line (`#7-` to the end), a pasted `C:\…`
  path maps to `/mnt/c/…` off Windows, the background picker opens on Subagents first, the command palette, the
  session list and the Open dialog find a session by ID (`ses_…` over 20 characters or `@session:`; the palette shows
  a "Session · project" row, fetching an unloaded session, and the list puts the exact match first, a child too), the
  Connect dialog matches integration IDs (and Google AI Plan sorts third), and the prompt metadata no longer falls
  back to the provider name's last word. Auto-accept leaves `metadata.required` requests to the user. The client store
  ignores deltas for a part first seen mid-stream until it ends and clears a completed assistant's retry on the next
  step. CLI: `-p` for `--prompt`, `serve --port` checked to 0–65535 while parsing, `ocd api` streams each chunk and stops
  once stdout closes, a stop signal while `run` waits on stdin exits at once without sending anything, `run --auto`
  rejects required requests, `run`'s cancel cancels Code Mode jobs through the job API and waits for them, and the
  machine command's loopback check follows `isLoopback`. The web UI's CSP allows `blob:` media and a `//` or
  unparseable target goes to the API. The service contender counts as finished 100 ms after it exits even when a
  grandchild keeps stderr open, and the service never gets the AppImage variables. ACP offers "Always allow" only when
  the request has `save` patterns. Upstream's interrupt, redo, draft-stash, parse, attachment, composer tab, palette
  and session list, serve-port, api streaming, stdin abort and required-permission cases are ported; the golden CLI
  fixtures carry `-p` and the port range from the 2.4.5 binary. Side by side: see docs/PARITY.md (S7). Left: the
  server side of Code Mode job cancel (S9; jobs exist only with `full_codemode`); the IDE editor's file mention (ocd
  has no IDE link); choosing a session from another location remembers it rather than switching the home location;
  the Markdown and debug console pty spot checks of the OpenTUI row go with S16.
- **S16** (done): Markdown math and Mermaid diagrams, the built-in `opencode.latex` and `opencode.merman` TUI
  plugins (on by default, both in the plugin list). New crates: `oc-latex` (a port of `@opencode/latex`) and
  `oc-merman` (`@opencode/merman`, from the Rust port of it in 2.4.5's own tree). In answers and compaction
  summaries `$…$` and `\(…\)` draw as one-row math, `$$…$$`/`\[…\]` blocks and `latex`/`tex`/`math` fences as
  formulas, and `mermaid` fences as flowchart, sequence, state, timeline, gitGraph and Gantt diagrams, laid out for
  the terminal width and again for the Markdown width when they do not fit (so a resize lays them out again), at
  most 120 columns, layouts cached per width; anything that does not render keeps its code block, and a fence still
  streaming in keeps its last formula or diagram. The `/btw` answer gets the fences only; reasoning and mini get
  neither, as upstream. Tests: upstream's latex tests (51), 380 formulas and the 502 diagram cases of upstream's
  merman tests at widths 120 and 40 recorded from 2.4.5 (cell for cell with styles; the diagrams also at seven more
  widths, 1,757 cases), 174 math and 41 Mermaid Markdown documents recorded from OpenTUI 0.9.13 with the 2.4.5
  wiring (streaming, padding, the delimiter rules), and the diagram palette for three themes. Side by side with the
  2.4.5 binary in a pty (math, display math and a flowchart; a sequence diagram and a state diagram that folds; a
  flowchart that only fits at the terminal width; streamed and reopened): the transcript rows are identical. Left:
  a formula or diagram wider than the Markdown is cut at its edge, where upstream scrolls it sideways.
- **S8c** (done): the Code Mode corpora are recorded through 2.4.5 (psychoscript 0.11.0) with the existing recorders.
  `tests/fixtures/language-2.4.5/` takes the language recordings, each file named for where its programs come from:
  `cases-2.3.1`, `cases-2.4.3`, psychoscript's former language tests (was `language-2.4.3/`), `psychoscript-0.3.0`
  with `-bigint` and `-number-format`, `vm-2.3.0` and `modules-2.2.7`, 4 926 programs, 621 with a new result (the
  failure text and what `psychoscript-0.11.0.json` covers; number formatting is unchanged). `search-2.4.5.json` (50 of
  272 changed, the unknown-tool diagnostics), `path/path-2.4.5.json` (18 of 106), `fetch-2.4.5.json` (1 of 103, the
  `u8.buffer` body) and `scan_tools.jsonl` (18 of 38) are re-recorded; `scan_program.jsonl` is unchanged. All are now
  compared as recorded, so `changed-2.4.5.json` and its check are gone, and so are the 2.3.1 and 2.4.3 recorders
  (2.4.5 has no `Extension.async`); `fetch-cases.ts` takes 2.4.5's `CodeModeTool.create`, and `modules-cases.ts` and
  `scan-cases.ts` are new. Every case matches but 14 gaps: 9 VM programs where upstream reads an iterator's `next`
  lazily (as since 2.3.0), and number formats in `es-AR`, `es-419`, `ar-EG`, `hi-IN` and `tr-TR`. The 17 gaps for
  results 2.4.1 and 2.4.3 changed went stale and are removed, and number formatting gains data for de-AT, de-CH,
  fr-CH, it-CH, pt-PT, zh-HK and en-ZA (generated from Bun 1.4.4 like the others), which closes 7 more. No interpreter
  fix was needed; S8a and S8b had covered every changed result. Kept as recorded: the `upstream*/` replay corpora and
  the test262 sample (2.2.2, 2.3.0, 2.3.1; the recorder kit patches the language files that left the repository with
  2.4.1, and their results are mapped back through `common::json_eq` and the skip lists). Upstream's changed 2.4.5
  tests (`codemode`, `extensions`, `promise`, `tool-paths`) only reword failures, which the corpora above hold, or
  cover host API, exact search and host members, ported in S4 and S8b; `suspend.test.ts` is unreachable in a release
  build. Left: `es-AR` and `es-419` (the generator finds no currency with a plain symbol), `ar-EG`, `hi-IN` and
  `tr-TR` (plural rules and symbols ocd lacks), `translate.functions: "mark"`.
- **S9** (done): opt-in `full_codemode` as 2.4.5 has it, without interpreter snapshots. Every `execute` call that
  decodes and prepares runs as a Code Mode job that waits up to its `timeout` (2 minutes by default) or starts in the
  `background`, answering with 2.4.5's receipts; bad input or code fails on the call and starts no job. A Code Mode
  shell has no `timeout` or `background` and runs until the command exits. 2.4.1's leftovers: Code Mode's own
  descriptions for `read`, `edit`, `write` and `patch`, and the model policy (glob, grep and webfetch hidden, `edit` and
  `write` or `patch` by model, `websearch` hidden where it is off) applied in the catalog too, while an agent that
  denies `execute` keeps every tool direct. The `Bun` global and `bun` module (`Bun.file`, `Bun.write`, `Bun.Glob`)
  go through the file tools' permissions, diffs and change records, and `path` resolves from the session's directory.
  Tools carry 2.4.5's `idempotent` marking, which plugins see in `tool.list`. Durable execute: a direct call saves
  `{runID}` on its running part (`session.tool.durable`) as it starts (the job's ID inside a Code Mode job, before a
  background script's receipt; otherwise a fresh `cmr_` ID), and a direct shell call saves its shell, command and
  timeout; a run that ends without a result is cancelled and any snapshot left for it removed. While a planned handoff
  is in flight (#68329, the persistent PTY handoff route raises it), an interrupted step is left unsettled as a crash
  would leave it. On restart with the flag on, a running execute call that saved a run and a Code Mode job are
  reported with "Interrupted by server restart.", their parts failed, their snapshots discarded and the commands they
  started stopped; with the flag off a saved run is discarded silently. The snapshot store
  `<cache>/codemode/<runID>.snapshot` keeps 2.4.5's format checks (magic, version, header, the 64 MiB cap, private
  files), and the sweep runs at boot and hourly while a location has the flag on (7 days, 1 hour's grace). The
  `cancel` tool (#68207) cancels the caller's own background work: a job quietly (no outbox row, no entry, no
  `<background-result>`), a subagent with everything it owns. Code Mode programs get `opencode.session.interrupt`.
  `ocd run` cancels and waits on Code Mode jobs (#68198), and an automation's shell call gets no job, so its timeout
  stops the command and fails the call (#65626). With the flag off none of this changes anything: the flag-off tests
  in `full_codemode`, `codemode_bun`, `codemode_restart` and `cancel_tool` cover it. Upstream's snapshot-file,
  durable-tool-restart (the restart cases without a snapshot), snapshot-sweep, the job quiet-cancel case and
  tool-execute's Bun and job cases are ported; focused tests cover the receipts, inputs, the step handoff, the cancel
  and interrupt tools and the automation shell. Side by side with the 2.4.5 binary: `fcm231` (4 scenarios) and the
  new `fcm245` group (background input, Bun, cancel) give 4 of 7 identical; the other 3 differ only in where a
  foreground script's `experimental.job.updated` lands against the next step's usage update. Left: interpreter
  suspend/resume and the snapshot codec (no script resumes after a restart or handoff, and nothing writes snapshots);
  the step handoff on a daemon ticket alone, with the flag off; the shell's `retain`/`release` around a durable call;
  `agent()` workers' session markers, which the `cancel` tool checks (S10).
- **S11** (done): the core opt-ins. Each stays off unless its flag is on, as in a release build. `compaction_jobs`:
  a checkpoint lists the session's direct subagents (running ones first, then at most 10 idle ones, 20 in all, titles
  cut at 120 characters) and its own running background jobs (at most 20, commands cut at 200 characters), read
  when the compaction lands. The compaction prompt names this session's ID and the next request renders the
  `<subagents>` list. `sqlite_fts`: an FTS5 index over session titles and message text, kept current by SQLite
  triggers over a `session_search_source` view. Both of upstream's layouts are supported: `compact` (contentless,
  removing by rowid, SQLite 3.43+) and `text`, and the SQL is upstream's own. The state lives in `kv['session.search']`
  with a version, so a version change rebuilds the index and a newer index is left alone. Existing history is built in
  the background in chunks, pausing for writers and giving up after repeated failures. `opencode.session.search` and
  `opencode.session.read` come through Code Mode with upstream's schemas and descriptions (regenerated from the 2.4.5
  source by `scripts/session-search-schemas.ts`), including accent folding, phrases, prefixes, `AND`/`OR`/`NOT`, a
  scope of `all`, and pages that never repeat. `home_memory`: the `files` reference, the same workspace from every
  project (`<data>/files` with `memory`, `memory/projects`, `docs` and `scripts`, plus `<config>/skills`), and an
  hourly tick. Once a day the tick prompts an archived "Memory maintenance" session in the home directory with the
  top-level conversations since the last run, and reuses that session on later days. A day with nothing new only
  moves the mark. `project_overlay`: `<config>/project/<project-id>/` loads as one more `.opencode` dir ranked above
  the repo's own, so its skills, agents and config win, for its project only and never for the global project. The
  flag is resolved from the config without the overlay, and the dir is watched before it exists. Console watches
  follow 2.4.5:
  - Status changes settle into one wake after 15 quiet seconds, 30 at most. Anyone's words (a review, a comment, an
    MCP event) flush the held ones at once. Held events stay unacknowledged, so a closed socket replays them.
  - A paused wake tells the agent so. A wake during a running turn doesn't count. `unattended: true` watches are never
    paused by the prompt limit. A CI failure still wakes after a full window, and 30 quiet minutes reset the count.
  - The shell result's `exitCode` is read, so `gh pr create` is watched again. `opencode-console artifact share`
    output becomes an `ArtifactComments` watch on the root session.
  - An event the member made reads ", from you:".
  Console artifacts: publishing names the root session, an artifact's files are read back (the text Console inlines,
  the rest as blobs of the listed revision), and each local artifact directory gets a write lock. Porting the search
  index's migration test turned up an old gap: ocd ran the `workspace-name` migration's SQL with upstream's
  `${name}` placeholder left in, so a database from before April 2026 could not be upgraded. It now copies `name`
  when the table has it, as upstream does, and the four migrations upstream runs with foreign keys off run so in ocd.
  Upstream's tests ported: session-search-index (with the run of every migration since `session_part` over a live
  index), session-search and session-search-build; session-compaction's subagent and background cases; home-memory;
  config/overlay; provider-opencode-watches (settling, flushes, unattended, paused text, exit codes, root sessions);
  provider-opencode-artifacts (root session, read back, a gone artifact). Focused tests cover the flags staying off,
  the tick's daily cycle against a mock provider on 127.0.0.1, and the overlay's inputs. Side by side with the 2.4.5
  binary, in the new `opt245` group: all 6 scenarios are identical. The `console231` group is 5 of 5 identical
  once its scenario expects 2.4.5's shell watch. Left: upstream's `idempotent` Code Mode option on the two search
  tools (ocd's tool options have no such field, and nothing in ocd reads it yet); the maintenance run itself and the
  burst's 30-second cap are covered by tests only, not compared side by side; an overlay created after start is
  covered by the watch-plan check, not by a side-by-side run.
- **S12** (done): `mcp_skills` and `model_speeds`, both off unless their flag is on, as in a release build. With
  `mcp_skills`, ocd declares the io.modelcontextprotocol/skills extension, and a server that offers it with resources
  lists its skills through `skills/list` (on 2026-07-28 each page, `skills/get` result and `resources/read` result
  must carry `ttlMs` and `cacheScope`). A skill is named `<server>:<skill>`, with a `/` or `\` in the server name
  percent-encoded (#68228). Skills with the same name are told apart by their parent folders, or by a hash of the URI
  when no folder differs. `<server>:<SKILL.md uri>` names a skill the server confirms through `skills/get`; once
  confirmed it keeps an ID from its whole path. Files are read only when used, through `resources/read`, and each is
  checked against the size, digest and frontmatter the entry lists. Skills are saved and retained with the server's
  tools (S6), so a server that drops or is down at start keeps offering them, and `mcp.skills.changed` reloads them
  only when a version changed (#68067). The skill tool, `read` on `skill://`, the skill file route (502
  `SkillLoadError`), prompt attachments and skill activation load them. They ask for the versioned approval
  (`<id>@<version>`, saving only that) and start the text with `This skill comes from MCP server "<s>", not from this
  machine.`. With `model_speeds`, a models.dev model's service tiers are models of their own, marked as speeds of
  the standard model and listed slowest first. `priority` is called `fast` when there is no `fast` tier, a tier
  whose ID is already taken is skipped, and AI SDK packages without a native counterpart get none. Each speed is
  priced by its tier's multiplier and sends its tier (`serviceTier`, the Messages API's `speed`, or Converse's
  `additionalModelRequestFields`). Modes the tiers don't cover stay. The catalog is cached for each speeds view, and
  a speed is offered only while its model is. The Sign in with ChatGPT account's tiers already narrowed the speeds
  through S5's `account_allows` (#67469), and the speed models carry the base model's ID, so this needed no change.
  In the TUI, a model and its speeds are one entry with a speed selector (`speed.cycle` and `speed.list`, unbound;
  `/speed`, alias `/fast`; `N× price` footers). A model runs at the speed last used with it, its speeds share its
  variant, favorites and recents saved at a speed count as the model, and the footer shows the speed after the
  variant. Upstream's normalize, skills and speed cases are ported (`oc-mcp/tests/skills.rs`,
  `oc-core/tests/mcp_skills.rs`, the models.dev catalog tests and their comparison with upstream's normalize under
  Bun, and `oc-tui` speed tests), and focused tests cover the rest. Side by side with the 2.4.5 binary, the new
  `optmcp245` group is 5 of 5 identical: the listing, file route, skill tool, `read`, activation and unconfirmed and
  tampered files; the flag off (no `skills/*` or `resources/*` request); speeds listed, priced and sent as
  `service_tier`; and speeds off. As regressions, `mcp245`, `mcpopt231_*`, `api243_skill_file`,
  `freeform_models_dev_openai` and `providers243_model_types` are identical, and `tools227_read` and
  `loop_command_skill` differ only by the version line of the `report` skill. Not compared: the ChatGPT account's
  tiers (needs a sign-in), the TUI pickers (unit tests only) and skills over a pooled connection (an oc-mcp test).
  An invalid read result is reported in ocd's words (`Invalid result for resources/read: ttlMs and cacheScope are
  required`) rather than as the SDK's schema issues. Left: mini mode has no speed selector.
- **S13** (done): the TUI's two 2.4.5 experiments, each off unless set to `true` under `experimental` in the TUI
  config. Find in session (`session-find`): `/find`, `<leader>f` or `super+f` puts a find bar in the prompt's place
  (the query, `Find · i of n` or `No matches`, and `enter next  shift+enter previous  esc close`, the first two only
  from 50 columns); Enter or Down goes to the next match and Shift+Enter or Up to the previous one, wrapping, and Esc,
  a permission, a form, the composer or leaving the session closes it. Matching is plain and case-insensitive with
  upstream's folding, without overlaps, over prompts, assistant text and compaction summaries, and Markdown counts
  what it shows. Matches take `find.background.match` and the current one `find.text.current` on
  `find.background.current` (new theme keys, defaulting to `background.raised.max` and the focused primary action's
  colours). The current match is centred, a short transcript gets navigation slack below it (so "Jump to latest"
  shows, which it now also does for message navigation's slack), and a match streaming in is counted and followed.
  While a query is set every row renders, so each part can count what it shows (upstream's `ensureAllRows`). TUI
  tools (`client-mcp`): the TUI hosts an MCP server named `tui` over `/api/experimental/client-mcp` with
  `tui_open_terminal` and `tui_write_terminal`, reconnecting after 0.5 s and doubling to 10 s (reset once
  initialized) and starting again when the server URL, its auth or the location changes. A call acts on the routed
  session when it shares the caller's root, else on the caller's root when it is open as a tab, otherwise it fails
  with "session not open in this TUI"; opening reuses the session's selected or newest terminal or creates one and
  shows it without taking the keyboard, and writes wait in a queue until the pane is attached. Upstream lists both
  in its Experiments dialog, which only its DevTools bar opens; ocd draws neither and keeps the list as data. A draw
  can now ask for one more frame (`redraw`), which the find counter and centring need. Tests: upstream's find tests
  (`session-find.test.tsx`: matching, folding, counting what Markdown shows, painting, moving, closing, the gate, the
  bar's shape, streaming), its client MCP tests (`mcp.test.ts`: the socket URL, the handshake, tools, errors,
  close, reconnect and backoff against a local socket) and its TUI tools tests (`client-mcp.test.tsx`: opening,
  writing, routing, queued writes, the gate) against a stand-in server. Side by side with the 2.4.5 binary in a pty:
  see docs/PARITY.md (S13). Nothing is changed outside `oc-tui`. Left: Shift+Enter was not compared in the pty (it
  needs the kitty keyboard protocol there); "Jump to latest" after centring a match in a transcript longer than the
  window (upstream keeps it while the navigated message is set; ocd shows it only when scrolled up or with slack).
- **S15 (part)**: machines over HTTP and WebSocket, behind the `machines` flag in the server's base configuration
  (off in a release build, and everything below answers as before while it is off). Done: the home's Ed25519 key
  (`<state>/machine/home-key`, a raw 32-byte seed written 0600 and refused when others can read it), `ocjoin_` join
  strings with URL reach, one-time invites (`machine.invite:<id>` in `kv`, the SHA-256 of the secret, five minutes),
  the link (Noise_XX_25519_AESGCM_SHA256 with the `opencode-link-v1` prologue and labels, 10 s deadline, frames of at
  most 65,535 bytes with rekeying every 2^20 messages, protocol 3 with `hello-refused` for 2 and 4), the WebSocket
  endpoint (auth skipped only for a raw-path upgrade with the flag on, 32 handshakes at once, then 503; pings every
  30 s; every close 1008), the machines service (add, remove closing the link, list, invite, join, update), the
  driver (file calls, processes with output that resumes after a reconnect without a gap, stdin in 64 KiB chunks,
  kill and release, update with its 30 s deadline, the `output-file` capability), the routes `machine.list`,
  `machine.add`, `machine.remove`, `machine.update` with upstream's error mapping, and `machine.file.ticket`,
  `machine.file.read` (a one-byte probe, then reads ahead in ranges, resumed for 15 s after a lost link, cut short if
  the file changed) and `machine.file.list` (symlinks followed by a zero-byte read, directories first). A `wrk_…` path
  names a workspace: one this server does not know is a 404, one it knows is a 503, since ocd registers no workspace
  provider. The pinned link transcript and the published Noise vectors reproduce byte for byte, and the v3 messages
  match upstream's `machine-v3.json`. Tested against a stand-in worker written in Rust that speaks the link protocol
  on 127.0.0.1 (crates/oc-machine `worker` feature): `oc-machine` tests identity, noise, link, driver and path;
  `oc-backend` tests/machines.rs. The environment layer (second part): with the flag on and the session on this
  server's own Location, typed paths are placed as `FileAccess.place` does (a known machine's prefix, `local:`, the
  `NotAbsolute` and unknown-machine refusals, Windows drives and shares by the machine's own rules, `~/` against the
  machine's home), and a target is external unless it is inside the session's cwd on that machine, its approval
  `gpu:/dir/*` and "always" `gpu:*`. read (files, folders, media, the missing-file hints by the machine's rules),
  write, edit and patch go through the machine's files, with locks keyed by machine, no formatter and no
  `files_changed` there; reading inside a machine folder loads its AGENTS.md as `gpu:/…/AGENTS.md` (#67038); glob and
  grep refuse with "Search is not available on gpu yet."; the shell runs in its working directory's environment, on
  a machine through the worker's `output-file` start, the output at `~/.cache/opencode/shell/<id>.out` there (or
  upstream's `/tmp` and Windows fallbacks), mirrored into this server's output folder for `shell.output` and results,
  deleted there with the command, and swept hourly; `info.file` names the machine, or `local:` while the cwd is on
  one; the workdir check says "Working directory does not exist on gpu: …"; `/api/shell` with a machine cwd (#68368)
  answers 503 `{service: "shell"}` when the machine is unknown or offline, and a user `!` command runs in the session's
  cwd. The `cd` tool keeps the cwd in `$opencode_experimental_cwd`, read once per step; the environment block and
  `core/cwd-instructions` follow it; `core/machines/v2` lists the usable machines and those that need someone;
  `machine.list`, `machine.copy` and `machine.move` between this server and a machine stream through the server in
  4 MiB chunks into a sibling `.opencode-copy-<uuid>.tmp` (#68199). Flag off, every path is this server's as before.
  Tested in `oc-backend` tests/machine_tools.rs (the mock provider against a stand-in worker) and unit tests in
  `oc-tools` (placement, the remote shell scan and output path) and `oc-core` instructions. Not compared side by side (see docs/PARITY.md). Left, so S15 stays "part": Code Mode's Bun file
  and glob API on machine paths (#67035), and image and video references on a machine (#67632). A transfer between
  two machines is refused, since it needs a peer link. Still excluded: iroh (QUIC/UDP), peer links between two machines and port forwards, worker
  pull mode, the worker's self-update. New crates: `x25519-dalek` 2.0.1 (BSD-3-Clause) with `curve25519-dalek` 4.1.3,
  `curve25519-dalek-derive`, `fiat-crypto` and `zeroize_derive`.
- **S10** (done): opt-in `codemode_agents` as 2.4.5 has it, without interpreter snapshots. With the flag (and the
  built-in plugin `opencode.tool.codemode-agents`) Code Mode scripts get `agent(prompt, { schema, agent, model, label,
  retries })`, `agent.start({ agent, model, label })` and `llm(prompt, { schema, system, model, label, retries })`,
  with 2.4.5's argument errors. `agent()` creates a child session marked `metadata.codemodeAgent` (`childID`, `kind:
  "agent"`, `runID` on the durable path, `structured`, `schema`, `wrapped`), waits for it with one reminder per attempt
  and the task prompt counted as the attempt budget, and closes it when it ends; a durable call the script never yields
  after starts nothing, as psychoscript queues it. A worker's `ask(message, { schema, retries })` calls are answered in
  call order (enqueued as they are made), with `jobs()`, `stop()` and `close()`; handles close when the script ends, and
  a closed worker stays readable while prompts, shell, skills and compaction answer 2.4.5's 409 ("Session is closed and
  read-only: <id>"). `llm()` sends one request with no history or tools but the forced `respond` tool (falling back once
  to `auto` with the nudge when a provider rejects the choice), on the model's `low` (else `minimal` or `none`)
  variant unless `#variant` names one, tried 3 times; the `generate` hooks add the identity and the model-family prompt as 2.4.5 does. Schemas are
  JSON Schema 2020-12 compiled and checked by ocd's own validator (no new crate: `jsonschema` words its errors
  differently), with 2.4.5's messages (`$ref` failures name the definition, `pattern` shown to the model but not
  checked), a root that isn't an object wrapped as `{ value }`, and `structured_output` showing the child its schema
  and ending the turn; a miss is corrected with the exact problems. After a usage or rate limit no new call starts
  ("X() was not started: an earlier call hit a limit (...)."), other failures retry; each call gets an `agent`/`llm`
  progress row; the script's end closes its workers and stops the agents it didn't wait for with their children and
  jobs. The `cancel` tool treats marker sessions as missing, subagent reports and shell or job notices skip stopping
  or closed workers, and on restart a worker or child no script drives any more has its jobs settled, is marked closed
  and is not resumed. The `core/codemode-agents` instructions (the `llm()`-only text where the agent can't start
  subagents) and the "Code Mode agents" skill are 2.4.5's, byte for byte. With the flag off nothing changes: the
  flag-off part of `codemode_agents` covers it. Upstream's `codemode/agents.test.ts` (schema compile and check through
  the recorded corpus, options, limits, handles, markers, instructions) and the `codemode-agents-e2e` cases that apply
  are ported as `codemode_agents`, `codemode_agents_schema` and unit tests. Side by side with the 2.4.5 binary: the new
  `cma245` group is 5 of 6 identical; `cma245_script_end` differs only in an `llm()` call the script returns before
  awaiting, which 2.4.5 sends and then aborts while ocd never sends it. Left: interpreter suspend/resume, so a durable
  `agent()` wait never reconnects after a restart or handoff (its child is closed instead); the compaction collect
  step for marker children (with `compaction_jobs`, S11).
- **S14** (done): opt-in `browser_stream_tunnel` as 2.4.5 has it. The flag is read once per attach at the
  attachment's location; with it on, the attached control event lists `capabilities: ["tunnel.ws.v1"]`.
  `tunnel.ticket` (protocol 1) issues a 32-byte base64url ticket for `/api/experimental/browser/tunnel`, bound to the
  session, connection, attachment and location, single use and valid 30 s (`expiresIn` 30, at most 2,048 pending,
  revoked when the attachment ends); it is the upgrade's only credential, since an upgrade carrying one skips the
  server password as it has since S0. The route refuses an untrusted origin (403), a request that isn't an upgrade
  (400), a ticket in the query, an empty or unknown ticket, a wrong session, connection, protocol or location (403),
  and closes the socket with 1012 when its location shuts down. The socket carries 2.4.5's binary stream protocol
  (10-byte frames: OPEN, OPENED, DATA, WINDOW_UPDATE, FIN, RESET, PING, PONG, GOAWAY) with the server half of the
  mux: per-stream windows (1.5 MiB default, 4 MiB cap), round-robin sending with 16 sends in flight and the 256 KiB
  socket buffer cap, a target paused while its stream is out of window, heartbeats, the per-attachment limits (128
  streams, 32 pending connects, 8 MiB buffered) and the server-wide ones (512 streams, 128 pending connects, 64 MiB),
  and upstream's RESET and GOAWAY codes and reasons. A newer socket supersedes the older (4001 "superseded"); a
  replaced or closed attachment sends GOAWAY and closes with 4002 "replaced" or 4001 "attachment closed"; while a
  socket is open the attachment outlives its `attach` request and ends when the socket closes. The egress policy
  (`browser/egress.rs`) decides every stream target and, with the flag on, every `tunnel.open`: metadata hosts and
  addresses and reserved addresses are refused, the server's own bound ports and the management ports are
  protected, loopback, `.localhost` names (which must resolve to loopback) and loopback aliases from a hosts file of
  at most 1 MiB are allowed, private and link-local addresses need `tunnel.grant` (which refuses metadata, reserved
  addresses and management ports) or `OPENCODE_BROWSER_ALLOW_PRIVATE_LAN`, a name resolving to mixed classes is
  refused, and resolved names are pinned to their class (65,536 public and 4,096 local pins, failing closed when
  full); connects try the resolved addresses in Node's alternating order with its 250 ms attempt delay. The error
  texts are upstream's. With the flag off nothing changes: no capabilities, `tunnel.ticket` and `tunnel.grant`
  refused, the route refusing every request, `tunnel.open` without the policy (the S0 route test and
  `the_stream_tunnel_is_disabled_without_its_flag` cover it). Upstream's egress-policy, egress-connect, stream-wire
  and stream-mux (server half) tests are ported, with an injected resolver and connector for everything that isn't
  loopback; the gateway, the route and the e2e tests (ticket, upgrade, a stream to a loopback echo server, reuse,
  expiry, replacement, the policy's refusals) are new. Side by side with the 2.4.5 binary, flag on
  through the project config, the new `stream245` group (5 scenarios) is identical: the attached capabilities,
  ticket shape and refusals, the route's 403s, one upgrade per ticket (on the ticket alone), grants, a stream to a
  loopback echo server, the policy's refusals before connecting (the server's own port, port 22, a closed port, the
  metadata addresses, a private address, 0.0.0.0), PING, superseding, protocol GOAWAYs, replacement, the attachment
  outliving its `attach` request while a socket is open, expiry after 30 s, and the flag-off answers. The first run
  found one difference, fixed: ocd did not answer a client's close frame (the client saw 1006, not 1000). The
  `browser` and `api243` groups are unchanged (`browser_location_end` differed once under load, in how soon a desktop
  reattached after a config change, and is identical alone). Not compared, since nothing may connect beyond loopback
  or resolve a name: targets on public or granted private addresses, hosts-file aliases, DNS pins and their
  capacity, the private-LAN variable; nor flow control at volume, heartbeats, the server-wide limits or the close on
  a location's shutdown (timing and scale). The ported tests cover these with an injected resolver and connector.
  Left: the desktop's half of the mux and its local proxy are the desktop app's.
- **S17** (done): ocd reports 2.4.5 (`--version`, the service registration, the User-Agent); the release workflows,
  the web UI build and `host.js` use the `v2.4.5` tag. The web UI is now built with the version a release build
  passes (`buildAppArchive(channel, version)` hands it to the app as `VITE_OPENCODE_VERSION`), so ocd serves the same
  pages as the 2.4.5 binary, asset hashes included. The plugin helper bundles 2.4.5's plugin package: Promise plugins
  get `ctx.experimental.push` (`hook`, `send`, which checks the session ID first, and `clear`) and `ctx.session.form`
  (`list`, `create`, `get`, `reply`, `cancel`) (S3's carry-over), a `tools.update` that leaves `execute` alone keeps
  the tool's own executor (#68028), an agent a plugin adds starts from 2.4.5's `Agent.Info.default` without the
  versioned-skill ask (#67384, S0's carry-over), and a tool's `options.codemode.idempotent` reaches the plugin. bun
  1.4.4 bundled the helper differently from run to run once 2.4.5's tool runtime imports core's permission module (its
  database import cycles start in varying order), so the build swaps that module for a shim with the two error
  classes the runtime uses, and `host.js` (2.6 MiB) is reproducible again. The AI SDK host waits 10 minutes for headers
  on Gemini and DeepSeek models (`Provider.timeouts(settings, family)`, S5's carry-over) and 15 minutes between chunks
  by default, as upstream has since 2.3 (it waited 5). The bundled models.dev catalog is the compiled one the 2.4.5
  release binary embeds (`assets/models-dev/compiled.json`: the normalized snapshot, the speeds diff, and prices
  dated per UTC day), decoded as upstream's `decodeCompiledSnapshot` does (330 providers, 10,307 models), so the
  free OpenCode model a session falls back to is 2.4.5's (`s245_default_model` is now identical, S2's carry-over).
  Fixed after the side-by-side run: an AI SDK step starts with the first event the SDK streams (2.4.5 runs the AI SDK
  through the route client), so a request that fails before streaming publishes no `session.step.streamed`; a shell
  command the tool starts in the background has `background: true` in its metadata (#67039); and session warming runs
  without a parent span, so each ping starts its own trace. Tests: upstream's compiled-catalog decode, compared with
  upstream's own code under Bun for both speed settings and two days; the push and form adapters, the tool update and
  the plugin agent default against the real helper (`oc-backend/tests/plugins.rs`, `oc-plugin/tests/sidecar.rs`); the
  AI SDK 400, the background metadata and the warming traces. The AI SDK host's timeouts are checked against
  upstream's code rather than by test (a test would wait 5 minutes or more). Side by side with the 2.4.5 binary, every
  group (380 scenarios; `fcm231_all_flags` is not run, since `all_flags` turns on `machines`, whose iroh endpoint is
  not plain HTTP), shards rerun alone where they differed: **364 of 380 identical**. Left, 16, recorded in
  [PARITY.md](PARITY.md): the order of a foreground job's `experimental.job.updated` against the step's usage update
  (`loop_shell_tool`, `tools227_shell`, `tools22_repair_builtin`, `session225_tool_misses`, `session241_tool_repair`,
  `stop_long_run_compaction`, and with full Code Mode `fcm231_tools`, `fcm231_env_flag`, `fcm245_bun`,
  `session241_structured_order`); timing (`run227_signal`, `stop_retry_exhausted`, and `stop_shell_keeps_output`,
  whose stopped job 2.4.5 itself settles as cancelled or completed); tied fuzzy matches (`readonly_fs`); the renames
  (`cli_help`); and the random push key (`push243_devices`). Tests: 4,259 passed, none failed (14 ignored).

## Left after the catch-up

- **Opt-in in a release build, ported in part:** interpreter suspend/resume and its snapshot codec (no Code Mode
  script or durable `agent()` wait resumes after a restart or handoff; unreachable in a release build), the shell's
  `retain`/`release` around a durable call, the compaction collect step for `agent()` marker children, Code Mode's
  `Bun` file and glob API and image or video references on a machine path, and mini mode's speed selector.
  `opencode_api` and `google_ai_plan` are never on in a release build.
- **Excluded:** iroh (QUIC/UDP) and peer links between two machines (copy, move and port forwards between machines),
  worker pull mode, the worker's self-update, real push relays.
- **Not compared side by side:** sending push notifications (upstream would post to its relays; a local
  mock relay stands in for the tests), the ChatGPT account's speed tiers (they need a sign-in), the TUI's speed and
  model pickers (unit tests), skills over a pooled MCP connection (an oc-mcp test), the AI SDK host's family timeouts
  (read against upstream), and the TUI changes, which are compared in a pty instead ([PARITY.md](PARITY.md)).
- **Small known differences:** a formula or diagram wider than the Markdown is cut at its edge where upstream scrolls
  it, Shift+Enter was not compared in the pty, an invalid MCP resource read is reported in ocd's words, `llm()`'s
  call that a script returns before awaiting is never sent (2.4.5 sends it and aborts it), the Code Mode number
  formats of `es-AR`, `es-419`, `ar-EG`, `hi-IN` and `tr-TR`, upstream's lazy read of an iterator's `next`, and the
  event-order and timing differences above.
