# Recover an interrupted Windows update

If a power loss or forced exit interrupts an install or rollback, leave the
portable folder in its original location. Keep the `.kova-stage-*`,
`.kova-backup-*` and `.kova-retired-*` folders intact. Sign in with the same
Windows account that ran the update and use a regular PowerShell window.
If you set `KOVA_STATE_DIR`, use the same state directory for recovery.

## If Kova starts

Open PowerShell in the affected installation folder and run:

```powershell
.\kova.exe update recover
```

Kova also checks for an interrupted swap before the next manual or scheduled
update operation. When it finds one, it handles recovery first and stops there.
`update status` only reads status.

## If kova.exe is missing or won't start

Extract a trusted, verified Kova package that supports `update recover` into
a **separate, empty folder**. Keep all its DLLs beside the rescue executable.
Close the panel and stop the background service if possible. If Windows still
has files locked, restart Windows and try again.

In PowerShell, replace these example folders with the two actual paths.
The **current directory** selects the installation to repair. The absolute
path selects the rescue executable.

```powershell
Set-Location -LiteralPath 'C:\Apps\Kova'
& 'C:\Apps\KovaRescue\kova.exe' update recover
```

Recovery works offline. It checks the file names and SHA-256 hashes in the
per-installation `swap.json` journal under Kova's local `updates` state
directory. It reverses a partial swap and keeps a fully installed set of
files. An interrupted recovery can be retried with the same command.
Recovery disables daily updates. Restart Kova and its service, then run
`.\kova.exe update status` in the repaired folder. Re-enable the schedule
in **System > Updates** when ready.

If Kova says there is no pending update, check the current folder and Windows
account. If the journal is missing, a file changed, or a required folder is
gone, keep the affected installation and state for inspection. Run a verified
package from a fresh folder. Mixing files from different releases can prevent
Kova from starting. Never run a staged executable or edit a recovery record
to bypass a failed check.

`update rollback` is a separate operation for returning to the previous
release after a successful install. The optional `install-tts-engines.py`
file is checked and restored with the package. Kova never runs it during
update or recovery.
