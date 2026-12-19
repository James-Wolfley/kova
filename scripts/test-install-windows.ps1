param(
    [Parameter(Mandatory)][string]$Zip,
    [Parameter(Mandatory)][string]$Tests,
    [Parameter(Mandatory)][string]$Sha256
)
$ErrorActionPreference = 'Stop'
if ((Get-FileHash -LiteralPath $Zip).Hash -ne $Sha256) { throw 'ZIP checksum mismatch' }
$root = Join-Path ([IO.Path]::GetTempPath()) ("Kova install " + [guid]::NewGuid())
$old = @{}
$running = $false
try {
    Expand-Archive -LiteralPath $Zip -DestinationPath $root
    $exe = (Get-ChildItem $root -Recurse -Filter kova.exe).FullName
    $suite = Join-Path (Split-Path $exe) 'workflow.exe'
    Copy-Item -LiteralPath $Tests -Destination $suite
    foreach ($part in 'CONFIG','STATE','DATA','RUNTIME') {
        $key = "KOVA_${part}_DIR"
        $old[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, (Join-Path $root $part))
    }
    New-Item -ItemType Directory $env:KOVA_STATE_DIR | Out-Null
    New-Item -ItemType File "$env:KOVA_STATE_DIR\muted" | Out-Null
    $results = & $suite windows_setup_routes_finish_and_persist local_setup_skips_brain brain_page_offers_pairing shared_voiceprint_is_recoverable --test-threads=1
    $results | Out-Host
    if ($LASTEXITCODE -or !($results -match 'test result: ok\. 4 passed')) { throw 'Wizard test failed' }
    foreach ($first in $true,$false) {
        $running = $true
        $starter = Start-Process $exe -ArgumentList 'service','start' -PassThru -WindowStyle Hidden
        if (!$starter.WaitForExit(25000) -or $starter.ExitCode) { throw 'Start failed' }
        $status = (& $exe ctl status --json | Out-String) | ConvertFrom-Json
        if (!$status.muted -or $status.config.panel.setup_pending -ne $first -or
            !$status.config.voice.cue_enabled -or !$status.config.voice.echo_cancel -or
            $status.config.ambient.verify_wake_voice -ne $false -or
            $status.config.ambient.gate_backend -ne 'open_code') { throw 'Unexpected setup state' }
        if ($first) {
            $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
            $endpoint = [IO.File]::Open("$env:KOVA_RUNTIME_DIR\control.sock", 'Open', 'Read', $share)
            try { $id = [IO.StreamReader]::new($endpoint).ReadToEnd() } finally { $endpoint.Dispose() }
            if ((Get-Process -Id ([int]$id)).Path -ne $exe) { throw 'Unexpected daemon path' }
            $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', "kova-$id")
            try {
                $pipe.Connect(5000)
                $writer = [IO.StreamWriter]::new($pipe)
                $writer.AutoFlush = $true
                $reader = [IO.StreamReader]::new($pipe)
                $status.config.panel.setup_pending = $false
                $status.config.dictation.mode = 'Dictation'
                $request = @{op='update_config';config=$status.config} | ConvertTo-Json -Depth 64 -Compress
                $writer.WriteLine($request)
                $answer = $reader.ReadLineAsync()
                if (!$answer.Wait(10000)) { throw 'Finish timed out' }
                $reply = $answer.Result | ConvertFrom-Json
                if ($reply.kind -ne 'ok') { throw "Finish failed: $($reply.message)" }
            } finally { $pipe.Dispose() }
        } elseif ($status.config.dictation.mode -ne 'Dictation') { throw 'Mode did not persist' }
        & $exe service stop | Out-Host
        if ($LASTEXITCODE) { throw 'Stop failed' }
        $running = $false
    }
    Write-Output 'Fresh extraction, finish and restart passed'
} finally {
    if ($running) { & $exe service stop | Out-Host; $running = $LASTEXITCODE -ne 0 }
    foreach ($key in $old.Keys) { [Environment]::SetEnvironmentVariable($key, $old[$key]) }
    if (!$running -and (Test-Path $root)) { Remove-Item -LiteralPath $root -Recurse -Force }
}
