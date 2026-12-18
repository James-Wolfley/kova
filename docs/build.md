# Build Kova on Linux

Use an x86-64 Linux system with glibc. The Cargo wrapper expects the Linux
x64 static build of Sherpa ONNX. Run these commands from the repository root
as your regular user.

The compiled binary can require a newer glibc than the speech libraries.
The current test build requires glibc 2.44. Check `getconf GNU_LIBC_VERSION`
on the target machine. For an older system, build locally and check the
[native speech build requirements](linux-speech.md).

## Prerequisites

Bootstrap needs Bash, GNU coreutils, `getconf`, `curl`, CA certificates,
GNU tar and `bzip2`. The default build also needs Git, a C/C++ toolchain,
Clang and libclang, CMake, pkg-config, PipeWire and SPA headers, Vulkan
headers and `glslc`, plus desktop development libraries.

For example, on Ubuntu 24.04, install the following packages through your
system package manager:

```text
ca-certificates curl tar bzip2 git build-essential clang libclang-dev
cmake ninja-build pkg-config libpipewire-0.3-dev libspa-0.2-dev
libvulkan-dev glslc libwayland-dev libxkbcommon-dev libx11-dev
libxcb1-dev libxkbcommon-x11-dev libfontconfig1-dev libdbus-1-dev
```

## Prepare a fresh clone

```bash
./scripts/bootstrap-linux.sh
./scripts/cargo --version
./scripts/cargo metadata --locked --no-deps --format-version 1 >/dev/null
```

The script checks SHA-256 pins before running [rustup-init 1.29.4](https://static.rust-lang.org/rustup/archive/1.29.4/x86_64-unknown-linux-gnu/rustup-init.sha256)
or extracting the [Sherpa ONNX 2.0.3 release](https://github.com/k2-fsa/sherpa-onnx/releases/tag/v2.0.3).
Rustup installs the minimal Rust 1.100.1 toolchain and verifies the components
against Rust's distribution manifest. The script keeps Rust, Cargo, the Sherpa
archive and its static libraries in the ignored `.toolchain/` directory.
It leaves shell startup files alone. Use `./scripts/cargo` for every Cargo
command so the build finds both Sherpa and its bundled ONNX Runtime.

Running bootstrap again checks the archive checksum, required library files
and local compiler version. It leaves an existing installation in place.
If a check fails, inspect `.toolchain/` and move it to an unused backup
location before retrying. Keep any local Cargo credentials and caches private.

## Compile

```bash
./scripts/cargo build --locked --release -p kova-app
./target/release/kova --help
```

Cargo fetches locked dependencies from crates.io and GitHub on the first
build. To reduce memory use, prefix the build command with
`CARGO_BUILD_JOBS=4 CMAKE_BUILD_PARALLEL_LEVEL=4`. Voice models are separate
runtime downloads. See [Development](../README.md#development).
