# Release builds on Linux

Use a clean `prod` checkout with Bubblewrap, user namespaces, Python 3,
the project `.toolchain`, and the usual native or cross dependencies.
Set `PUBLIC_TOOLCHAIN` or `CROSS_TOOLS` to select alternate prepared caches.
The wrapper copies them into fresh staging space for each build. Allow space
for a full copy on filesystems without reflinks.

```sh
./scripts/public-build.sh linux vulkan
./scripts/public-build.sh linux cuda
./scripts/public-build.sh windows cpu
./scripts/public-build.sh windows vulkan
./scripts/public-build.sh windows cuda
```

The wrapper forwards `KOVA_UPDATE_URL`, `KOVA_UPDATE_PUBLIC_KEY`,
`CMAKE_CUDA_ARCHITECTURES` and `XWIN_ACCEPT_LICENSE` when set.
See `docs/windows.md` for SDK licensing. The sandbox retains networking
for dependency downloads. It builds a Git archive in `/src` with a fresh
home and hostname. Native compilers that ignore prefix maps can retain
these generic paths.

Use only the path printed on stdout after success. A failed build leaves
any previous output untouched. The unsigned Linux executable or Windows
ZIP lands in `target/public/<platform>-<backend>/`. Run the scan again
on final files before publishing, including any repackaged or signed files:

```sh
python3 scripts/public-scan.py target/public/linux-vulkan/kova
python3 scripts/public-test.py
```

The scanner checks raw bytes and decompressed ZIP members for home paths,
the local login and hostname, the checkout and supplied build roots. It
checks UTF-8 and both UTF-16 byte orders. Pass repeated `--forbid STRING`
to either command for other private identifiers, including names and
addresses from other machines. Use `--build-root PATH` with the scanner
for other build directories. It cannot detect arbitrary compressed data
inside executables or infer unknown personal identifiers. Fix the source
or replace a leaking dependency before signing.
