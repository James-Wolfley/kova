# OpenCode compatibility

| Kova | Minimum OpenCode | Recommended | Tested managed build |
| --- | --- | --- | --- |
| 0.1.0 | 2.6.0 | 2.6.0 | 2.6.0 Linux x86-64 glibc |

Kova checks the V2 server version, project list and session history with GET
requests when pairing and refreshing inventory. Newer V2 servers can pass
these checks. Other major versions require a compatibility review. Kova never
updates a paired server. See the [runtime probe](runtime-probe.md) for the
scope of the 2.6.0 tests.

## Managed updates on Linux and Windows x64

Windows x64 also pins 2.6.0. Its recovery code includes the private local
and roaming AppData directories, rejects reparse points and requires exclusive
read access to each file during backup. Close programs using the private
files before retrying. Native Windows migration testing is still pending.

When a newer tested pin ships with Kova, select **Update managed OpenCode**
in Brain settings. Kova verifies the download before stopping the private
server. Finish any active sessions and approvals first. Leave enough disk
space for the download, executable and a copy of the managed state.

Kova holds the private directory lock while copying the stopped server's
data, SQLite sidecars, settings, home, cache and assistant project. Links and
special files in these directories block the update. The private backup can
contain account data. Keep it out of settings exports.

Kova checks startup, authentication, version, recent history, the selected
session, agents and model discovery before committing. On failure it restores
the previous executable and matching state. If interrupted, the next managed
start repeats recovery before launching. A failed recovery leaves the pending
backup in place and blocks startup. The last completed backup stays under
`runtime/opencode/backup` in Kova's data directory.

For a release, keep the prior verified pin in `SUPPORTED`, update the archive
and executable hashes together, then test migration and recovery in disposable
roots. Update the table and `compatibility.rs` only after testing the new build.
