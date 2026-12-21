# Run in PowerShell on x64 Windows with rustup and the MSVC C++ build tools.
# GPU builds require an x64 developer shell, Ninja, libclang and VULKAN_SDK.
$ErrorActionPreference = 'Stop'
$saved = @{}
foreach ($key in 'CARGO_BUILD_JOBS','CMAKE_BUILD_PARALLEL_LEVEL','CARGO_TARGET_DIR',
                'GGML_KOVA_SNAC_HASH',
                'CMAKE_GENERATOR','CMAKE_PROJECT_INCLUDE',
                'PATH','SHERPA_ONNX_LIB_DIR','ORT_LIB_PATH','ORT_PREFER_DYNAMIC_LINK') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key)
}
Push-Location (Split-Path $PSScriptRoot)
try {
    $env:CARGO_BUILD_JOBS = '2'
    $env:CMAKE_BUILD_PARALLEL_LEVEL = '2'
    $features = 'ui,windows-voice'
    $target = 'target\windows-vulkan'
    if (!$env:VULKAN_SDK) { throw 'Set VULKAN_SDK for the llama.cpp Vulkan backend' }
    # llama-cpp-sys tracks GGML_* environment changes even when Cargo skips CMake.
    $native = 'crates\kova-voice\native'
    $cmakeHash = (Get-FileHash -Algorithm SHA256 "$native\snac.cmake").Hash
    $projectionHash = (Get-FileHash -Algorithm SHA256 "$native\snac-projection.inc").Hash
    $env:GGML_KOVA_SNAC_HASH = ($cmakeHash + $projectionHash).ToLowerInvariant()
    $env:CMAKE_GENERATOR = 'Ninja'
    # Keep llama.cpp's nested shader compiler below MSVC's MAX_PATH.
    $env:CMAKE_PROJECT_INCLUDE = (Join-Path $PSScriptRoot 'windows-shaders.cmake').Replace('\', '/')
    $env:CARGO_TARGET_DIR = Join-Path $PWD $target
    $name = 'sherpa-onnx-v2.0.3-win-x64-shared-MD-Release-lib'
    $archive = Join-Path $env:CARGO_TARGET_DIR "$name.tar.bz2"
    New-Item -ItemType Directory -Force $env:CARGO_TARGET_DIR | Out-Null
    if (!(Test-Path $archive)) {
        Invoke-WebRequest "https://github.com/k2-fsa/sherpa-onnx/releases/download/v2.0.3/$name.tar.bz2" -OutFile $archive
    }
    if ((Get-FileHash $archive -Algorithm SHA256).Hash -ne '4c5f21e6c72ae45cb66138bfe953f573413461a2d45553baf7843f3bec1db288') {
        throw "Unexpected SHA256 for $archive"
    }
    tar.exe -xf $archive -C $env:CARGO_TARGET_DIR
    if ($LASTEXITCODE) { throw 'Could not extract sherpa-onnx' }
    $env:SHERPA_ONNX_LIB_DIR = Join-Path $env:CARGO_TARGET_DIR "$name\lib"
    $env:ORT_LIB_PATH = $env:SHERPA_ONNX_LIB_DIR
    $env:ORT_PREFER_DYNAMIC_LINK = '1'
    cargo build --release --locked --target x86_64-pc-windows-msvc -p kova-app --no-default-features --features $features
    if ($LASTEXITCODE) { throw 'Kova build failed' }
    $bin = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\release'
    $stage = Join-Path $env:CARGO_TARGET_DIR 'kova-x64'
    New-Item -ItemType Directory -Force $stage | Out-Null
    $inputs = @("$bin\kova.exe", "$env:SHERPA_ONNX_LIB_DIR\*.dll", 'docs\windows.md', 'LICENSE')
    $notices = "target\notices\windows-vulkan\THIRD-PARTY-NOTICES.txt"
    if (Test-Path -LiteralPath $notices) {
        $item = Get-Item -LiteralPath $notices
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            $item.Length -lt 1 -or $item.Length -gt 16MB) { throw 'Invalid third-party notices' }
        $inputs += $notices
    }
    # Never include stale or locally installed helpers from a previous staging run.
    $files = @(Copy-Item -Path $inputs -Destination $stage -Force -PassThru | ForEach-Object FullName)
    $zip = "$env:CARGO_TARGET_DIR\kova-x64.zip"
    Compress-Archive -Path $files -DestinationPath $zip -Force

    # Build the single-file bootstrap stub and append the verified package ZIP.
    cargo build --release --locked --target x86_64-pc-windows-msvc `
        --manifest-path (Join-Path $PSScriptRoot 'cross\stub\Cargo.toml')
    if ($LASTEXITCODE) { throw 'Kova setup stub build failed' }
    $stub = Join-Path $env:CARGO_TARGET_DIR 'x86_64-pc-windows-msvc\release\kova-setup.exe'
    $setup = Join-Path $env:CARGO_TARGET_DIR 'kova-windows-x64.exe'
    $stubSize = (Get-Item -LiteralPath $stub).Length
    $zipSize = (Get-Item -LiteralPath $zip).Length
    $footer = [byte[]]::new(24)
    [Text.Encoding]::ASCII.GetBytes('KOVASET1').CopyTo($footer, 0)
    [BitConverter]::GetBytes([UInt64]$stubSize).CopyTo($footer, 8)
    [BitConverter]::GetBytes([UInt64]$zipSize).CopyTo($footer, 16)
    $setupTmp = "$setup.tmp"
    $output = [IO.File]::Open($setupTmp, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
    try {
        foreach ($part in $stub, $zip) {
            $input = [IO.File]::OpenRead($part)
            try { $input.CopyTo($output) } finally { $input.Dispose() }
        }
        $output.Write($footer, 0, $footer.Length)
        $output.Flush($true)
    } finally {
        $output.Dispose()
    }
    if (Test-Path -LiteralPath $setup) { Remove-Item -LiteralPath $setup -Force }
    Move-Item -LiteralPath $setupTmp -Destination $setup
} finally {
    Pop-Location
    foreach ($key in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
    }
}
