# Run manually after build-windows.ps1, or pass an unpacked package executable.
param([string]$Exe = "$PSScriptRoot\..\target\windows-vulkan\kova-x64\kova.exe")
$ErrorActionPreference = 'Stop'
$Exe = (Resolve-Path -LiteralPath $Exe).Path
$root = Join-Path ([IO.Path]::GetTempPath()) ("kova-smoke-" + [guid]::NewGuid())
$saved = @{}
$stopped = $true
try {
    foreach ($part in 'CONFIG','RUNTIME','STATE','DATA') {
        $key = "KOVA_${part}_DIR"
        $saved[$key] = [Environment]::GetEnvironmentVariable($key)
        [Environment]::SetEnvironmentVariable($key, (Join-Path $root $part))
    }
    & $Exe --version | Out-Host
    if ($LASTEXITCODE) { throw 'Package failed to load' }
    $first = Start-Process $Exe -ArgumentList 'service','start' -PassThru -Wait -WindowStyle Hidden
    if (!$first.ExitCode) { throw 'Service started before setup' }
    New-Item -ItemType Directory -Force $env:KOVA_CONFIG_DIR | Out-Null
    Set-Content "$env:KOVA_CONFIG_DIR\config.toml" "[panel]`nsetup_pending = false" -Encoding Ascii
    $stopped = $false
    try {
        $starter = Start-Process $Exe -ArgumentList 'service','start' -PassThru -WindowStyle Hidden
        if (!$starter.WaitForExit(25000) -or $starter.ExitCode) { throw 'Daemon failed to start' }
        $status = & $Exe ctl status --json | Out-String
        if ($LASTEXITCODE -or !($status | ConvertFrom-Json)) { throw 'No snapshot' }
        $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        $endpoint = [IO.File]::Open("$env:KOVA_RUNTIME_DIR\control.sock", 'Open', 'Read', $share)
        try {
            $daemonId = [IO.StreamReader]::new($endpoint).ReadToEnd()
        } finally {
            $endpoint.Dispose()
        }
        $pipe = [IO.Pipes.NamedPipeClientStream]::new('.', "kova-$daemonId")
        try {
            $pipe.Connect(5000)
            $writer = [IO.StreamWriter]::new($pipe)
            $writer.AutoFlush = $true
            $reader = [IO.StreamReader]::new($pipe)
            $writer.WriteLine('{"op":"managed_brain","action":"status"}')
            $line = $reader.ReadLineAsync()
            if (!$line.Wait(10000)) { throw 'Managed status timed out' }
            $reply = $line.Result | ConvertFrom-Json
            $managed = $reply.message | ConvertFrom-Json
            if ($reply.kind -ne 'ok' -or $managed.supported -ne $true -or
                $managed.installed -ne $false -or $managed.running -ne $false -or
                $managed.selected -ne $false) {
                throw 'Unexpected managed runtime status'
            }
            $writer.WriteLine('{"op":"managed_brain","action":"start"}')
            $line = $reader.ReadLineAsync()
            if (!$line.Wait(10000)) { throw 'Managed start timed out' }
            if (($line.Result | ConvertFrom-Json).kind -ne 'error') {
                throw 'Windows started managed OpenCode without an installed runtime'
            }
        } finally {
            $pipe.Dispose()
        }
        & $Exe ctl mute | Out-Host
        if ($LASTEXITCODE) { throw 'Mute failed' }
    } finally {
        & $Exe service stop | Out-Host
        if ($LASTEXITCODE) { throw 'Shutdown failed' }
        $stopped = $true
    }
} finally {
    foreach ($key in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($key, $saved[$key])
    }
    if ($stopped -and (Test-Path -LiteralPath $root)) {
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
