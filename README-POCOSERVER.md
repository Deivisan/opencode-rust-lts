# OpenCode PocoServer Rs (edition for the POCO X5 5G / moonstone)

This branch builds the LTS 2.5.1 line for the **POCO X5 5G** (Snapdragon 695, Kryo 660:
2× Cortex-A78 + 6× Cortex-A55, ARMv8.2-A with AES/SHA1/SHA2/PMULL, **no** SVE/SVE2,
SHA3, BF16 or I8MM).

It is the same `ocd` crate as the rodin edition, built with two differences that matter:

| | rodin edition (`lts/2.5.1`) | PocoServer edition (this branch) |
|---|---|---|
| Rust target | `aarch64-unknown-linux-gnu` (glibc 2.43) | `aarch64-unknown-linux-gnu.2.17` |
| CPU flags | `-C target-cpu=cortex-a725 -C target-feature=+aes,+sha2,+sha3` | none (generic ARMv8-A) |
| Runs on Snapdragon 695 | no: SIGILL | yes |
| Product name | OpenCode Rodin Rs / `OpenCode-Rodin` | OpenCode PocoServer Rs / `PocoServer` |

## Build

```sh
rustup toolchain install 1.99.0 --profile minimal --target aarch64-unknown-linux-gnu
python3 -m venv .zig && .zig/bin/pip install cargo-zigbuild==0.24.0 ziglang==0.17.0
ln -sf "$(.zig/bin/python -c 'import ziglang,os;print(os.path.join(os.path.dirname(ziglang.__file__),"zig"))')" .zig/bin/zig
export PATH="$PWD/.zig/bin:$PATH"

# web UI archive (once; needs bun and the pinned upstream commit, see scripts/build-web-ui.sh)
scripts/build-web-ui.sh /path/to/opencode-v2.5.1-checkout .cache/web-ui/app-archive.bin

OCD_BUILD_VERSION=2.5.1-pocoserver.1 \
OCD_RELEASE_PLATFORM=linux-arm64-pocoserver-glibc2.17 \
OCD_WEB_UI_ARCHIVE="$PWD/.cache/web-ui/app-archive.bin" \
  cargo zigbuild --release --locked -p ocd --target aarch64-unknown-linux-gnu.2.17
```

The GitHub Actions workflow is `.github/workflows/release-pocoserver.yml`
(`workflow_dispatch`, version input, optional tag to attach the asset to a release).

## Verify

```sh
file target/aarch64-unknown-linux-gnu/release/ocd    # ARM aarch64, dynamically linked
objdump -T target/aarch64-unknown-linux-gnu/release/ocd | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -1  # GLIBC_2.17
qemu-aarch64-static -cpu cortex-a78ae -L /usr/aarch64-linux-gnu \
  target/aarch64-unknown-linux-gnu/release/ocd --version
```

A build with `-C target-cpu=cortex-a725` dies with `Illegal instruction` (rc 132) under
`-cpu cortex-a78ae`; that is the check this edition must keep passing.

## Install

```sh
tar xzf ocd-v2.5.1-pocoserver.1-linux-arm64-glibc2.17.tar.gz
install -m755 ocd-v2.5.1-pocoserver.1-linux-arm64-glibc2.17/PocoServer ~/.local/bin/PocoServer
ln -sf PocoServer ~/.local/bin/opencode        # optional: the name other tools call
PocoServer --version                            # OpenCode PocoServer Rs v2.5.1-pocoserver.1 (opencode 2.5.1)
```

It uses the same data folder as opencode (`~/.local/share/opencode`). Back up
`opencode.db` before the first run: 2.5.1 migrates the schema, and an older Bun build may
not be able to open the migrated database again.

## Scope

Only the product name and the build target differ from `lts/2.5.1`; sessions, config,
HTTP API, ACP and `OPENCODE_*` variables stay compatible. Keep this branch on the 2.5.1
LTS line and cherry-pick from `lts/2.5.1` when that line moves.
