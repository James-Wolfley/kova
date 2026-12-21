param(
    [Parameter(Mandatory)][string]$Zip,
    [Parameter(Mandatory)][string]$Tests,
    [Parameter(Mandatory)][string]$Sha256
)
$ErrorActionPreference = 'Stop'

function Set-KovaDirectories {
    param([string]$Base)
    foreach ($part in 'CONFIG','STATE','DATA','RUNTIME') {
        [Environment]::SetEnvironmentVariable("KOVA_${part}_DIR", (Join-Path $Base $part))
    }
}

function Get-KovaStatus {
    param([string]$Exe)
    $raw = & $Exe ctl status --json 2>$null | Out-String
    if ($LASTEXITCODE -or !$raw.Trim()) { throw 'No Kova status' }
    return ($raw | ConvertFrom-Json)
}

function Start-KovaDaemon {
    param([string]$Exe)
    $info = [Diagnostics.ProcessStartInfo]::new($Exe, 'daemon')
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardInput = $true
    $info.EnvironmentVariables['KOVA_WINDOW_PIPE'] = '1'
    $process = [Diagnostics.Process]::Start($info)
    $deadline = [DateTime]::UtcNow.AddSeconds(25)
    while ([DateTime]::UtcNow -lt $deadline) {
        if ($process.HasExited) { throw "Kova daemon exited during setup ($($process.ExitCode))" }
        if (Test-Path -LiteralPath "$env:KOVA_RUNTIME_DIR\control.sock") {
            try {
                $status = Get-KovaStatus -Exe $Exe
                return @{ Process = $process; Status = $status }
            } catch {}
        }
        Start-Sleep -Milliseconds 100
    }
    try { $process.Kill() } catch {}
    throw 'Kova daemon failed to start with pending setup'
}

function Stop-KovaDaemon {
    param([string]$Exe, $Process)
    if ($null -eq $Process -or $Process.HasExited) { return }
    & $Exe service stop | Out-Host
    if (!$Process.WaitForExit(15000)) {
        try { $Process.Kill() } catch {}
        throw 'Kova daemon did not stop'
    }
}

function Get-KovaDaemonId {
    param([string]$Exe, $Process)
    $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
    $endpoint = [IO.File]::Open("$env:KOVA_RUNTIME_DIR\control.sock", 'Open', 'Read', $share)
    try { $id = [int]([IO.StreamReader]::new($endpoint).ReadToEnd()) } finally { $endpoint.Dispose() }
    if ($id -ne $Process.Id -or (Get-Process -Id $id).Path -ne $Exe) {
        throw 'Unexpected daemon process'
    }
    return $id
}

function Send-KovaRequest {
    param([int]$Id, [hashtable]$Request)
    $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', "kova-$Id")
    try {
        $pipe.Connect(5000)
        $writer = [IO.StreamWriter]::new($pipe)
        $writer.AutoFlush = $true
        $reader = [IO.StreamReader]::new($pipe)
        $writer.WriteLine(($Request | ConvertTo-Json -Depth 64 -Compress))
        $line = $reader.ReadLineAsync()
        if (!$line.Wait(10000)) { throw 'Daemon reply timed out' }
        return ($line.Result | ConvertFrom-Json)
    } finally {
        $pipe.Dispose()
    }
}

if ((Get-FileHash -LiteralPath $Zip).Hash -ne $Sha256) { throw 'ZIP checksum mismatch' }
$root = Join-Path ([IO.Path]::GetTempPath()) ("Kova install " + [guid]::NewGuid())
$old = @{}
$exe = $null
$daemon = $null
try {
    Expand-Archive -LiteralPath $Zip -DestinationPath $root
    $exe = (Get-ChildItem $root -Recurse -Filter kova.exe).FullName
    if (!$exe) { throw 'Extracted ZIP has no kova.exe' }
    $suite = Join-Path (Split-Path $exe) 'workflow.exe'
    Copy-Item -LiteralPath $Tests -Destination $suite
    foreach ($part in 'CONFIG','STATE','DATA','RUNTIME') {
        $key = "KOVA_${part}_DIR"
        $old[$key] = [Environment]::GetEnvironmentVariable($key)
    }

    # Give the headless extraction suite its own empty profile, separate from
    # the daemon profile used below.
    Set-KovaDirectories (Join-Path $root 'suite')
    New-Item -ItemType Directory -Force $env:KOVA_STATE_DIR | Out-Null
    $wizardTests = @(
        'ui::dictation::tests::setup_uses_shared_onboarding_consent_and_completion'
        'ui::dictation::tests::local_setup_skips_brain_and_spoken_replies'
        'ui::setup::tests::brain_page_offers_pairing_and_requires_install_confirmation'
        'ui::tests::shared_voiceprint_is_recoverable'
        'daemon::background_lifetime_and_pending_restart_are_derived_from_config'
        'service::windows_service_start_rejects_pending_setup'
    )
    $results = & $suite --exact @wizardTests --test-threads=1 --format pretty --color never
    $suiteExit = $LASTEXITCODE
    $results | Out-Host
    if ($suiteExit) { throw "Wizard tests exited with code $suiteExit" }
    # Rust's test harness exits successfully even when a filter matches nothing.
    foreach ($test in $wizardTests) {
        if ($results -cnotcontains "test $test ... ok") {
            throw "Wizard test missing or did not pass: $test"
        }
    }

    Set-KovaDirectories (Join-Path $root 'run')
    New-Item -ItemType Directory -Force $env:KOVA_STATE_DIR | Out-Null
    New-Item -ItemType File "$env:KOVA_STATE_DIR\muted" | Out-Null

    $starter = Start-Process $exe -ArgumentList 'service','start' -PassThru -Wait -WindowStyle Hidden
    if ($starter.ExitCode -eq 0) { throw 'Service started before setup' }
    if (Test-Path -LiteralPath "$env:KOVA_RUNTIME_DIR\control.sock") {
        throw 'Pending service left a daemon running'
    }

    $started = Start-KovaDaemon -Exe $exe
    $daemon = $started.Process
    $status = $started.Status
    $id = Get-KovaDaemonId -Exe $exe -Process $daemon
    if (!$status.muted -or $status.config.panel.setup_pending -ne $true -or
        !$status.config.voice.cue_enabled -or !$status.config.voice.echo_cancel -or
        $status.config.ambient.verify_wake_voice -ne $false -or
        $status.config.ambient.gate_backend -ne 'open_code' -or
        $status.config.dictation.mode -ne 'Assistant') {
        throw 'Unexpected setup state'
    }

    $legacy = $status.config
    $legacy.panel.setup_pending = $false
    $legacy.dictation.mode = 'Dictation'
    $reply = Send-KovaRequest -Id $id -Request @{op='update_config';config=$legacy}
    if ($reply.kind -ne 'ok') { throw "Legacy update failed: $($reply.message)" }
    if ($reply.snapshot.config.panel.setup_pending -ne $true -or
        $reply.snapshot.config.dictation.mode -ne 'Dictation') {
        throw 'Legacy update changed setup state'
    }
    $status = Get-KovaStatus -Exe $exe
    if ($status.config.panel.setup_pending -ne $true -or
        $status.config.dictation.mode -ne 'Dictation') {
        throw 'Pending setup did not survive legacy update'
    }
    $saved = Get-Content -LiteralPath "$env:KOVA_CONFIG_DIR\config.toml" -Raw
    if ($saved -notmatch '(?m)^[ \t]*setup_pending[ \t]*=[ \t]*true[ \t]*\r?$') {
        throw 'Pending setup was not saved'
    }
    $daemon.StandardInput.Close()
    if (!$daemon.WaitForExit(15000) -or $daemon.ExitCode -ne 0) {
        throw 'Pending setup did not stop when its window closed'
    }
    $daemon = $null

    $started = Start-KovaDaemon -Exe $exe
    $daemon = $started.Process
    $status = $started.Status
    if ($status.config.panel.setup_pending -ne $true -or
        $status.config.dictation.mode -ne 'Dictation') {
        throw 'Pending setup did not persist across restart'
    }
    Stop-KovaDaemon -Exe $exe -Process $daemon
    $daemon = $null
    Write-Output 'Fresh extraction, setup gating, consent and restart passed'
} finally {
    if ($exe -and $daemon) {
        try { Stop-KovaDaemon -Exe $exe -Process $daemon } catch {
            try { if (!$daemon.HasExited) { $daemon.Kill() } } catch {}
        }
    }
    foreach ($key in $old.Keys) { [Environment]::SetEnvironmentVariable($key, $old[$key]) }
    if ((!$daemon -or $daemon.HasExited) -and (Test-Path -LiteralPath $root)) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
