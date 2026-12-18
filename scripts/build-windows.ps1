# Run in PowerShell on x64 Windows with rustup and the MSVC C++ build tools.
# GPU builds require an x64 developer shell, Ninja, libclang and VULKAN_SDK.
# For CUDA use CUDA_PATH pointing at CUDA 12.9 and optionally set
# CMAKE_CUDA_ARCHITECTURES (e.g. 86-real). Defaults include forward PTX.
param([ValidateSet('Cpu', 'Vulkan', 'Cuda')][string]$Backend = 'Cpu')
$ErrorActionPreference = 'Stop'
$saved = @{}
foreach ($key in 'CARGO_BUILD_JOBS','CMAKE_BUILD_PARALLEL_LEVEL','CARGO_TARGET_DIR',
                'GGML_KOVA_SNAC_HASH',
                'CMAKE_GENERATOR','CMAKE_PROJECT_INCLUDE','CMAKE_CUDA_ARCHITECTURES',
                'GGML_KOVA_CUDA_ARCHITECTURES',
                'PATH','SHERPA_ONNX_LIB_DIR','ORT_LIB_PATH','ORT_PREFER_DYNAMIC_LINK') {
    $saved[$key] = [Environment]::GetEnvironmentVariable($key)
}
Push-Location (Split-Path $PSScriptRoot)
try {
    $env:CARGO_BUILD_JOBS = '2'
    $env:CMAKE_BUILD_PARALLEL_LEVEL = '2'
    $features = 'ui,windows-voice'
    $target = 'target\windows'
    if ($Backend -ne 'Cpu') {
        if (!$env:VULKAN_SDK) { throw 'Set VULKAN_SDK for the llama.cpp Vulkan backend' }
        $target += '-' + $Backend.ToLowerInvariant()
        # llama-cpp-sys tracks GGML_* environment changes even when Cargo skips CMake.
        $native = 'crates\kova-voice\native'
        $cmakeHash = (Get-FileHash -Algorithm SHA256 "$native\snac.cmake").Hash
        $projectionHash = (Get-FileHash -Algorithm SHA256 "$native\snac-projection.inc").Hash
        $routingHash = (Get-FileHash -Algorithm SHA256 "$native\cuda-routing.cu").Hash
        $env:GGML_KOVA_SNAC_HASH = ($cmakeHash + $projectionHash + $routingHash).ToLowerInvariant()
        if ($Backend -eq 'Cuda') {
            $features += ',kova-voice/orpheus-cuda'
        } else {
            $features += ',kova-voice/orpheus'
        }
        $env:CMAKE_GENERATOR = 'Ninja'
        # Keep llama.cpp's nested shader compiler below MSVC's MAX_PATH.
        $env:CMAKE_PROJECT_INCLUDE = (Join-Path $PSScriptRoot 'windows-shaders.cmake').Replace('\', '/')
    }
    if ($Backend -eq 'Cuda') {
        if (!$env:CUDA_PATH) { throw 'Set CUDA_PATH to the x64 CUDA toolkit' }
        $env:PATH = "$env:CUDA_PATH\bin;$env:PATH"
        if (!$env:CMAKE_CUDA_ARCHITECTURES) { $env:CMAKE_CUDA_ARCHITECTURES = '75-real;80' }
        # llama-cpp-sys tracks GGML_* environment changes for Cargo.
        $env:GGML_KOVA_CUDA_ARCHITECTURES = $env:CMAKE_CUDA_ARCHITECTURES
    }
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
    $inputs = @("$bin\kova.exe", "$env:SHERPA_ONNX_LIB_DIR\*.dll", 'docs\windows.md', 'scripts\install-tts-engines.py', 'LICENSE')
    $notices = "target\notices\windows-$($Backend.ToLowerInvariant())\THIRD-PARTY-NOTICES.txt"
    if (Test-Path -LiteralPath $notices) {
        $item = Get-Item -LiteralPath $notices
        if ($item.PSIsContainer -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            $item.Length -lt 1 -or $item.Length -gt 16MB) { throw 'Invalid third-party notices' }
        $inputs += $notices
    }
    if ($Backend -eq 'Cuda') {
        foreach ($lib in 'cudart', 'cublas', 'cublasLt') {
            $dll = @(Get-ChildItem "$env:CUDA_PATH\bin\${lib}64_*.dll")
            if ($dll.Count -ne 1) { throw "Expected one $lib runtime in CUDA_PATH\bin" }
            $inputs += $dll[0].FullName
        }
    }
    # Never include stale or locally installed helpers from a previous staging run.
    $files = @(Copy-Item -Path $inputs -Destination $stage -Force -PassThru | ForEach-Object FullName)
    Compress-Archive -Path $files -DestinationPath "$env:CARGO_TARGET_DIR\kova-x64.zip" -Force
} finally {
    Pop-Location
    foreach ($key in $saved.Keys) {
        [Environment]::SetEnvironmentVariable($key, $saved[$key], 'Process')
    }
}
