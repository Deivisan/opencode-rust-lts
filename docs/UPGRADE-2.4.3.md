# Catching up with opencode 2.4.3

[← Compatibility](COMPATIBILITY.md)

Status: done (2026-12-01); ocd now reports 2.4.3, and its releases, web UI and plugin helper are built from the
`v2.4.3` tag (commit `4e517ca`). Before, ocd tracked opencode 2.4.1 ([UPGRADE-2.4.1.md](UPGRADE-2.4.1.md)). Upstream
released 2.4.2 (commit `fc31a48`) on Nov 26 and 2.4.3 (commit `4e517ca`) on Nov 29.

How it was planned: six read-only reviews of the tree diff `v2.4.1..v2.4.3` (391 commits), one each for core, Code
Mode and automations, providers and MCP, the TUI and CLI, machines and the rest, and the Code Mode language
(psychoscript 0.2.1 → 0.3.0, read from the npm package checked against upstream's lockfile). Each review checked every
change against ocd's code; items two reviews both found are counted once. The desktop app, the web app, the stats
site, workerd, Nix and upstream's own Rust client (`packages/cli-rs`) are out of scope. Only released behaviour
counts, so a feature that is on only in local and dev builds, or behind a flag that is off, is opt-in for ocd.

## What changes upstream

- **On by default now**: push notifications for the mobile apps (9 `/api/experimental/push` routes, encrypted pushes
  sent through upstream's relays), experimental spaces (5 routes, a `space` table, per-stream events),
  `GET /api/experimental/flag`, `GET /api/experimental/skill/{id}/file/*`, and Plan mode as agent instructions
  (`Agent.Info.instructions`, a `core/agent` instruction source) in place of synthetic reminder messages.
- **Flags**: new `codemode_agents`, `mcp_skills`, `compaction_jobs` and `browser_stream_tunnel`, all off in a
  release build. `model_speeds` was removed and put back, so it is still a flag. `opencode_api` is on in dev builds
  but still never in a release build.
- **Database**: one migration (`space`), applied whatever the flags say.
- **API**: 178 → 195 operations and 528 → 561 schemas, none removed. Every event stream's `server.connected` carries
  a `stream` id. New 503 responses for file system, pty and shell start failures, and a 502 `SkillLoadError`.
- **Code Mode language**: psychoscript 0.3.0 adds BigInt, locale-aware number formatting (`Intl.NumberFormat`,
  `toLocaleString`), `Symbol.toPrimitive` and `Symbol.toStringTag`, more `console` methods, an iterator from
  `matchAll`, `Promise.try`, `Array.fromAsync` and smaller built-in additions; nested `undefined` now prints as
  `undefined`.
- **Code Mode and automations**: `generate_image` and `generate_video` become Code Mode tools, `execute`'s
  description gains "Each call is a fresh program…", a "Failed call:" line when a script stops on a tool error, long
  progress strings capped, fetch refusing an object body, and failed automations recorded as `failed` instead of
  retried and paused.
- **Session and tools**: `read` returns whole lines (an excerpt past 50 KB), grep's match window and 50 KB cap, a
  blanket deny that narrow denies can't undo, "Allow always" saving a site instead of `*`, unborn repositories getting
  a directory project id instead of `global`, moving a session moving its subagents, `name` in agent frontmatter, a
  gpt-6.2 prompt, updated opencode and report skills, plugins calling tools through `context.tool.call`.
- **Providers and MCP**: an MCP robustness batch (OAuth, prompt arguments, `needs_auth`, a legacy fallback on 5xx,
  pool keys, a shared-connection status machine, per-Location event streams), models.dev catalog v4 (embedding,
  transcription and realtime types, tier prices), gzip of request bodies to opencode endpoints, freeform tools'
  `// @options:` line, effort and system updates read from models.dev, a second ChatGPT account, the local agent CLI
  stopping an idle subagent's process and passing images and files on, web search failover.
- **TUI and CLI**: selections drawn in theme colours, Markdown table borders in `border.base`, the interrupted prompt
  returned to the composer, a set of smaller fixes, history kept across a transcript re-read, OpenTUI 0.9.9, ACP model
  names, skills as commands and subagent cost, a refused invalid `service.json`.
- **Machines** (flag `machines`, off in release): the wire protocol moved to 3, and there is still no worker.

## Batches

| # | Batch | Days |
|---|---|---|
| S0 | Foundation: the four flags and the flag route, the `space` migration, OpenAPI 195/561, `server.connected.stream`, 503s and `SkillLoadError`, the skill file route and the default `skill *@sha256:*` rule, the new built-in plugin ids, `Machine.Info` and the `machine list` format, routes that unarchive a session | 4 |
| S1 | Session and tools: Plan via agent instructions, permission policy, read, grep, repair, patch, titles, the opencode and report skills, unborn project ids, branch lists, PDF detection, moving subagents, agent `name`, checkpoint lists, Windows shell names, the hidden cwd metadata key | 6.5 |
| S2 | Code Mode surface and automations: the `execute` text, "Failed call:", progress caps, fetch, site approvals, the `opencode://` check, media tools in Code Mode, automations that no longer pause, a re-recorded corpus | 6 |
| S3 | Providers: AI wire fixes, freeform `@options`, effort and system updates, catalog v4 and gzip, the gpt-6.2, Kimi and Meta prompts, the Console poll, a second ChatGPT account, the local agent CLI changes, web search failover | 10.5 |
| S4 | MCP: the OAuth, connection and prompt fixes, the 5xx fallback, pool keys, the status machine, per-Location event streams, invalid configs | 6.5 |
| S5 | TUI and CLI: the small fixes, selection colours, table borders, the interrupted prompt, history across a re-read, `service.json` and `run`'s directory, OpenTUI 0.9.9 | 9.5 |
| S6 | ACP: model names, skills as commands, subagent cost | 3 |
| S7 | Spaces | 2.5 |
| S8 | Push notifications | 4 |
| S9 | Code Mode language (psychoscript 0.3.0) and a re-recorded corpus | 22–30 |
| S10 | Version, web UI, plugin helper (`context.tool.call`, abort signals), side-by-side checks, docs | 4.5 |

About 80 days in all; S9 is a third of it.

Order: S0, then S1, S3 and S5 side by side, with S9 started alongside (it stays inside the Code Mode interpreter);
then S2 with S4 (S2 re-records the Code Mode corpus, so it lands before S9 records 0.3.0's), then S6, S7 and S8; S9's
corpus last; then S10.

Opt-in features (about 30 days: `codemode_agents` with `agent()` and `llm()` 6–8, `mcp_skills` 5, `model_speeds` 2.5,
find in session 3, `compaction_jobs` 1.5, the rest of `full_codemode` 2.5, Console watch fixes 2, the browser stream
tunnel 2–4, and what 2.4.1 left opt-in) come after, on request. The full machines feature (now about 30–36 days)
waits until upstream ships a worker.

## Checks

Filled in as batches land.

- **S0** (done): the flag registry follows 2.4.3 (`codemode_agents`, `mcp_skills`, `compaction_jobs`,
  `browser_stream_tunnel` accepted and off, none ported; `opencode_api` still never on) and `GET
  /api/experimental/flag` reports `full_codemode`. The `space` migration applies (65 migrations; the schema matches
  a 2.1.4 database the 2.4.3 binary migrated). The OpenAPI document is regenerated (195 operations, 561 schemas):
  skill files, `SkillLoadError`, the shell start 503, `server.connected`'s stream ID, the browser tunnel route and
  RPC calls as a release build answers them, and prompt, command, skill and shell unarchiving a session. Every agent
  asks before a versioned skill, `plugin.list` names the three new built-ins, session metadata hides the cwd key,
  and `ocd machine list` prints statuses. Side by side with the 2.4.3 binary: the new `api243` group 4 of 6
  identical, the machine commands 13 of 13 apart from ocd's version warning, `session_crud` and four config and flag
  scenarios identical. Left to later batches: the push and space routes answer `500` (S7, S8);
  `opencode.prompt.kimi` is still listed (S3); agents a plugin adds lack the new skill rule until the plugin helper
  is rebuilt (S10); the other differences seen (Plan instructions, skill texts, Code Mode text and media tools,
  `lineCount`, CLI wording) belong to S1, S2, S3 and S5.
- **S9a** (done): the Code Mode language follows psychoscript 0.3.0 apart from BigInt and locale-aware number
  formatting: `Symbol.toPrimitive` and `Symbol.toStringTag` (with `Symbol.prototype`, `Symbol(Symbol.iterator)`,
  `Object.getOwnPropertySymbols` and the `[object Math]`-style tags), the new `console` methods and nested
  `undefined`, `matchAll` as an iterator, match `groups`, `RegExp(re)` and the `RegExp.prototype` getters, a string
  `String.raw` template, the `Object` changes, `Promise.try` and any callable executor, `Array.fromAsync`, the
  reviver's `{ source }`, the `Uint8Array`, `TextEncoder` and `Buffer` additions, a `fetch` response's `type`,
  `clone()` and reader `closed` with the refused `blob()`, `formData()`, `tee`, `pipeTo` and `pipeThrough`, and the
  supported-syntax text. 0.3.0 ships no tests, so 429 programs (the changed 2.4.1 ones among them) are recorded
  through 2.4.3's Code Mode (`psychoscript-0.3.0.json`; two, on `Buffer.prototype`'s BigInt methods, noted as gaps for
  S9b), and the fetch recording is redone on 2.4.3 with 23 more programs (`fetch-2.4.3.json`, 77). Older recordings:
  the reworded summary and symbol names are compared through `common::reworded`; 18 records of
  `cases-2.4.1.json`/`language-2.4.1` (`language-skips-2.4.3.txt`) and 48 of the three replay corpora are skipped as
  "2.4.3 changed this", 8 `cases-2.3.1.json`/`vm-2.3.0.json` cases carry a gap note, and 31 hand-written `stdlib_*`
  expectations hold 2.4.3's result (each checked through 2.4.3). `cargo test -p oc-codemode`: 188 passed. Left: BigInt
  (S9b), `Number`/`Array` `toLocaleString` with locales and options and `Intl.NumberFormat` (S9c), and re-recording
  `language-2.4.3`/`cases-2.4.3` after S2.
- **S1** (done): Plan mode is the plan agent's `instructions` (a `core/agent` source placed last: the system prompt
  of a session that starts in plan, one update when a session switches to or from it, nothing when it switches away
  and back), with no reminder messages. Permissions follow 2.4.3's policy: a tool is hidden only when every resource
  of it is denied, saved approvals settle only asks, unattended work needs an explicit allow after a plugin turned
  an allow into an ask, overridden shell denies no longer block unanalyzable commands, "Allow always" on a webfetch,
  image or video URL saves its site, and a Windows machine's file rules ignore case. `read` returns whole lines (a
  line over 50 KB alone, as a 2,000-character excerpt; a Code Mode read fails) without `lineCount`; grep shows a
  window around the first match, notes hidden matches and stops at `tool_output.max_bytes`; patch `+` lines are whole
  lines; input repair keeps extra keys when a required one is missing; PDFs are found after text; a shell named the
  Windows way is read as one on any OS. Title regeneration names the current title, moving a session moves its
  subagents (and `~\` expands on Windows), checkpoints list their stored subagents and background jobs (not in a
  fork), unborn git and hg repositories get directory project IDs, branch lists keep `/HEAD` names and drop symbolic
  refs, a Markdown agent's `name` names it, and the opencode and report skills are 2.4.3's (with the log directory).
  Side by side with the 2.4.3 binary, the new `session243` group is 4 of 4 identical; `hg_empty`, `hg_nested`,
  `readonly_vcs` and `session_switch` are identical; `tools227_read`, `tools227_webfetch`, `tools227_session_move`,
  `loop_patch`, `loop_parallel_tools`, `permission_always`, `tools22_repair_disabled` and `readonly_instructions`
  differ only in the Code Mode catalog (`generate_image`, `generate_video`) and automation text (S2), and
  `readonly_server` in the model catalog (S3). Left: a shell job's `callID` and the automation shell timeout (#27,
  with S2's automations), the Console poll and plugin watch (#29, #30), and `Permission.nested` mapping a call nested
  two deep to the outermost (with `context.tool.call`, S10).
- **S5** (done): text selections take the new `background.selection`/`text.selection` theme tokens (the focused
  primary action by default, opaque in every built-in theme) instead of inverted cells, and Markdown tables draw their
  grid in `border.base`. Interrupting a run before it answered with text or a tool call (empty draft, nothing
  pending) waits, stages the revert with `files: false`, commits it and puts the prompt back in the composer.
  `--prompt` fills the session `--session`/`--continue` opens, or else Home, and is submitted once everything it
  needs has loaded (ocd never submitted it before; 2.4.1 already did). The smaller fixes of #66795, #66813 and #66841:
  the shown permission stays until answered, a hidden agent reports as current (and cycling from it starts at the
  first), stash keeps shell mode, an unmatched leader sequence types nothing, Down walks a multi-line prompt first,
  `HC_TERMINAL_ID`, an empty theme name, the migration badge's 30 retries, Message Actions searched in the title row,
  the goal dialog scrolling, the integration order, the post-connect model picker listing the integration's
  providers under its name, the session list spinner's colour, "Jump to latest" after content shrinks, user-message
  URLs as links, a catalog update without a location, `session.find` as a keybind name (Find itself opt-in), and
  `none` inside a keybind array. A transcript re-read keeps the loaded history (bridge pages of 20/40/140, unsettled
  kept messages read again, a stale older page dropped) and mini's replay pages past bookkeeping rows. CLI: an
  invalid `service.json` is `ServiceConfig.InvalidError` (exit 1, Effect Schema's issues) and is never written over,
  `service status`/`stop` and `debug heap-dump` read only the registration file, and `run` uses the process's
  directory. OpenTUI 0.9.4 → 0.9.9 (read from 2.4.3's `node_modules`): besides selection colours it adds task
  markers (defaults unchanged), `boxSizing` and `flexBasis` percentages (unused by the TUI), batched Markdown
  refreshes and a resize check on resume (ratatui resizes on every draw), so nothing else changes on screen. Side by
  side with the 2.4.3 binary: the new `cli243` group 2 of 2 identical (Bun's stack frames scrubbed), `cli_run` and
  `cli_run_last_step` identical, `cli_help` only the known rename and `upgrade` differences, `cli_inventory` only
  `opencode/seaglass-alpha-free` missing from the catalog (S3); pty captures (new designs) give the same text and
  colours for a table (`#484848` borders), a user-message link (`#fab283`, underlined), a selection (`#ffffff` on
  `#23344b`), Message Actions with "Search actions", and `--prompt` submitted at start. Left: a selection still spans
  every row between its ends where OpenTUI keeps it inside the renderable it started in, long words wrap by cells
  where OpenTUI also breaks after `/` (R9), ocd writes no OSC 8 hyperlinks, and the opt-in Find in session and speed
  fixes.
- **S3** (done): the AI wire fixes (an empty or HTML error body naming the request, Z.AI's `sensitive` and
  `model_context_window_exceeded` finishes, Tencent's 400003 overflow, `x-should-retry` only on failed responses,
  Interactions annotation deltas, Muse commentary after a call without its phase); effort updates to Open Responses
  and the routes built on it or on Anthropic Messages only for models that opt in, with models.dev's
  `effort_updates`/`system_updates` setting them (`system_updates` over Anthropic's model-ID check) and Copilot
  keeping the catalog model's flags; models.dev catalog v4 (`models-dev:v4:catalog`, embedding, transcription and
  realtime models, the embeddings entrypoints, a tier's own prices for its speed, and the snapshot the 2.4.3 release binary embeds,
  which its build fetched from models.dev and which has one provider more than the source tree's: all 330 providers
  and 10,526 models normalize exactly as upstream's `decodeSnapshot`, checked with Bun on the 2.4.3 source); gzip of
  request bodies to OpenCode Zen and Go on `https://*.opencode.ai` (`OPENCODE_DISABLE_GZIP`, level 1 over 2 MiB);
  freeform tools' `// @options:` line (`Tool.Freeform.field`, the formats a model lists decided in the AI package,
  the line's grammar and description, `header` replayed as written; 400 request bodies and 71 streams match 2.4.3's
  own routes); the GPT-6.2 prompt, no Kimi prompt or `opencode.prompt.kimi` (101 built-ins without the browser),
  Meta's trimmed prompt appended; the Console poll every 5 minutes plus up to a minute of jitter; a second ChatGPT
  account (`chatgpt-expired-clients`, `login_hint`, the email kept); the local agent CLI stopping an idle subagent's
  process, wrapping earlier images in documents, tagging tool media `<tool>`, naming images and documents and
  leaving out unreadable files with a note; web search failing over on MCP tool errors and HTTP 402/432 for 15
  minutes ("Web search failed: …", JSON-RPC notifications skipped). Side by side with the 2.4.3 binary: the new
  `providers243` group's model types identical, and the freeform-options and prompt scenarios identical apart from
  the Code Mode catalog and `execute` text (S2); `claude` 13 of 13 and `claude241` 6 of 6 identical;
  `providers231_chatgpt_models`, `providers231_storage_busy`, `readonly_server` (the catalog's integrations), every
  `api243` scenario after rebasing on S1 (the plugin list among them) and four `wire227` scenarios identical; every `freeform230`, `wire22` and `wire241` scenario and
  `providers231_reasoning_replay` differ only in `generate_image`/`generate_video` and the `execute` text (S2). Not
  mine: `console_watches`, `console_watches_poll` and `console_artifacts` (opt-in Console fixes),
  `auth230_oauth_refresh_ahead` (MCP OAuth, S4). Left: no
  side-by-side check of the ChatGPT second account, the local agent CLI changes or web search failover (unit tests
  and a stand-in test only: their endpoints are fixed HTTPS hosts or need a stand-in change); a plugin tool call that
  names a Code Mode tool directly with raw text prints `Arguments provided: {}` where 2.4.3 prints the raw `input`
  (seen in a draft of `providers243_freeform_options`; input repair, S1/S10).
- **S2** (done): Code Mode's `execute` description says each call is a fresh program; a script stopped by a failing
  call names it (`Failed call: <tool>(<input>)`, the input cut at 300 characters) and counts the calls that completed;
  progress rows keep 16,000 characters of each input string (200 once a script's rows hold a million); `fetch` refuses
  an object body before anything else (and, like Bun 1.4.4, sends a string body without a content type), saves the
  site on "Allow always", and checks a valid `opencode:///api/...` URL as the `opencode api <method> <path>` shell
  command (saved as `opencode *`) before the release refusal. `generate_image` and `generate_video` are Code Mode
  tools whose output is the start notice. The memoized reference check and the new search, signature and catalog
  update tests are ported. Automations record a failed code run (an error, an invalid result, a failed send) as
  `failed` and move on (an event watch past its event, also after an unexpected failure), skip a run whose program
  names an unavailable tool (`skipped: <path> unavailable`), and still pause on an unreachable target or a missing
  folder; the tools check the project before the directory's config, and `CodeActionInput` has 2.4.3's text. A shell
  command's metadata names its call (`callID`, a program's `execute` call inside Code Mode), and a configured local
  plugin folder is watched where it lives without its `node_modules`, `.git` and other ignored folders. #65981 needs
  nothing: a Promise plugin's input is decoded against the endpoint before the service, as ocd's helper does. The fetch
  recording is redone on 2.4.3 with 26 programs on request bodies (`fetch-2.4.3.json`, 103); no other recorded Code
  Mode fixture depends on the `execute` text or the catalog. Side by side with the 2.4.3 binary (103 scenarios in the
  loop, tools, permission, readonly, Code Mode, session225/243, automation, image, video, mcp241, artifact and
  mcpopt231 groups, the differing ones rerun alone): **96 of 103 identical**, among them every `loop_*`,
  `tools227_*`, `permission_always`, `tools22_repair_disabled` and `readonly_instructions` scenario the earlier
  batches saw differ in the catalog, and on top of S3 the `freeform*`, `wire22_*`, `wire241_*` and
  `providers231_reasoning_replay` scenarios (22 of 22). Left: the known shell job event order (`loop_shell_tool`,
  `tools227_shell`, `tools22_repair_builtin`, `session225_tool_misses`), `loop_tool_error` and `readonly_fs` as
  before, and `video_tool_generate`, whose only difference is an ephemeral progress update the debug build sends
  because the call took over 100 ms. The image and video scenarios call the tools through `execute` now (the video one
  names its model, since 2.4.3's catalog lists an OpenCode video model first), `automation_checks` pauses the
  invalid-result automation once it failed, and `automation_shell` waits for its third command. Left opt-in: with
  `full_codemode`, automation code's shell calls still move to the background at their timeout instead of failing
  (`context.automation`), and `codemode_agents`; the language corpora are S9's.
- **S4** (done): MCP follows 2.4.3. OAuth (#66636, #66036, #66932): a v1 server's snake_case `oauth` keys are read (a
  camelCase key wins); an issuer that differs from its discovery URL only by a trailing slash is accepted after a second
  discovery without the check; Google's authorization URL gets `access_type=offline`; a refresh sends the stored scope,
  else the configured one, and a login keeps the scope it asked for when the token response names none; a sign-in
  listens on the port its earlier client registered (an ephemeral one and a new registration when that port is taken)
  and reuses that client only while its `redirect_uris` cover the login; stored client, scope and issuer are read
  leniently (a corrupt client is ignored); a pasted `localhost` redirect is redeemed with it; the protected resource
  keeps the form the server published, dropping only an echoed `codemode`. Connections (#66636, #66588): a request the
  server refuses for authorization (`UnauthorizedError` or a 401 after re-authentication) ends the connection in
  `needs_auth`, for every Location of a shared one; a 404 carrying JSON-RPC method-not-found keeps a legacy session; an
  `auto` probe answered with a 5xx tries the legacy handshake. Prompts: a missing required argument fails with a usage
  line, optional ones left out are not sent, embedded text resources are kept, and a failed prompt is "MCP prompt
  s:p failed: …" (no longer read as missing). Invalid configs (#66931): an empty command or an invalid URL, `redirect_uri`
  or `auth_server_metadata_url` is `failed` with its message and gets no integration (an empty value counts as unset).
  Status (#66923): a server's phase (starting, idle, disabled, failed) plus its live connection gives its status, so it
  reads `pending` while a reconnect tears the old connection down and a follow waits; subscribing again resumes an
  ended subscription from its cursor, and only `cursor: null` forgets the delivered event IDs. Pool (#66914, #67164,
  #67013): keys name every field with its default (an unset protocol is `auto`; `disabled`, `pool` and a local
  server's `codemode` are left out; empty headers and environment count as none), and event streams opened through a
  shared connection end with the Location's claim, so a disconnect, URL change or removal ends only that Location's
  subscription. MCP server names over 100 characters already reached their routes (axum has no limit); a test checks
  it. Already in: web search's `isError` and notification handling (S3), the skill file route and default rule (S0),
  stdio stderr logging. Tests: upstream's new OAuth, quirk, lifecycle, pool-key, event and command tests ported to
  `oc-mcp` (`tests/oauth.rs` +10, `http.rs` +4, `pool.rs` +4, `events.rs` +2, unit tests in `oauth`, `pool`,
  `naming`), `oc-config` and `oc-backend`. Side by side with the 2.4.3 binary, on top of S2: **21 of 21 identical** (the new `mcp243` group, `mcp227`,
  `auth230`, `mcp241`, `mcpopt231`, `clientmcp231`); `auth230_oauth_refresh_ahead`, the difference S3 saw, was only
  what the `credential.create` response listed, a race both binaries have, so the scenarios now record the created
  row's identity. Left: MCP Skills (`mcp_skills`, opt-in), so `mcp.skills.changed` and the
  skill-aware `instructions` are not ported; upstream's "stops waiting for a server whose registration failed" has no
  counterpart (ocd's registration can't fail); a shared connection's client is hidden from a Location once the slot
  reconnects under it, as upstream does, which only a session expiry on a shared connection (never modern) could cause.
- **S6** (done): ACP model options are named `<provider name> / <model name>` (the provider list joins the catalog);
  skills that no command or `compact` claims are offered as slash commands and a `/skill` prompt (turn or steer)
  sends `skills: [{id}]`; `skill.updated` and `provider.updated` reload the catalog. `session.renamed` is pushed as
  `session_info_update`, `session/list` gives subagent sessions `_meta["opencode/child-session"]`, and a session
  loads when the cwd's project (`location.get`, not `global`) is the session's, the refusal's data naming its
  `directory`. A `location.shutdown` forgets which MCP servers were added there, so the next prompt adds the
  session's servers again. Model and mode switches are tracked until their echo: a late echo of this client's
  earlier switch is ignored, another client's still updates the options, and a failed switch restores the newest
  switch in flight or the confirmed value. `CommandNotFoundError` is invalid params (`field: prompt`),
  `CommandExecutionError` a service failure with the command's message, and session failures carry the provider's
  `status` and `retryAfterMs`. The usage cost adds every subagent session's cost, recursively and page by page. An
  embedded blob without `mimeType` takes Bun's type for its name (mime-db with Bun 1.4's 104 differences, else
  `application/octet-stream`), `file:/path` links become `file:///path`, a URL's last path segment is
  percent-decoded once (Zed's `path` query as it is), and a choice field worded like a credential is asked without
  its custom answer. The patch tool's add preview already kept its text as written (S1). Upstream's new ACP tests
  are ported as unit tests (`acp::tests`, 12; the late-echo, failed-switch and cost tests on the state they act
  on) and in `tests/acp.rs` (option names, skills among the commands, the directory in the refusal). Side by side
  with the 2.4.3 binary: the `acp` group with the three new `acp243` scenarios (a failing `/goal` among them) is 7
  of 7 identical. Left: no side-by-side check of the switch echo tracking or the MCP re-add after a Location shutdown
  (a client can't make a switch fail or a Location shut down); their unit tests stand in.
- **S7** (done): experimental spaces answer as a release build does. The five `/api/experimental/space` routes keep
  client-defined values in the `space` table: a write commits 1 to 1024 changes in one transaction (at most 1 MiB of
  UTF-8 values in all, refused whole otherwise), each change that changes a key taking its space's next revision and
  a delete leaving a tombstone (a delete of an unset key takes none); sync answers one page per space in request order
  from 500 rows in all, a snapshot (live rows up to the head it started from, continued with `next`) or a delta of the
  keys changed and deleted since the cursor, which turns into a snapshot below the space's floor, past its head, from
  another epoch or when it doesn't parse; each space keeps its newest 10,000 tombstones, checked on its first delete
  after a start and every 64th after it; the epoch is made when the server starts and kept, and `reset` replaces it.
  Every `/api/event` stream is attached to the store by the ID in its `server.connected` (the event feed's extension):
  subscribe sends it the changes since each cursor, then every later change, as `experimental.space.updated` and
  `deleted` events, or `experimental.space.resync` for an unusable cursor or a catch-up past the 500-row batch, whatever
  the stream's `types` and never on the bus; unsubscribe stops a space, and a stream whose client went away is
  `stream_not_found` at once. Repeated spaces, unknown streams and the cap are 2.4.3's `InvalidRequestError`s, and a
  payload error names `Space.Cursor`, not the document's `Space.Cursor_1`. A write and its sends, and a subscribe's
  whole catch-up, run under one store lock (upstream holds a lock per space and queues changes during a catch-up),
  and a stream's own events go out with bus events in event ID order. Upstream's core and store tests are ported (6
  and 19, the HTTP tests among them), apart from the ones that pause a write or a stream mid-send, an interleaving the
  single lock rules out. Side by side with the 2.4.3 binary: the new `space243` group 3 of 3 identical (writes,
  syncs, pages, the cap and the request checks, streams with catch-ups, resyncs, replacing and unsubscribing, closed
  and unknown streams, a restart and a reset), and `api243` (6 of 6), `loop_text_only`, `loop_read_tool`,
  `loop_reasoning`, `loop_inbox`, `session_crud`, `errors_validation` and `errors_auth` identical with the merged
  event stream. Left: nothing in scope.
- **S8** (done): push notifications for the mobile apps, on in a release build. The nine `/api/experimental/push`
  routes keep phones (`push:device:<id>`), shared session bells (`push:session:<id>`) and the server-wide pause
  (`push:settings`) in the `kv` table, with no migration, in 2.4.3's stored shape; expired phones and bells are dropped
  as they are read, a deleted session's bells are forgotten, and every change publishes the global ephemeral
  `experimental.push.updated`. A callback URL must be an https `/v2/notify/<base64url token>` URL on
  `opencode-notify-relay.anomalyco.workers.dev` or `notify.dev.opencode.ai`, written back unchanged by the URL parser
  (a bare `?` or `#` passes, as in 2.4.3). Registering agrees a key with ring 0.17 (no new crate): a fresh P-256 server
  key per phone, HKDF-SHA256 salted with the device ID and the info `OpenCode mobile notifications v2`, renewed with
  the same phone key without a new agreement; boxes are AES-256-GCM with the AAD `<context>:<id>`, base64 of nonce,
  ciphertext and tag. The sender follows the pause, the phone's bell, the shared bell and the phone's default, records
  who got each notification (`push:sent:<id>`) before posting so a clear reaches only them (silently, even when
  paused), tries a failing or silent relay three times a second apart (10 s each, no redirects), drops a phone whose
  relay answers 404 or 410 unless it registered a new URL since, and cuts the message to 2600 bytes in 2.4.3's order.
  The watcher, started with the server, sends finished and failed turns of top-level sessions that ran a model step
  (held while a direct subagent runs, other background work counted, the last 500 characters of text), question forms
  and permission requests (with resources, save and decisions) under the top-level session, and clears them on a
  reply, a cancel, the end of the asking session's execution, a new user prompt, a view 5 s after the turn went idle,
  an archive or a delete; nothing is built while no phone is registered. `Push.DeviceID`'s pattern, which the OpenAPI
  document leaves out, is checked on the path (the generator knows it). Safety: the relay is a trait (`Relay`) that
  tests replace with a local mock through code (`PushSender::set_relay`), never a config key, so no test, scratch or
  side-by-side run posts to a relay. Tests: upstream's list, sender, watcher and route tests ported
  (`oc-core/tests/push.rs` 25, `oc-backend/tests/push.rs` 4), the Android KAT box matched byte for byte and the
  agreement checked against the generator (`push::crypto` unit tests). Side by side with the 2.4.3 binary, in
  scenarios that never trigger a send: the new `push243` group 2 of 2 identical, and `api243`, `space243`,
  `loop_text_only`, `loop_read_tool`, `session_crud` and `errors_validation` identical. Left: no side-by-side check of
  sending itself (upstream would post to its relays); upstream's tests stand in.
- **S9b** (done): Code Mode has BigInt as psychoscript 0.3.0 gives it (`Value::BigInt`, `crate::bigint` on
  `num-bigint`): `1n`, `0x1fn`, `0o17n` and `0b101n` literals and `typeof` "bigint"; `+ - * / % ** & | ^ << >>` on two
  BigInts, with `Cannot mix BigInt and other types, use explicit conversions.`, the `>>>` refusal, `Division by zero`
  and `Exponent must be non-negative`; unary `-` and `~`, `++` and `--`, and unary `+` refused like every other
  ToNumber of a BigInt (`Cannot convert a BigInt value to a number.`, now thrown by the built-ins that convert
  numbers); exact comparisons and `==` with numbers and strings (a long string read without parsing it all);
  `BigInt(x)`, `asIntN`/`asUintN`, `toString(radix)`, `valueOf` and en-US `toLocaleString` with their error texts;
  `Number(10n)`; `[object BigInt]`; the 2^20-bit limit (`RangeError: Maximum BigInt size exceeded`, `**`, `*` and `<<`
  checked before they compute, an oversized literal where it is evaluated); `JSON.stringify` refusing unless a program
  defines `BigInt.prototype.toJSON` (a replacer array now skips the keys it leaves out before reading them); `A BigInt
  cannot cross to the host` for a result and `contains a bigint` for tool and extension arguments; `1n` in the
  console and in uncaught values; and `Buffer`'s `read`/`writeBig(U)Int64LE/BE` (with the `Uint` spellings) and the
  other methods' Bun texts for a BigInt (`Conversion from 'BigInt' to 'number' is not allowed.`, `Received type bigint
  (1n)`). A long hex, octal or binary literal stays as written in the syntax tree (its decimal form only for ESTree),
  so tokenizing it is linear. Also found: an array or call spread of a non-iterable says `Spread requires a
  synchronous iterable.`, as upstream has said since at least 2.4.1. 551 programs are recorded through 2.4.3's Code Mode
  (`psychoscript-0.3.0-bigint.json`, all identical), six literals past the limit are checked by a test that builds
  them, five spread programs join `psychoscript-0.3.0.json` and its two Buffer gap notes are gone, and one
  `vm-2.3.0.json` case (a comparator returning `1n`) carries a "2.4.3 has BigInt" gap note. Left for S9c:
  `BigInt.prototype.toLocaleString` with locales and options (it formats en-US, as `Number`'s does today).
- **S9c** (done): `Number.prototype.toLocaleString` and `BigInt.prototype.toLocaleString` take locales and options and
  format as Bun's `Intl.NumberFormat` (`stdlib::number_format`), and `Array.prototype.toLocaleString` hands each element
  the locales and options; `null` locales or options give `TypeError: Cannot convert undefined or null to object.`
  0.3.0 gives programs no `Intl` global (its `stdlib/locale.js` only calls the host's), so none is added. Followed:
  JavaScriptCore's option order and messages (`currency must be a string`, `roundingIncrement must be one of 1, 2, 5,
  …`, `Computed minimumFractionDigits is larger than maximumFractionDigits`, a symbol or BigInt option refused), ICU's
  rounding (the nine `roundingMode`s, `roundingIncrement`, `roundingPriority`, `trailingZeroDisplay`, compact's
  two-significant-digit default, a double's shortest digits as JavaScript picks them, and ICU's quick approximation of
  a double where it divides by an increment other than 1 or 5), standard, scientific, engineering and compact notation
  (carrying into the next power, `mille` for an exact French 1000), the five sign displays, `useGrouping` with each
  style's grouping (en-IN's accounting groups by three), percent, currency (symbol, narrow symbol, code and name;
  accounting; ICU's currency spacing; each currency's digits, in standard notation only) and unit styles (the 45
  sanctioned units and their `-per-` compounds), CLDR's plural rules as ICU applies them (a compact pattern by the
  compacted number, a long name by the whole number, scientific names with the exponent as operand `e`, `many` tried
  first, the integer part as a double), and numbering systems (`-u-nu-` or `numberingSystem`). The data
  (`stdlib/intl_number_data.rs`, 0.9 MB) is generated from Bun 1.4.4 by `tests/recorder/intl-number-data.ts` for the
  20 locales dates have, and another locale formats as the nearest of them, as dates do (`zh-Hant` now resolves to
  `zh-TW` for both). 650 programs (about 73,000 calls; 100 of the programs are seeded random option sets) are recorded
  through 2.4.3's Code Mode (`psychoscript-0.3.0-number-format.json`): 638 identical, and the 12 that format a locale
  without data (`de-AT`, `de-CH`, `fr-CH`, `it-CH`, `pt-PT`, `es-AR`, `es-419`, `zh-HK`, `en-ZA`, `ar-EG`, `hi-IN`,
  `tr-TR`) carry a gap note. A further 900 random programs (108,000 calls) recorded the same way while porting all
  matched and are not kept. `cargo test -p oc-codemode`: 200 passed. A compound unit is its numerator's pattern
  wrapped in its denominator's text, with Bun's own patterns kept where that differs (599 across the 20 locales).
  Approximate: locales outside the 20, and numbering systems: `arab` and `arabext` have their own symbols and affixes,
  the others change only the digits and keep the locale's symbols, which matched for the ones recorded (`thai`, `deva`,
  `beng`, `hanidec`, `fullwide`, `mathbold`, `tamldec`) but is not checked for every system.
- **S9d** (done): the Code Mode language corpus is re-recorded through 2.4.3's Code Mode (psychoscript 0.3.0, Bun 1.4.4,
  `TZ=UTC`, no provider): the 1,943 programs of `cases-2.4.1.json` (278) and `language-2.4.1/` (1,665 in 30 files, the
  400 Intl date calls among them) are now `cases-2.4.3.json` and `language-2.4.3/`, which `tests/upstream_2_4_3.rs`
  replays in place of the 2.4.1 recordings (recorder `tests/recorder/cases-2.4.3.ts`). 31 results changed from 2.4.1's:
  the 12 reworded supported-syntax texts, `String(Symbol.iterator)`, and the 18 records `language-skips-2.4.3.txt` held
  (6 `matchAll`, 2 match `groups`, 2 `Object.fromEntries` of functions, `console.group`, `Symbol.prototype`, `new
  Promise(Symbol)`, `new Uint8Array(1.5)`, `Uint8Array.from(/x/)`, the 2 `Buffer` name lists and
  `Buffer.byteLength(Symbol.iterator)`); `Promise.try(5)`, which the review thought might change, did not. All 1,943
  replay identically with no interpreter change, so the skip list is retired (the check takes no skip file); the
  `libm_dependent` allowance stays. Older notes: the 8 gap notes in `cases-2.3.1.json`/`vm-2.3.0.json` and the 21 "2.4.1
  changed this" skip lines of the replay and extension corpora that named `cases-2.4.1.json` or `language-2.4.1/` now
  name the 2.4.3 files (the `Buffer.byteLength(Symbol.iterator)` note says 2.4.3 changed it again); S9a's "2.4.3 changed
  this" notes each still differ and point at `psychoscript-0.3.0.json`, which keeps its copies of the 18; S9b's
  comparator returning `1n` gives 2.4.3's ToNumber TypeError, checked through 2.4.3. `cargo test -p oc-codemode`: 200
  passed.
- **S10** (done): ocd reports 2.4.3 (`--version`, the service registration, the User-Agent); the release workflows,
  the web UI build and `host.js` use the `v2.4.3` tag, and the web UI built from it serves. The plugin helper bundles
  2.4.3's plugin package: a Promise plugin's API call with an already aborted signal rejects with its reason before it
  starts (#65980; #66041 and #66102 were reverted before the release), an agent a plugin adds starts from 2.4.3's
  `Agent.Info.default` with the `skill *@sha256:*` ask (S0's carry-over), and plugin event subscriptions leave out
  space events. `context.tool.call(name, input)` (#66919): a plugin tool calls another tool the request offers,
  directly or inside Code Mode, by registry ID or Code Mode path, as a call nested in its own under an ID of its own,
  with that tool's input checks, `execute` hooks (whose `info` names the called tool) and permission rules; the
  progress and stop stay the outer call's, and tools such as shell record their work under the call the transcript
  shows. A tool it can't reach (one the agent denies, an unknown name) fails with `No tool named "…" is available to
  this call.`, and a decline still ends the outer call. `Permission.nested` maps a call nested in a nested call to the
  outermost call's row (S1's carry-over). Tests: upstream's `tool.call` registry tests, the plugin agent default, the
  aborted automation delete and the refused empty automation target against the real helper
  (`oc-backend/tests/plugins.rs`, 4), the doubly nested row as a permission unit test. Side by side with the 2.4.3
  binary, every group (340 scenarios; `fcm231_all_flags` is not run, since `all_flags` turns on `machines`, whose
  iroh endpoint is not plain HTTP; no scenario registers a phone, so no push is ever sent), shards rerun alone where
  they differed: **321 of 340 identical**. Fixed: a subagent's `experimental.job.updated` has no location (2.4.3
  runs the job in the global context), and `plugin_copilot_unsynced` waits up to 180 s for its first turn. Left, 19,
  recorded in [PARITY.md](PARITY.md): the shell job event order (`loop_shell_tool`, `tools227_shell`,
  `tools22_repair_builtin`, `session225_tool_misses`, `session241_tool_repair`, `stop_long_run_compaction`); timing
  (`run227_signal`, `video_tool_generate`'s extra progress update, `stop_retry_exhausted`); the order of instantly
  failing calls (`loop_tool_error`) and of tied fuzzy matches (`readonly_fs`); the renames (`cli_help`); the web UI
  the debug build is not pointed at (`errors_not_found`); and opt-in features ported in part: full Code Mode
  (`fcm231_tools`, `fcm231_env_flag`, `fcm231_slow_script`, `session241_structured_order`) and the Console's
  artifacts and watches (`console_artifacts`, `console_watches`). Tests: 3,728 passed, none failed (14 ignored).

## Left after the catch-up

- **Opt-in in a release build, not ported or ported in part:** `codemode_agents` (`agent()`, `llm()`, structured
  output), `mcp_skills` (MCP skills, `mcp.skills.changed`), `model_speeds`, `compaction_jobs` (checkpoint subagent and
  background lists), `browser_stream_tunnel` (the ticketed tunnel; the route answers as a release build does), find in
  session, the rest of `full_codemode` (automation code's shell timeouts, the Bun services), the Console watch and
  artifact fixes, and what 2.4.1 left opt-in. `opencode_api` is never on in a release build.
- **Machines** (`machines`, off in release): the wire protocol is 3 and there is still no upstream worker; ocd keeps
  answering as a release build does.
- **Default-on, not compared side by side:** sending push notifications (upstream would post to its relays; its tests
  stand in), the second ChatGPT account, the local agent CLI changes and web search failover (unit tests and a
  stand-in), and ACP's switch echo tracking and MCP re-add after a Location shutdown (unit tests).
- **Small known differences:** a TUI selection spans every row between its ends, long words wrap by cells where
  OpenTUI also breaks after `/`, ocd writes no OSC 8 hyperlinks, a plugin tool call that names a Code Mode tool
  directly with raw text shows `Arguments provided: {}` where 2.4.3 shows the raw input, and the event-order and
  timing differences above.
