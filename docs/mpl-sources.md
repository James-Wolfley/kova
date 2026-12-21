# Package the MPL sources

Run `python3 scripts/mpl-sources.py` on Linux at the exact release commit.
Use Python 3.12 or later, curl and GNU patch. The script reads the workspace
version, checks `option-ext` against `Cargo.lock` and downloads six pinned
inputs. To build offline, pass `--inputs DIR` with all six files named as
in `INPUTS` in the script. Keep these files outside Git.

The script stages three files under `target/mpl-sources/vX.Y.Z/`. It refuses
to overwrite a stage. Use `--output DIR` for a separate parent directory.

* `kova-mpl-sources-vX.Y.Z.tar.gz` contains the crate, both full Eigen trees,
  the two ORT patches in original form, their upstream license, the notice
  and a per-file `SHA256SUMS`. The ORT tree already includes both patches.
* `MPL-SOURCES.txt` gives recipients the versioned GitHub download URL,
  input URLs and hashes, and the full MPL 2.0 text.
* `MPL-SHA256SUMS` covers the other two files. Record both hashes in the
  verified release records. Checksums alone do not authenticate the files.

## Release checks

1. Compare the extracted trees with the source inputs used for **each**
   distributed build. Check registry replacements, local changes and native
   dependency overrides. Obtain build records tied to the exact Kaldi and
   ORT artifacts or rebuild from recorded sources. The script verifies
   [recipe inputs](redistribution-evidence.md) and the four patched header
   hashes. It cannot establish what went into prebuilt libraries. Hold the
   release if provenance is missing or differs. Update pins, patches, notices
   and tests for any changes. Check other MPL dependencies separately.
2. `scripts/combine-notices.py` appends `MPL-SOURCES.txt` verbatim to the distributed third-party notices
   before packaging and signing. Include the notice with Linux and every
   Windows variant. Keep the existing native and Rust attributions.
3. Provide all three inputs to staging for the matching `vX.Y.Z` tag.
   Commit the reviewed archive under `docs/third-party/` before building.
   Each tag keeps its own copy, so remove the previous archive from the new
   tree. Do not upload it as a release asset.
   `scripts/release.py` checks the embedded notice, both platform copies
   and the SHA-256 of every archived source file against a pinned inventory.
   When dependencies change, review the complete source diff before updating
   `MPL_TREE`. Its input is the original `SHA256SUMS` without the first line
   for the versioned notice. Check the
   repository and tag in the notice. Publish the source before offering the
   binaries. Keep access available to recipients.
4. In a clean directory, download the archive without credentials using
   the release URL in the notice. Copy `MPL-SHA256SUMS` and `MPL-SOURCES.txt`
   from the trusted build records into this directory. Substitute the actual
   tag below and verify the contents.

```sh
tag=v0.1.0
sha256sum -c MPL-SHA256SUMS
tar -xzf "kova-mpl-sources-$tag.tar.gz"
cmp MPL-SOURCES.txt "kova-mpl-sources-$tag/MPL-SOURCES.txt"
cd "kova-mpl-sources-$tag"
sha256sum --quiet -c SHA256SUMS
```

## Local tests

`python3 scripts/test_mpl_sources.py` runs offline checks. Set
`KOVA_MPL_INPUTS` to the same directory used for `--inputs` to also build
the package, verify both checksum lists with GNU sha256sum and compare
every original source file with the packaged trees.
