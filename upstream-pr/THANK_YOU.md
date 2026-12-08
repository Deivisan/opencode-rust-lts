# A note to the ocd maintainer — draft (review before sending)

Disclosure: this note was drafted with AI assistance and reviewed/edited
by me before sending. The port work behind it was executed the same way:
AI subagents wrote code in isolated worktrees, CI was the judge, and I
integrated, reviewed and fixed what came back. Errors happened along the
way — compile cycles, a few wrong test expectations of our own making —
and each one was caught by a gate and corrected; the final tree is green.
I'd rather say that plainly than polish it away.

---

Hi — thank you for porting opencode to Rust.

That work is the reason this fork exists. On this phone (POCO X7 Pro,
Dimensity 8400-Ultra, 12 GB), a native ARM build is the difference
between an agent server that fits alongside Android and one that doesn't.
Our device measurements (details in BENCHMARKS.md): idle PSS around
32.6 MiB cold / 115 MiB warm for the Rust server versus 282–316 MiB for
the upstream Bun build on the same hardware, and roughly 40–45% less
memory with four real MCP servers attached (399–411 MiB vs ~700–750 MiB).
The upstream build is genuinely fast — the port keeps that behavior and
parity — it just costs several times the memory to do it.

We've since carried the fork to opencode 2.4.6 (the PR draft alongside
this note). I'm offering that port back, in whatever form is useful:
cherry-pickable per batch, the migration notes as a reference, or nothing
at all if your plans have moved elsewhere. My visual customizations and
device-specific build paths are ours alone and are listed separately as
exclusions — nothing about this fork's look is being proposed; your
identity for ocd is yours.

Whenever I can contribute upstream, I will — this is a standing offer,
not a one-off. Fixes and odd corners we hit on ARM hardware will keep
coming from this fork as we maintain the LTS line.

Thanks again for the port that made all of this possible.

— Deivison Santana (@Deivisan, Deivisan/opencode-rust-lts)
