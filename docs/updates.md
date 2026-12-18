# Kova updates

Kova checks GitHub Releases only when you request a check or enable a schedule.
It requests `kova-<target>.json` on the latest stable release. Until the first
release includes that asset, checks report that no release is available for
your build. **System → Updates** shows the running version, last result and schedule.

| Command | Effect |
| --- | --- |
| `kova update status` | Show build, feed availability, schedule, last attempt in Unix seconds and result. |
| `kova update check` | Verify the current manifest and compare stable versions. |
| `kova update apply` | Fetch fresh metadata and install a newer verified binary. |
| `kova update schedule check` | Check daily and report the result in Updates. |
| `kova update schedule install` | Check daily and install newer verified releases automatically. |
| `kova update schedule off` | Stop scheduled checks and installs. |
| `kova update rollback` | Disable scheduled updates and restore the preceding binary. |

The daemon checks whether an attempt is due at startup and every five minutes.
The first check is due immediately after opting in unless a manual or scheduled
attempt ran within 24 hours. Failures also count. Reopen Updates to refresh the
result. The schedule, status and local recovery files live in the `updates`
subdirectory of Kova's state directory. Keep this directory private and trusted.

On Linux, updates require a regular file at `~/.local/bin/kova`.
After either operation, close the panel, restart the service with
`~/.local/bin/kova service restart` and reopen Kova. Running processes retain
their old executable until restarted. Rollback works from either the current
binary or the preceding version, including a panel left open during an update.
The updater leaves models, settings and service files alone.

Kova verifies an Ed25519 signature over the exact decoded payload bytes before
parsing the manifest. It checks schema, target, expiry and version, then streams
the download into a temporary file. Only Kova's GitHub release URLs can
redirect to another Kova release asset or GitHub's release CDN.
On Linux, Kova checks the signed byte length and SHA-256 hash, saves
the existing binary with a checksum receipt, then atomically renames the staged
file into place. Rollback checks both the installed digest and the backup digest.
This protects against damaged backups. A local account with write access to
both the backup and the receipt can also replace the installed binary directly.

## Preparing a signed release

Ship only verified `prod` builds. Each release needs a higher stable workspace
version. Use a dedicated Ed25519 signing key kept outside the repository on
the signing host. Obtain the public key independently. On the signing host,
the following prints its 32 raw bytes in standard Base64:

```sh
openssl pkey -in "$SIGNING_KEY" -pubout -outform DER | tail -c 32 | openssl base64 -A
```

The official build includes the public key from `crates/kova-app/src/update-key.txt`.
Keep an encrypted offline backup of the private key. Never upload it to GitHub.
Forks can override both `KOVA_UPDATE_PUBLIC_KEY` and `KOVA_UPDATE_URL` at
build time. Key rotation requires a transition release signed with the old
key or a trusted manual reinstall.

Use Linux x86-64 with Python 3.11+, OpenSSL 3+ and `llvm-readobj`.
Follow the [isolated build instructions](../scripts/public-build.md) for
Linux Vulkan and Windows CPU, Vulkan and CUDA. Review [third-party
notices](third-party.md) for each package. After
testing all four builds, record their hashes. Set `VERIFIED_SHA` to the full
commit you tested, `VERSION` to the workspace version without `v`, and
`SIGNING_KEY` to your private key file. Run the staging command from a clean
`prod` checkout at that commit. Add `--private-user` for each additional
build account whose name the privacy scan should reject.

```sh
sha256sum target/public/linux-vulkan/kova \
  target/public/windows-{cpu,vulkan,cuda}/kova-windows-x64-*.zip > target/verified.sha256
python3 scripts/release.py --verified-commit "$VERIFIED_SHA" \
  --version "$VERSION" --checksums target/verified.sha256 --key "$SIGNING_KEY"
```

The script runs the trusted Linux binary with `--version`. It creates four
artifacts and four signed manifests under `target/releases/v$VERSION/`.
Create a draft GitHub release tagged `v$VERSION` on the corresponding public
source snapshot. Attach all eight files unchanged and any required third-party
notices. Check the names and hashes before publishing it as the latest stable
release. The script never tags, uploads or publishes.

The signed payload binds the target, version, URL, size, SHA-256 and expiry.
Manifests expire after 30 days by default. Plan to refresh them before expiry
or choose `--days` up to 90. Clients reject expired metadata and rely on the
system clock. A Kova signature authenticates updates inside Kova. Windows
publisher verification requires separate Authenticode signing before packaging.

To exercise the signer, verifier, install and rollback together without a
network or real installation, run the optional test with `cc`, Python and
OpenSSL available:

```sh
./scripts/cargo test -p kova-app release_tool_round_trip -- --ignored
```
