"""Stage verified prod artifacts for manual GitHub upload. No network or tagging."""

import argparse
import base64
import getpass
import hashlib
import json
import mmap
import platform
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import tomllib
import zipfile
from pathlib import Path
from urllib.parse import urlsplit

sys.dont_write_bytecode = True
from cross import package
from linux_abi import check_linux_version_requirements
from native_inputs import inventory

ROOT = Path(__file__).resolve().parents[1]
PIN = "crates/kova-app/src/update-key.txt"
DOWNLOAD = "https://github.com/James-Wolfley/kova/releases/download"
SOURCE = "https://raw.githubusercontent.com/James-Wolfley/kova/refs/tags"
FEED = "https://github.com/James-Wolfley/kova/releases/latest/download"
LINUX = "linux-x86_64"
WINDOWS = "windows-x86_64-vulkan"
LINUX_TEXTS = (Path("LICENSE"), Path("target/notices/linux-vulkan") / package.NOTICES)
WINDOWS_EXE = Path("target/public/windows-vulkan/kova-windows-x64.exe")
INPUTS = {
    LINUX: Path("target/public/linux-vulkan/kova"),
    WINDOWS: Path("target/public/windows-vulkan/kova-windows-x64.zip"),
}
STABLE = re.compile(r"(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}")
VERSION = re.compile(STABLE.pattern + r"(?:-(alpha|beta|dev|rc)\.(0|[1-9][0-9]*))?")


def precedence(version):
    match = VERSION.fullmatch(version)
    if not match:
        raise ValueError("Expected X.Y.Z or a numbered Kova pre-release")
    core = tuple(map(int, version.partition("-")[0].split(".")))
    return (*core, not match[1], match[1] or "", int(match[2] or 0))


def b64(data):
    return base64.b64encode(data).decode("ascii")


def digest(path, limit_mib=512):
    if not path.is_file() or not 0 < path.stat().st_size <= limit_mib * 1024**2:
        raise ValueError(f"Unsupported artifact size: {path}")
    with path.open("rb") as src:
        return hashlib.file_digest(src, "sha256").hexdigest()


def linux_version(binary):
    machine = platform.machine()
    arch = {"x86_64": 62, "aarch64": 183}.get(machine)
    if platform.system() != "Linux" or not arch:
        raise ValueError("Run on the target Linux host")
    with binary.open("rb") as src:
        header = src.read(20)
    if header[:6] != b"\x7fELF\x02\x01" or int.from_bytes(header[18:20], "little") != arch:
        raise ValueError("Expected a native Linux ELF binary")
    name, _, version = subprocess.check_output([binary, "--version"], text=True).strip().partition(" ")
    if name != "kova" or not VERSION.fullmatch(version):
        raise ValueError("Expected a Kova release version")
    return f"linux-{machine}", version


def public_key(key):
    der = subprocess.check_output(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"])
    if len(der) != 44 or der[:-32] != bytes.fromhex("302a300506032b6570032100"):
        raise ValueError("Expected an Ed25519 key")
    return b64(der[-32:])


def check_metadata(url, days):
    parts = urlsplit(url)
    if parts.scheme != "https" or not parts.hostname or parts.username is not None or parts.fragment:
        raise ValueError("Expected HTTPS artifact URL without credentials or fragment")
    if not 1 <= days <= 90:
        raise ValueError("Validity must be 1 to 90 days")


def sign(key, target, version, size, sha256, url, days):
    check_metadata(url, days)
    payload = json.dumps({
        "schema": "kova-release-v1", "target": target, "version": version,
        "expires": int(time.time()) + days * 86400, "size": size, "sha256": sha256, "url": url,
    }, separators=(",", ":")).encode()
    with tempfile.TemporaryDirectory() as tmp:
        message = Path(tmp) / "manifest"
        message.write_bytes(payload)
        signature = subprocess.check_output([
            "openssl", "pkeyutl", "-sign", "-inkey", key, "-rawin", "-in", message
        ])
    envelope = json.dumps({"payload": b64(payload), "signature": b64(signature)})
    if len(envelope) >= 32768:
        raise ValueError("Oversized metadata")
    return envelope


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True).strip()


def check_prod(commit, version, key):
    if git("branch", "--show-current") != "prod" or git("rev-parse", "HEAD") != commit:
        raise ValueError("Check out prod at the full verified commit SHA")
    if git("status", "--porcelain", "--untracked-files=all"):
        raise ValueError("Expected a clean prod checkout")
    git("merge-base", "--is-ancestor", "HEAD", "refs/heads/main")
    workspace = tomllib.loads(git("show", "HEAD:Cargo.toml"))["workspace"]["package"]
    if workspace["version"] != version or not STABLE.fullmatch(version):
        raise ValueError("Expected the prod workspace version")
    current = precedence(version)
    for tag in git("tag", "--list", "v*").splitlines():
        if VERSION.fullmatch(tag[1:]) and precedence(tag[1:]) >= current:
            raise ValueError(f"Version must exceed {tag}")
    if key.is_relative_to(ROOT) or not key.is_file() or key.stat().st_mode & 0o077:
        raise ValueError("Use an owner-only signing key outside the checkout")
    pin = git("show", f"HEAD:{PIN}")
    if pin != public_key(key):
        raise ValueError("Signing key does not match the committed update pin")
    return pin


def private_markers(users):
    home = str(Path.home())
    names = {getpass.getuser(), Path.home().name, *users}
    # Generic system accounts also occur in library symbols and error messages.
    names -= {"", "root", "user", "build", "runner"}
    names.update(users)
    strings = {home, home.replace("/", "\\")}
    for folder in ("home", "users", "Users", "USERS"):
        strings.update((f"/{folder}/", f"\\{folder}\\"))
    for name in names:
        if not name:
            raise ValueError("Empty private username")
        strings.update((name, name.lower(), name.upper(), name.capitalize()))
    return {s.encode(enc) for s in strings for enc in ("utf-8", "utf-16le")}


def check_contents(path, markers, pin=None, version=None, target=None):
    with path.open("rb") as src, mmap.mmap(src.fileno(), 0, access=mmap.ACCESS_READ) as data:
        for marker in markers:
            at = data.find(marker)
            while at >= 0:
                # Same upstream static library prefix as public-scan.py.
                prefix = b"/home/runner/work/sherpa-onnx/sherpa-onnx/"
                if marker != b"/home/" or data[at:at + len(prefix)] != prefix:
                    raise ValueError(f"Private path or username in {path.name}")
                at = data.find(marker, at + 1)
        if re.search(rb"-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----\s+[A-Za-z0-9+/]{16}", data):
            raise ValueError(f"Private key material in {path.name}")
        if pin and data.find(pin.encode()) < 0:
            raise ValueError(f"Missing update pin in {path.name}")
        # The Windows UI embeds this label. Never run a Windows executable on the signer.
        if version and not re.search(rb"Kova v" + re.escape(version.encode()) + rb"(?![0-9.+-])", data):
            raise ValueError("Wrong Windows version")
        if target and data.find(f"{FEED}/kova-{target}.json".encode()) < 0:
            raise ValueError(f"Missing public Vulkan feed in {path.name}")


def check_windows_setup(path, archive_path, markers):
    check_contents(path, markers)
    size = path.stat().st_size
    if size <= package.FOOTER.size:
        raise ValueError(f"Invalid Windows setup executable: {path.name}")
    with path.open("rb") as exe, archive_path.open("rb") as archive:
        if exe.read(2) != b"MZ":
            raise ValueError(f"Invalid Windows setup executable: {path.name}")
        exe.seek(-package.FOOTER.size, 2)
        magic, offset, length = package.FOOTER.unpack(exe.read(package.FOOTER.size))
        if (magic != package.FOOTER_MAGIC or not 0 < offset < size
                or not 0 < length <= 2 * 1024**3 or length != archive_path.stat().st_size
                or offset + length + package.FOOTER.size != size):
            raise ValueError(f"Invalid Windows setup footer: {path.name}")
        exe.seek(offset)
        while chunk := archive.read(1024 * 1024):
            if exe.read(len(chunk)) != chunk:
                raise ValueError(f"Windows setup payload mismatch: {path.name}")


def check_windows(path, version, pin, markers):
    required = {"kova.exe", "windows.md", *package.RUNTIME, *package.TEXT_LIMITS}
    with path.open("rb") as src:
        header = src.read(4)
        src.seek(-22, 2)
        if header != b"PK\x03\x04" or src.read(4) != b"PK\x05\x06":
            raise ValueError("Unexpected bytes outside ZIP")
    with tempfile.TemporaryDirectory() as tmp, zipfile.ZipFile(path) as archive:
        root = Path(tmp)
        entries = archive.infolist()
        names = {entry.filename for entry in entries}
        if names != required or len(entries) != len(names) or archive.comment:
            raise ValueError("Unexpected Windows ZIP contents")
        if sum(entry.file_size for entry in entries) > 2 * 1024**3:
            raise ValueError("Oversized Windows package")
        for entry in entries:
            if (entry.orig_filename != entry.filename or entry.comment or entry.extra
                    or stat.S_ISLNK(entry.external_attr >> 16) or not entry.file_size):
                raise ValueError("Unexpected ZIP member metadata")
            file = root / entry.filename
            if file.name in package.TEXT_LIMITS and entry.file_size > package.TEXT_LIMITS[file.name]:
                raise ValueError(f"Oversized notice file: {file.name}")
            with archive.open(entry) as src, file.open("xb") as dest:
                shutil.copyfileobj(src, dest)
            if file.name == "kova.exe":
                check_contents(file, markers, pin, version, WINDOWS)
            else:
                check_contents(file, markers)
                if file.name in package.TEXT_LIMITS:
                    package.check_text(file)
                if file.name == "LICENSE" and file.read_bytes() != (ROOT / "LICENSE").read_bytes():
                    raise ValueError("Wrong bundled license")
                if file.name == "windows.md" and file.read_bytes() != (ROOT / "docs/windows.md").read_bytes():
                    raise ValueError("Wrong bundled documentation")
        pins = inventory("windows", ROOT / "target/native/windows/SHA256SUMS")
        for name in package.RUNTIME:
            if digest(root / name) != pins[name]:
                raise ValueError(f"Unreviewed Windows DLL: {name}")
        package.runtime_files(root, root)


def mpl_files(tag):
    folder = Path("target/mpl-sources") / tag
    return tuple(folder / name for name in (
        f"kova-mpl-sources-{tag}.tar.gz", "MPL-SOURCES.txt", "MPL-SHA256SUMS"
    ))


# SHA-256 of the ordered source checksum lines produced by mpl-sources.py.
# Only MPL-SOURCES.txt varies with Kova's version. Verify it separately.
MPL_TREE = "ec2f14225add5424da8c9a9292ed7f107c03e8dd9416c9b3051bac7680eead90"


def check_source_archive(path, notice):
    prefix = path.name.removesuffix(".tar.gz") + "/"
    lines = bytearray()
    total = 0
    complete = False
    with tarfile.open(path, "r|gz") as tar:
        for member in tar:
            total += member.size
            if (complete or not member.isfile() or not member.name.startswith(prefix)
                    or not 0 <= member.size <= 2**20 or total > 64 * 2**20
                    or len(lines) > 2**20):
                raise ValueError("Invalid MPL source member")
            name = member.name[len(prefix):]
            data = tar.extractfile(member).read()
            if name == "SHA256SUMS":
                first = f"{hashlib.sha256(notice).hexdigest()}  MPL-SOURCES.txt\n".encode()
                if data != first + lines or hashlib.sha256(lines).hexdigest() != MPL_TREE:
                    raise ValueError("Unexpected MPL source tree")
                complete = True
            elif member.offset == 0:
                if name != "MPL-SOURCES.txt" or data != notice:
                    raise ValueError("Wrong embedded MPL source notice")
            else:
                lines.extend(f"{hashlib.sha256(data).hexdigest()}  {name}\n".encode())
    if not complete:
        raise ValueError("Missing MPL source inventory")


def stage_sources(staged, tag, hashes, key, markers):
    archive, notice, sums = mpl_files(tag)
    for path in (archive, notice, sums):
        src = ROOT / path
        if src.is_symlink() or not src.is_file() or src.samefile(key):
            raise ValueError("Expected regular MPL source files")
        dest = staged / path.name
        shutil.copyfile(src, dest)
        if digest(dest, 64) != hashes[str(path)]:
            raise ValueError("MPL checksum mismatch")
        check_contents(dest, markers)
    expected = "".join(f"{hashes[str(p)]}  {p.name}\n" for p in (archive, notice))
    if (staged / sums.name).read_text() != expected:
        raise ValueError("Wrong MPL checksum list")
    text = (staged / notice.name).read_bytes()
    if f"{SOURCE}/{tag}/docs/third-party/{archive.name}\n".encode() not in text:
        raise ValueError("Wrong MPL source URL")
    check_source_archive(staged / archive.name, text)
    tracked = ROOT / "docs/third-party" / archive.name
    git("ls-files", "--error-unmatch", f"docs/third-party/{archive.name}")
    if tracked.is_symlink() or not tracked.is_file() or digest(tracked) != hashes[str(archive)]:
        raise ValueError("Repository MPL archive differs from verified sources")
    with zipfile.ZipFile(staged / INPUTS[WINDOWS].name) as windows:
        if (text not in windows.read(package.NOTICES)
                or text not in (staged / package.NOTICES).read_bytes()):
            raise ValueError("Missing MPL source notice")


def stage(args):
    key = args.key.resolve(strict=True)
    pin = check_prod(args.verified_commit, args.version, key)
    markers = private_markers(args.private_user)
    hashes = {}
    for line in args.checksums.read_text().splitlines():
        sha, _, name = line.partition("  ")
        if not re.fullmatch("[0-9a-f]{64}", sha) or name in hashes:
            raise ValueError("Expected unique sha256sum lines")
        hashes[name] = sha
    tag = f"v{args.version}"
    if set(hashes) != set(map(str, (*INPUTS.values(), WINDOWS_EXE, *LINUX_TEXTS, *mpl_files(tag)))):
        raise ValueError("Expected checksums for both Vulkan builds, Windows setup, Linux license files and MPL sources")
    out = ROOT / "target" / "releases" / tag
    if out.exists() or out.is_symlink():
        raise ValueError(f"Stage already exists: {out}")
    out.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=out.parent) as tmp:
        staged = Path(tmp)
        for source in LINUX_TEXTS:
            original = ROOT / source
            package.check_text(original)
            if original.samefile(key):
                raise ValueError("Invalid notice source")
            text = staged / source.name
            shutil.copyfile(original, text)
            package.check_text(text)
            if digest(text) != hashes[str(source)]:
                raise ValueError(f"Verified checksum mismatch: {source}")
            check_contents(text, markers)
        verified = {}
        for target, source in INPUTS.items():
            artifact = staged / ("kova-linux-x64" if target == LINUX else source.name)
            original = ROOT / source
            if original.is_symlink() or not original.is_file() or original.samefile(key):
                raise ValueError(f"Expected regular release artifact: {source}")
            shutil.copy(original, artifact)
            sha = digest(artifact, 512 if target == LINUX else 1024)
            if hashes[str(source)] != sha:
                raise ValueError(f"Verified checksum mismatch: {source}")
            if target == LINUX:
                check_contents(artifact, markers, pin, target=LINUX)
                check_linux_version_requirements(artifact)
                if linux_version(artifact) != (target, args.version):
                    raise ValueError("Wrong Linux target or version")
                expected = b"\n".join((staged / path.name).read_bytes() for path in LINUX_TEXTS)
                if subprocess.check_output([artifact, "licenses"]) != expected:
                    raise ValueError("Wrong bundled Linux licenses")
            else:
                check_contents(artifact, markers)
                check_windows(artifact, args.version, pin, markers)
            verified[target] = artifact, sha
        exe_source = ROOT / WINDOWS_EXE
        if exe_source.is_symlink() or not exe_source.is_file() or exe_source.samefile(key):
            raise ValueError(f"Expected regular release artifact: {WINDOWS_EXE}")
        exe_artifact = staged / WINDOWS_EXE.name
        shutil.copyfile(exe_source, exe_artifact)
        exe_sha = digest(exe_artifact, 1024 + 64)
        if hashes[str(WINDOWS_EXE)] != exe_sha:
            raise ValueError(f"Verified checksum mismatch: {WINDOWS_EXE}")
        check_windows_setup(exe_artifact, verified[WINDOWS][0], markers)
        stage_sources(staged, tag, hashes, key, markers)
        # Downloads carry notices. The tagged repository hosts the source archive.
        for path in (*LINUX_TEXTS, *mpl_files(tag)):
            (staged / path.name).unlink()
        # Never use the signing key until every package has passed review checks.
        for target, (artifact, sha) in verified.items():
            url = f"{DOWNLOAD}/{tag}/{artifact.name}"
            envelope = sign(key, target, args.version, artifact.stat().st_size, sha, url, args.days)
            (staged / f"kova-{target}.json").write_text(envelope + "\n")
        staged.rename(out)
    print(f"Upload the {len(list(out.iterdir()))} files in {out.relative_to(ROOT)} to GitHub release {tag}")
    print("Use these GitHub asset labels for the legacy updater filenames:")
    for target, platform in ((LINUX, "Linux"), (WINDOWS, "Windows")):
        print(f'"kova-{target}.json#Update metadata ({platform})"')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--verified-commit", required=True, help="Full SHA tested on main")
    parser.add_argument("--version", required=True, help="Workspace version without v")
    parser.add_argument("--checksums", type=Path, required=True, help="sha256sum output for tested artifacts")
    parser.add_argument("--key", type=Path, required=True, help="External Ed25519 private key PEM")
    parser.add_argument("--days", type=int, default=30)
    parser.add_argument("--private-user", action="append", default=[], help="Additional build username to reject, repeatable")
    try:
        stage(parser.parse_args())
    except (ValueError, OSError, subprocess.CalledProcessError, zipfile.BadZipFile) as error:
        parser.error(str(error))


if __name__ == "__main__":
    main()
