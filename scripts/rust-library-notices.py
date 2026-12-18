"""Regenerate docs/credits/rust-library.txt from the pinned Linux toolchain."""

import hashlib
import html
from pathlib import Path
import re
import sys

DOCS = (Path(__file__).resolve().parents[1] / ".toolchain/rustup/toolchains"
        / "1.100.1-x86_64-unknown-linux-gnu/share/doc/rust")
REPORT = "626556344c12679d7cab2c1aa2ce80de01937b62c2c88c62f0650a469be18799"
TERMS = {
    "Apache-2.0": "074e6e32c86a4c0ef8b3ed25b721ca23aca83df277cd88106ef7177c354615ff",
    "LLVM-exception": "e34c58338bd89d43e709e226610d8f32b3e3c47f4ad9a99a8dc1d4ac7842488e",
    "Unicode-3.0": "f5062c9a188d81dfe66b56db4182dcf9e4b17c0d9b0d311a8e20b3a1b075c443",
    "BSD-2-Clause": "f32fb3b417a194167cfad068223fc975ba96c5960513a10f66a3c28720aec1df",
}


def verified(path, digest):
    data = (DOCS / path).read_bytes()
    if hashlib.sha256(data).hexdigest() != digest:
        raise ValueError("Rust toolchain notices changed")
    return data.decode()


def generate():
    # The pinned report contains escaped plain text in <pre> blocks. Keep
    # every association, but print each repeated license body only once.
    report = verified("COPYRIGHT-library.html", REPORT)
    texts = {}

    def reference(match):
        body = html.unescape(match[1]).strip()
        return f" [Rust {texts.setdefault(body, len(texts) + 1)}]"

    report = report[report.index('<h2 id="short-version">'):]
    index = re.sub(r"<pre>(.*?)</pre>", reference, report, flags=re.S)
    index = html.unescape(re.sub(r"<[^>]+>", "", index))
    rows = [
        "Rust standard library 1.100.1",
        "https://github.com/rust-lang/rust/tree/20ddd01716a87c0fcf06ae4752d85a4abc15bcdf/library",
        "Rust's inventory includes dependencies for other targets and build tools.",
        "Kova uses the Apache-2.0 option where offered. Additional terms apply as listed.",
        "",
    ]
    for line in map(str.strip, index.splitlines()):
        if not line or line == "Authors:":
            continue
        if line.startswith(("📦 ", "File/Directory:")):
            rows.append("")
        rows.append(line.replace("📦 ", "Crate: "))
    for name, digest in TERMS.items():
        rows.extend(["", f"===== Rust licenses/{name}.txt =====",
                     verified(f"licenses/{name}.txt", digest)])
    for text, number in texts.items():
        rows.extend(["", f"===== [Rust {number}] =====", text])
    return "\n".join(line.rstrip() for line in "\n".join(rows).splitlines()) + "\n"


if __name__ == "__main__":
    sys.stdout.buffer.write(generate().encode())
