# Release builds on Linux

Use a clean `prod` checkout on Linux x86-64 with Python 3.11+ and the
project `.toolchain`. Linux builds need rootless Podman and GNU `readelf`.
Windows builds need Bubblewrap, user namespaces and the cross dependencies.
Set `PUBLIC_TOOLCHAIN` or `CROSS_TOOLS` to select alternate prepared caches.
The wrapper copies them into fresh staging space for each build. Allow space
for a full copy on filesystems without reflinks.

## Prepare the Linux builder

Build the Ubuntu 22.04 image as your regular user. Use an empty build
context so Podman receives only the Containerfile. Image preparation
needs network access. The Ubuntu and uv images are pinned by digest.
The package repositories can change, so record the resulting image ID
and use the same local image for both native libraries and Kova.

```sh
context=$(mktemp -d)
podman build -t localhost/kova-builder:jammy -f scripts/linux-builder.Containerfile "$context"
rmdir "$context"
podman image inspect --format '{{.Id}}' localhost/kova-builder:jammy
./scripts/cargo fetch --locked --target x86_64-unknown-linux-gnu
```

Use the pinned toolchain including the components in `rust-toolchain.toml`.
Prepare the cache named by `PUBLIC_TOOLCHAIN` separately if you override it.
The Linux application build runs offline and never pulls an image. It
starts `kova --version` inside Jammy. The host checks the executable's
imported symbol versions before moving it to the output directory and
again before signing. The limits are `GLIBC_2.35`, `GLIBCXX_3.4.30` and
`CXXABI_1.3.13`. Also test audio, graphics and setup on the oldest
supported desktop. The symbol checks cannot verify those workflows.

## Stage reviewed libraries and build

For each platform, put the reviewed native speech libraries in
`target/native/<platform>/lib` and their trusted `SHA256SUMS` beside
the `lib` directory. Use `linux` or `windows` for `<platform>`. See the
[Linux source build and staging instructions](../docs/linux-speech.md).
The checksum list must cover exactly the names in `scripts/native_inputs.py`,
one lowercase SHA-256, two spaces and a bare filename per line. Take these
hashes from the verified native build records. Keep the records with
the [source comparisons](../docs/mpl-sources.md). The wrapper copies only
listed files, checks the copies and uses them for linking and packaging.
Missing inputs stop the build. Local development builds still use the
upstream archives by default.

```sh
./scripts/public-build.sh linux
./scripts/public-build.sh windows
```

Public builds use Vulkan and the committed update feed and key. The wrapper
forwards `XWIN_ACCEPT_LICENSE` when set.
Keep local binaries out of Git and public releases.
See `docs/windows.md` for SDK licensing. The Windows sandbox retains networking
for dependency downloads. Both platforms build a Git archive in `/src` with a fresh
home and hostname. Native compilers that ignore prefix maps can retain
these generic paths.

Use only the paths printed on stdout after success. A failed build leaves
any previous output untouched. The unsigned Linux executable or Windows
downloads land in `target/public/<platform>-vulkan/`. On Windows,
`kova-windows-x64.exe` is the main user download and
`kova-windows-x64.zip` remains the legacy signed in-app update payload.
Run the scan again on final files before publishing, including any repackaged
or signed files:

```sh
python3 scripts/public-scan.py target/public/linux-vulkan/kova
python3 -B scripts/linux_abi.py target/public/linux-vulkan/kova
python3 scripts/public-scan.py target/public/windows-vulkan/kova-windows-x64.exe \
    target/public/windows-vulkan/kova-windows-x64.zip
python3 -B scripts/release_test.py
python3 -B scripts/public-test.py
```

The scanner checks raw bytes and decompressed ZIP members for home paths,
the local login and hostname, the checkout and supplied build roots. It
checks UTF-8 and both UTF-16 byte orders. Pass repeated `--forbid STRING`
to either command for other private identifiers, including names and
addresses from other machines. Use `--build-root PATH` with the scanner
for other build directories. It cannot detect arbitrary compressed data
inside executables or infer unknown personal identifiers. Fix the source
or replace a leaking dependency before signing.
