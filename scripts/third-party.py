"""Print a public attribution index for one manual Kova release."""

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import zipfile

ROOT = Path(__file__).resolve().parents[1]
RUNE = "https://github.com/anomalyco/rune"
TRANSCRIBE = "https://github.com/James-Wolfley/transcribe.cpp"
TRANSCRIBE_REV = "dac142a6a81a5b2965ab148bcabb01613c26a946"
TRANSCRIBE_VERSION = "0.6.0"
TRANSCRIBE_PACKAGES = {"transcribe-cpp", "transcribe-cpp-sys", "transcribe-cpp-types"}
TRANSCRIBE_SOURCE = f"git+{TRANSCRIBE}?rev={TRANSCRIBE_REV}#{TRANSCRIBE_REV}"
TRANSCRIBE_FILES = (
    ("LICENSE", "86a53633b56f6b029d3cb42158bcc7aac0cdff898aceb13e83b93e368bbc4ac6"),
    ("ggml/LICENSE", "94f29bbed6a22c35b992c5c6ebf0e7c92f13b836b90f36f461c9cf2f0f1d010d"),
    ("src/third_party/miniz/LICENSE",
     "6f20fa7672b00e2e975c291df737cf227addf3ad32e36fef3fe0f416e4664d3d"),
    ("src/third_party/silero_vad/LICENSE",
     "2e63e9a38b6e8fc0c7bc37ce174caca1862870856c6daf5697cfb785e925520b"),
)
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
FEATURES = {
    "linux": None,
    "windows-vulkan": "kova-app/ui,kova-app/windows-voice",
}


def metadata(build):
    target = "unknown-linux-gnu" if build == "linux" else "pc-windows-msvc"
    command = ["./scripts/cargo", "metadata", "--locked", "--offline",
               "--format-version", "1", "--filter-platform", "x86_64-" + target]
    if FEATURES[build]:
        command.extend(["--no-default-features", "--features", FEATURES[build]])
    result = subprocess.run(command, cwd=ROOT, capture_output=True)
    if result.returncode:
        raise ValueError("Cargo metadata failed. Populate the locked build cache first.")
    return json.loads(result.stdout)


def dependencies(data):
    packages = {p["id"]: p for p in data["packages"]}
    nodes = {n["id"]: n for n in data["resolve"]["nodes"]}
    workspace = set(data["workspace_members"])
    pending = [i for i in workspace if packages[i]["name"] == "kova-app"]
    if len(pending) != 1:
        raise ValueError("Expected one kova-app workspace member.")
    seen = set()
    while pending:
        key = pending.pop()
        if key in seen:
            continue
        seen.add(key)
        if key not in workspace:
            yield packages[key]
        for dep in nodes[key]["deps"]:
            if any(k["kind"] != "dev" for k in dep["dep_kinds"]):
                pending.append(dep["pkg"])


def attribution(package):
    name, version = package["name"], package["version"]
    source = package["source"] or ""
    license_id = package["license"] or "REVIEW"
    if not (re.fullmatch(r"[\w-]+", name) and re.fullmatch(r"[\w.+-]+", version)
            and re.fullmatch(r"[\w.+()/ -]+", license_id)):
        raise ValueError("Unexpected package fields. Review metadata locally.")
    if source == REGISTRY:
        url = f"https://docs.rs/crate/{name}/{version}/source/"
    elif match := re.fullmatch(r"git\+" + re.escape(RUNE) + r"\.git\?rev=[a-f0-9]+#([a-f0-9]{40})", source):
        url = f"{RUNE}/tree/{match[1]}/"
        return f"| [{name} {version}]({url}) | {license_id} | Review Rune and component notices |"
    elif source == TRANSCRIBE_SOURCE:
        if name not in TRANSCRIBE_PACKAGES or version != TRANSCRIBE_VERSION:
            raise ValueError("Unexpected transcribe.cpp package. Review locally.")
        url = f"{TRANSCRIBE}/tree/{TRANSCRIBE_REV}/"
        links = ", ".join(f"[{path}]({TRANSCRIBE}/blob/{TRANSCRIBE_REV}/{path})"
                          for path, _ in TRANSCRIBE_FILES)
        return f"| [{name} {version}]({url}) | {license_id} | {links} |"
    else:
        raise ValueError("Unrecognized dependency source. Review locally before publishing.")

    # Only conventional public filenames can appear in the index.
    directory = Path(package["manifest_path"]).parent
    links = [f"[{p.name}]({url}{p.name})" for p in sorted(directory.iterdir())
             if p.is_file() and re.fullmatch(
                 r"(LICENSE|LICENCE|COPYING|NOTICE|COPYRIGHT)([._-][a-z0-9.-]+)?", p.name, re.I)]
    return f"| [{name} {version}]({url}) | {license_id} | {', '.join(links) or 'REVIEW'} |"


def runtime(archive, pins=None):
    expected = {
        "onnxruntime.dll": "ONNX Runtime",
        "onnxruntime_providers_shared.dll": "ONNX Runtime",
        "sherpa-onnx-c-api.dll": "sherpa-onnx",
        "sherpa-onnx-cxx-api.dll": "sherpa-onnx",
    }
    rows = []
    with zipfile.ZipFile(archive) as bundle:
        for entry in bundle.infolist():
            name = entry.filename.replace("\\", "/").split("/")[-1].lower()
            if not name.endswith(".dll"):
                continue
            product = expected.pop(name, None)
            if not product:
                raise ValueError("Unexpected or duplicate runtime DLL. Review archive locally.")
            with bundle.open(entry) as stream:
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            if pins is not None and pins.get(name) != digest:
                raise ValueError("Runtime DLL does not match notice inputs.")
            rows.append(f"| {name} | {product} | `{digest}` |")
    if expected:
        raise ValueError("Missing required runtime DLLs.")
    return sorted(rows)


def render(build, rows, dlls):
    lines = [f"# Third-party attribution index: {build}", "",
             "Cargo dependencies including build tools. Verify notices before distribution.", "",
             "| Component and source | Declared license | License and notice files |",
             "|---|---|---|", *rows]
    if dlls:
        lines.extend(["", "## Packaged libraries", "", "| DLL | Supplier or project | SHA-256 |",
                      "|---|---|---|", *dlls])
    elif build != "linux":
        lines.extend(["", "Windows DLLs not inspected."])
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("build", choices=FEATURES)
    parser.add_argument("--zip", type=Path, help="Windows ZIP to inventory")
    args = parser.parse_args()
    if args.zip and args.build == "linux":
        parser.error("--zip requires a Windows build")
    try:
        rows = sorted(attribution(p) for p in dependencies(metadata(args.build)))
        dlls = runtime(args.zip) if args.zip else []
    except ValueError as error:
        parser.error(str(error))
    except (OSError, RuntimeError, zipfile.BadZipFile):
        parser.error("Unable to read the build cache or archive.")

    print(render(args.build, rows, dlls), end="")


if __name__ == "__main__":
    main()
