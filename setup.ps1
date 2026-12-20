$ErrorActionPreference = "Stop"

# Bootstrap Ferrix Beats on Windows without Docker.
foreach ($tool in @("cargo", "cmake", "clang")) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        Write-Error "Missing required tool: $tool (install Rust MSVC, CMake, and LLVM/libclang first)."
        exit 1
    }
}

if (-not (Test-Path ".env")) {
    Copy-Item ".env.example" ".env"
    Write-Host "Created .env from .env.example. Fill in your keys, then re-run .\setup.ps1."
    exit 0
}

cargo build --release --locked
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

# Running --check triggers src/media/binaries.rs to download yt-dlp.exe and ffmpeg.exe into .\bin.
.\target\release\ferrix-beats.exe --check
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

& .\target\release\ferrix-beats.exe
