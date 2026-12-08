# Benchmarks — Rust port vs upstream Bun build (measured on device)

Device: POCO X7 Pro (`rodin`), Dimensity 8400-Ultra (8× Cortex-A725),
12 GB RAM, Arch Linux ARM chroot (glibc 2.43). All numbers below are
end-to-end on-device measurements from this fork's records
(`docs/LTS-RODIN.md` in the fork); conditions and caveats stated per table.
Third-party/vendor claims are never presented as our results.

## Server memory: Rust port vs upstream opencode (Bun)

Isolated sandboxes, prebuilt v0.5.5-era binaries (2026-12-08 device tests):

| Scenario | Rust port (PSS) | Upstream Bun build (PSS) |
|---|---:|---:|
| Server idle, cold | **32.6 MiB** | 282–316 MiB |
| Server idle, warm (after 1st session) | **115 MiB** | 282–316 MiB |
| Tree with 4 real MCP servers (65–72 tools) | **399–411 MiB** | ~700–750 MiB (−40–45%) |

Server startup (Rust, sandbox): 0.031–0.181 s to serving;
OpenAPI surface verified identical (205 ops = upstream 2.4.5 at the time);
session CRUD via API OK; ACP handshake complete (protocolVersion 1).

Reading: a ~3–9× idle-memory reduction vs the Bun build on the same
device, ~40–45% with MCPs attached. The upstream TS build is already fast
in wall-clock terms; the Rust port preserves that behavior (the fork's
side-by-side parity runs are in the upstream spirit: identical outputs on
the vast majority of scenarios) while using a fraction of the resident
memory — which is what makes a full agent server viable as an always-on
service on a phone.

## Allocator tournament (same Rust binary, device, medians of 3)

Post-burst retained PSS (+5 s idle), identical workload:

| Allocator | Startup | PSS post-burst | PSS retained |
|---|---:|---:|---:|
| mimalloc (fork default) | 56 ms | 139 MiB | **139 MiB** |
| jemalloc (tikv, bg threads) | 58 ms | 264 MiB | 154 MiB |
| system glibc | 57 ms | 334 MiB | 334 MiB |

Startup is allocator-independent here (~56–58 ms); mimalloc wins on
retained memory after bursts (glibc keeps all 334 MiB), which matters on
a 12 GB device that also runs the Android system.

## 2.4.6 port (this offer) — regression check

The 2.4.6 catch-up is a parity port, not an optimization pass; it must not
regress the numbers above. Per-batch CI gates (ARM runners) are green
(run ids in MIGRATION_NOTES.md). On-device smoke of the release binary
(same sandbox protocol as the baseline table: startup to first HTTP
response, idle PSS, PSS after session CRUD, new context-usage endpoints):
[fill with v0.5.9 measurements before opening the PR]

Baseline protocol note (v0.5.8 binary, measured 2026-12-08): startup
0.29 s to first HTTP 200 in sandbox; idle PSS ~12–32 MiB depending on
page-cache state; ~115–125 MiB after first session CRUD. PSS includes
file-backed shared pages, so cold/warm variance across runs is expected;
compare only same-protocol pairs.
