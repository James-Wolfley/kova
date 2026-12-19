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
    & $Exe --version
    if ($LASTEXITCODE) { throw 'Package failed to load' }
    $stopped = $false
    try {
        & $Exe service start
        if ($LASTEXITCODE) { throw 'Daemon failed to start' }
        $status = & $Exe ctl status --json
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
            $reply = $reader.ReadLine() | ConvertFrom-Json
            $managed = $reply.message | ConvertFrom-Json
            if ($reply.kind -ne 'ok' -or $managed.supported -ne $true -or
                $managed.installed -ne $false -or $managed.running -ne $false -or
                $managed.selected -ne $false) {
                throw 'Unexpected managed runtime status'
            }
            $writer.WriteLine('{"op":"managed_brain","action":"start"}')
            if (($reader.ReadLine() | ConvertFrom-Json).kind -ne 'error') {
                throw 'Windows started managed OpenCode without an installed runtime'
            }
        } finally {
            $pipe.Dispose()
        }
        & $Exe ctl mute
        if ($LASTEXITCODE) { throw 'Mute failed' }
    } finally {
        & $Exe service stop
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
