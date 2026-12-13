# PocoServer edition

This branch (`lts/2.5.1-pocoserver`) builds the 2.5.1 LTS line for the **POCO X5 5G**
(Snapdragon 695, Kryo 660: 2× Cortex-A78 + 6× Cortex-A55, ARMv8.2-A, no SVE/SVE2, no
SHA3/BF16/I8MM) as the product **OpenCode PocoServer Rs**, binary `PocoServer`.

Canonical document, kept next to the code and shipped inside the tarball:
[`../README-POCOSERVER.md`](../README-POCOSERVER.md).

- Build target: `aarch64-unknown-linux-gnu.2.17`, generic ARMv8-A (no `-C target-cpu`),
  `cargo-zigbuild` + zig 0.17.0, Rust 1.99.0.
- Workflow: `.github/workflows/release-pocoserver.yml` (dispatch-only; optional tag to
  attach the asset to a release).
- Why not the rodin asset: it is `-C target-cpu=cortex-a725` (SVE2/I8MM) and needs
  GLIBC_2.39; on the X5 it dies with `Illegal instruction`.
- What did **not** change (compatibility): the `opencode` command name, the data folders
  `~/.local/share/opencode` and `~/.config/opencode`, the `OPENCODE_*` variables, the
  database schema, ACP and the existing flags. See `RENAMES.md` for the full list.
