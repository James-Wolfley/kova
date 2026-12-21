# Kova updates

Publish every 0.x version on Dev as a GitHub pre-release. At 1.0.0 or later,
stay on Dev until the maintainer explicitly approves a stable release.

Kova checks GitHub Releases only when you request a check or enable a schedule.
Open **System → Updates** to choose a channel, check for updates or restore the last build.

You can also ask Kova to check for updates in Chat or by voice. To install,
say or type **Install Kova 0.6.2**, replacing the example with the exact
version Kova found. If the version changes, check again before confirming.
Kova uses the same updater as the Control Panel and leaves your channel and
schedule alone. Quit and reopen Kova to run the new version.

| Channel | What you get |
| --- | --- |
| Release | GitHub's latest stable release for your platform. |
| Dev | The highest numbered compatible pre-release among the 100 most recent GitHub releases. Drafts are excluded. |

Fresh public pre-releases start on Dev. Stable builds and older schedules start on Release.
Switching keeps your schedule and never downgrades Kova. Select **Check now**,
then **Install** and confirm to update immediately. For automatic installs, enable
**Daily checks** first. Restart Kova and its service to run the new version.
If there are no builds on your channel, keep using your installed version.

Public updates cover only the x86-64 Vulkan builds. Linux uses
`kova-linux-x86_64.json` and Windows uses `kova-windows-x86_64-vulkan.json`.
New Windows installs download `kova-windows-x64.exe`; in-app updates continue
to fetch the signed `kova-windows-x64.zip` payload.

| Command | Effect |
| --- | --- |
| `kova update status` | Show build, feed availability, schedule, last attempt in Unix seconds and result. |
| `kova update channel dev` | Follow public pre-releases. |
| `kova update channel release` | Wait for a newer stable version. |
| `kova update check` | Verify the selected channel's manifest and compare versions. |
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

On Windows the legacy signed ZIP covers `LICENSE` and `THIRD-PARTY-NOTICES.txt`.
Kova tracks both as data, verifies installed and backup hashes before rollback,
and restores the previous files or their absence. Older updaters may reject
the additional ZIP entries. If that happens, install the full verified ZIP in
a new folder. The Windows setup EXE appends this same verified ZIP to the
setup bootstrap. On Linux, download both texts alongside the binary from the
same release. The Linux updater only downloads and verifies the executable.

## Keeping release history

When adding, renaming or moving controls, update `SEARCH` and `settings_path`
in `crates/kova-app/src/ui/panel.rs`. The Control Panel and the Brain's
`get_settings(navigate=...)` lookup share that index. Before release, run the
app tests on both platforms, including `search_targets_reach_rendered_settings`,
`nested_directions_start_at_a_visible_link` and
`navigation_returns_only_build_specific_directions`. Check new paths in each
applicable mode and keep private-build controls out of public results.

1. With each user-visible change, add a short entry to [Unreleased](../CHANGELOG.md#unreleased). Link the related GitHub issue if one exists.
2. Before a release, check the entries against changes since the previous tag. Move them under the new version, date and channel. Leave Unreleased ready for the next change.
3. Copy [the release template](releases/template.md) to `docs/releases/vVERSION.md`. Fill it from the changelog, include upgrade steps and known issues, and remove empty sections. GitHub supplies the title.
4. Commit both files before building. Use the archived Markdown as the GitHub release body. Record later corrections in Git and update the release page.

## Preparing a signed release

Ship only verified `prod` builds. Increase the workspace version using SemVer.
Use plain versions such as `0.1.0`, `0.1.1` and `0.2.0` across both channels.
Set `NEW_INSTALL_CHANNEL` in `crates/kova-app/src/updates/mod.rs` to match
the intended GitHub release type. Dev follows GitHub's pre-release flag. The signed
version must match the GitHub tag without its `v` prefix.
Use a dedicated Ed25519 signing key kept outside the repository on
the signing host. Obtain the public key independently. On the signing host,
the following prints its 32 raw bytes in standard Base64:

```sh
openssl pkey -in "$SIGNING_KEY" -pubout -outform DER | tail -c 32 | openssl base64 -A
```

The official build includes the public key from `crates/kova-app/src/update-key.txt`.
Keep an encrypted offline backup of the private key. Never upload it to GitHub.
For private builds, set both `KOVA_UPDATE_PUBLIC_KEY` and `KOVA_UPDATE_URL`
at compile time and host a separate feed.
Key rotation requires a
transition release signed with the old key or a trusted manual reinstall.

Use Linux x86-64 with Python 3.11+, OpenSSL 3+, GNU `readelf` and `llvm-readobj`.
Follow the [isolated build instructions](../scripts/public-build.md) for
Linux and Windows Vulkan. Use the initial builds to
prepare and review the [third-party index and notices](third-party.md) for
each target. Use [the combiner](third-party.md#combine-candidates-for-review)
to prepare candidates. After review, place the index and full required texts
in a single `THIRD-PARTY-NOTICES.txt` per target. Keep these files outside Git:

```text
target/notices/linux-vulkan/THIRD-PARTY-NOTICES.txt
target/notices/windows-vulkan/THIRD-PARTY-NOTICES.txt
```

Rebuild both platforms with their reviewed files in place. Linux embeds
the texts in the executable. Run `kova licenses` to print them. The Windows
packagers include the repository `LICENSE` and pick up the matching notice
file when present. Development builds may omit notices. Production staging
requires both files, checks the bundled license against the checkout and
rejects empty, blank or invalid UTF-8 text. Limits are 64 KiB for `LICENSE`
and 16 MiB for the notices. Check the final contents against each build's
dependency list. The scripts cannot verify legal completeness.

Test both final builds, verify [the MPL sources](mpl-sources.md), scan the Linux texts and record eight hashes.
Transfer the builds, Linux notices, MPL files and trusted checksum list to the signer
using the same relative paths. Set `VERIFIED_SHA` to the full
commit you tested, `VERSION` to the workspace version without `v`, and
`SIGNING_KEY` to your private key file. Run the staging command from a clean
`prod` checkout at that commit. Add `--private-user` for each additional
build account whose name the privacy scan should reject.

```sh
python3 scripts/public-scan.py LICENSE target/notices/linux-vulkan/THIRD-PARTY-NOTICES.txt
sha256sum LICENSE target/notices/linux-vulkan/THIRD-PARTY-NOTICES.txt \
  target/mpl-sources/v"$VERSION"/* \
  target/public/linux-vulkan/kova \
  target/public/windows-vulkan/kova-windows-x64.exe \
  target/public/windows-vulkan/kova-windows-x64.zip > target/verified.sha256
python3 scripts/release.py --verified-commit "$VERIFIED_SHA" \
  --version "$VERSION" --checksums target/verified.sha256 --key "$SIGNING_KEY"
```

The script checks the Linux executable and Windows ZIP for the public feed URL
and signing key, scans the Windows setup EXE, checks Windows imports and runs
the trusted Linux binary with `--version` after checking its imported symbol
versions against Ubuntu 22.04. It verifies that the Windows setup
EXE embeds the tested ZIP with a valid setup footer. It checks `kova licenses`
against the reviewed Linux texts before signing. Both platforms include the
notices in the signed download; the Windows setup EXE embeds that signed ZIP.
The standalone `release-manifest.py` helper rejects the production key.
Create a draft GitHub release tagged `v$VERSION` on the corresponding public
source snapshot. Verify the source archive in the public tag before publishing.
Upload the five staged files with these display labels.
Installed clients look up both JSON files by their exact legacy filenames.

```sh
cd "target/releases/v$VERSION"
gh release upload "v$VERSION" kova-linux-x64 \
  kova-windows-x64.exe kova-windows-x64.zip \
  'kova-linux-x86_64.json#Update metadata (Linux)' \
  'kova-windows-x86_64-vulkan.json#Update metadata (Windows)'
```

Check the names and hashes
before publishing. For Dev, select **This is a pre-release** and leave **Set as latest release** off.
For Release, publish a stable version as latest. The script never tags,
uploads or publishes.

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

On Windows, use a trusted Vulkan ZIP with the license files included.
Place the Vulkan `kova-app` test executable built with `cargo test --no-run`
beside the four matching runtime DLLs and name it `verify-vulkan.exe`.
The test runs its executable in a temporary installation, checks the
Vulkan feed and rolls back to the original test executable.

```powershell
$env:KOVA_TEST_WINDOWS_VULKAN_ZIP = (Resolve-Path .\kova-windows-x64.zip).Path
.\verify-vulkan.exe signed_portable_update_and_live_rollback --ignored
```
