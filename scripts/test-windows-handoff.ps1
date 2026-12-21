# Arm while the extracted setup wizard is still open. No launch or cleanup.
param(
    [switch]$Observe,
    [int]$BootstrapPid,
    [string]$InstalledExe,
    [string]$RuntimeDir
)
$ErrorActionPreference = 'Stop'
if (!$Observe -or $env:OS -ne 'Windows_NT' -or $BootstrapPid -le 0 -or
    $InstalledExe -notmatch '^[a-z]:\\.+\\kova\.exe$' -or $RuntimeDir -notmatch '^[a-z]:\\.') {
    throw 'Use -Observe -BootstrapPid <id> -InstalledExe <absolute kova.exe> -RuntimeDir <absolute directory> on Windows.'
}
$expected = [IO.Path]::GetFullPath($InstalledExe)
$endpoint = Join-Path $RuntimeDir 'control.sock'
$session = (Get-Process -Id $PID).SessionId
function Get-KovaProcesses {
    Get-Process -Name kova -ErrorAction SilentlyContinue |
        Where-Object { $_.SessionId -eq $session }
}

$bootstrap = Get-Process -Id $BootstrapPid
if ($bootstrap.SessionId -ne $session) { throw 'Wrong bootstrap session.' }
# Keep a handle open so ExitCode remains available after the process exits.
[void]$bootstrap.Handle
$children = @(Get-CimInstance Win32_Process -Property ProcessId `
    -Filter "ParentProcessId=$BootstrapPid AND Name='kova.exe' AND SessionId=$session")
if ($children.Count -ne 1) { throw 'Expected one extracted setup child.' }
$setup = Get-Process -Id $children[0].ProcessId
if ($setup.Path -notmatch '\\kova-setup-[^\\]+\\kova\.exe$' -or
    $setup.Path -eq $expected -or $setup.MainWindowHandle -eq [IntPtr]::Zero) {
    throw 'Expected a visible temporary setup wizard.'
}
if (Get-KovaProcesses | Where-Object { $_.Path -eq $expected }) {
    throw 'An installed process already exists. Arm before finishing fresh setup.'
}
Write-Host "Watching setup PID $($setup.Id). Finish setup within five minutes. Leave the panel open."
if (!$bootstrap.WaitForExit(300000)) { throw 'Bootstrap still running. Left it untouched.' }
if (!$setup.HasExited -or $bootstrap.ExitCode -ne 0) { throw 'Setup did not exit cleanly.' }

# Allow for startup and transient workers. Require the same pair twice.
function Get-InstalledPair {
    $apps = @(Get-KovaProcesses)
    if ($apps.Count -lt 2) { return }
    foreach ($app in $apps) {
        if ($app.Path -ne $expected) { return }
    }
    $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
    try {
        $file = [IO.File]::Open($endpoint, 'Open', 'Read', $share)
        try {
            $bytes = [byte[]]::new(16)
            $length = $file.Read($bytes, 0, $bytes.Length)
            $daemon = [Text.Encoding]::ASCII.GetString($bytes, 0, $length).Trim()
        } finally { $file.Dispose() }
    } catch [IO.IOException] { return }
    if ($daemon -notmatch '^\d{1,10}$' -or $daemon -notin $apps.Id) { return }
    $panels = @($apps | Where-Object {
        $_.Id -ne $daemon -and $_.MainWindowHandle -ne [IntPtr]::Zero
    })
    if ($panels.Count -eq 1) { return "panel PID $($panels[0].Id), daemon PID $daemon" }
}
$previous = $null
foreach ($attempt in 1..30) {
    $pair = Get-InstalledPair
    if ($pair -and $pair -eq $previous) {
        Write-Output "PASS: setup and bootstrap exited. Installed path verified for $pair."
        return
    }
    $previous = $pair
    Start-Sleep -Seconds 1
}
throw 'No stable installed panel and daemon pair. Check the runtime PID, window visibility and all session kova.exe paths.'
