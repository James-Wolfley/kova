# Credits outside Cargo license files

Both `scripts/notices.py` and `scripts/combine-notices.py` include these
files offline. `scripts/notices.py` checks their SHA-256 digests. Review
the inputs before changing the pins. The scripts check the configured
toolchain version and the relevant Cargo versions and Rune revision.
Verify the build's actual compiler, headers and embedded assets separately.

## All four builds

* `common.txt` preserves Chromium credits in AccessKit's
  [lib.rs](https://github.com/AccessKit/accesskit/blob/f3026222559c7f5f46d8f25cb7404de68eb149f0/accesskit/src/lib.rs)
  and [consumer sources](https://docs.rs/crate/accesskit_consumer/0.39.3/source/src/).
  The 2021 line also covers Rune's Windows adapter. Both AccessKit revisions
  carry `LICENSE.chromium` with SHA-256
  `845022e0c1db1abb41a6ba4cd3c4b674ec290f3359d9d3c78ae558d4c0ed9308`.
  Rune's separate cursor credits remain in `THIRD_PARTY_NOTICES.md`.
* The [SQLite amalgamation](https://docs.rs/crate/libsqlite3-sys/0.35.0/source/sqlite3/sqlite3.c)
  supplied the public domain statement. The SQLite 3.50.2 source ID ending
  in `c91db19e3079` was present in each inspected executable.
* The `spirv` crate uses SDK 1.4.341.0 definitions even on Windows CPU.
  Keep the [grammar credit](https://github.com/KhronosGroup/SPIRV-Headers/blob/vulkan-sdk-1.4.341.0/include/spirv/unified1/spirv.core.grammar.json)
  and first section of its repository license, including the standards warning.
* `rust-library.txt` comes from `share/doc/rust/COPYRIGHT-library.html`
  plus the in-tree terms under `licenses/` in the Linux x64 Rust 1.100.1
  toolchain. The inspected executables contain compiler commit `20ddd0171`.
  The report covers multiple targets, including SGX dependencies. Its
  inclusion does not imply those targets' code ships. The upstream report
  leaves the file name blank for the University of Illinois entry.

Regenerate with the pinned Rust documentation installed. The helper checks
the source hashes, decodes HTML entities, strips trailing whitespace and
numbers identical license bodies. Compare before replacing the snapshot.

```sh
python3 scripts/rust-library-notices.py > target/rust-library.txt
cmp target/rust-library.txt docs/credits/rust-library.txt
python3 scripts/public-scan.py docs/credits/*.txt
python3 scripts/test_notices.py
```

## Linux

`linux.txt` includes the 2017 Chromium attribution from Rune's
[AT-SPI sources](https://github.com/anomalyco/rune/tree/21b8b993dd96148fcda3d74081eb30c9cf01a5e6/vendor/accesskit_atspi_common/src),
the [executor's zbus credit](https://github.com/anomalyco/rune/blob/21b8b993dd96148fcda3d74081eb30c9cf01a5e6/vendor/accesskit_unix/src/executor.rs)
and the MIT terms in `zbus` 5.19.0. The Cantarell attribution comes from
the font's name ID 0. The complete font matched bytes in the Linux
executable, SHA-256 `d15f25bcdaba2e25f54c32d4e29e68fedeb1b7a1d8fbc83f7c4475916e93b55f`.
The OFL 1.1 text comes from Rune's `crates/rune-kit-core/assets/math/OFL.txt`.

## Linux and both Windows GPU variants

`vulkan.txt` covers the Vulkan SDK headers, including the CUDA build's
Vulkan fallback. Linux compiler dependency files list `vulkan/vulkan.hpp`
and `spirv/unified1/spirv.hpp`. The cross-build include directories linked
to the same installed headers. The checked headers matched upstream
Vulkan-Headers v1.4.363 and SPIRV-Headers vulkan-sdk-1.4.363.0.
The latter's license matches the 1.4.341.0 copy, SHA-256
`ea43b1de38a6f90c488800d66dec1ed671e68cda530266bc96951fb5b6307613`.
Keep the loader, drivers and Visual C++ runtime external as described in
[the native inventory](../native-notices.md).
