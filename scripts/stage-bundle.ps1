<#
.SYNOPSIS
  Assembles the distributable staging directory consumed by Inno Setup
  (installer/voice-control.iss) and by the portable zip.
#>
[CmdletBinding()]
param(
    [string]$StagingDir = "staging",
    [string]$TargetDir = "target\x86_64-pc-windows-msvc\release",
    [string]$RuntimeLibDir = "runtime\vosk-lib",
    [switch]$WithModel,
    [switch]$SkipRedist
)
$ErrorActionPreference = "Stop"

if (Test-Path $StagingDir) { Remove-Item -Recurse -Force $StagingDir }
New-Item -ItemType Directory -Force -Path $StagingDir | Out-Null

# --- executable -------------------------------------------------------
$exe = Join-Path $TargetDir "voice-control.exe"
if (-not (Test-Path $exe)) {
    $fallback = "target\release\voice-control.exe"
    if (Test-Path $fallback) { $exe = $fallback } else {
        throw "voice-control.exe not found ($TargetDir). Build first: cargo build --release --target x86_64-pc-windows-msvc --features windows-live"
    }
}
Copy-Item $exe (Join-Path $StagingDir "voice-control.exe")
Write-Host "staged voice-control.exe from $exe"

# --- Vosk runtime DLLs (must sit next to the exe; docs/BUNDLING.md) ---
foreach ($name in @("libvosk.dll", "libgcc_s_seh-1.dll", "libstdc++-6.dll", "libwinpthread-1.dll")) {
    $src = Join-Path $RuntimeLibDir $name
    if (-not (Test-Path $src)) {
        throw "Missing runtime DLL $src — run scripts/get-runtime.ps1 first."
    }
    Copy-Item $src (Join-Path $StagingDir $name)
    Write-Host "staged $name"
}

# --- VC++ redistributable payload for the installer -------------------
if (-not $SkipRedist) {
    $redist = "runtime\vc_redist.x64.exe"
    if (Test-Path $redist) {
        Copy-Item $redist (Join-Path $StagingDir "vc_redist.x64.exe")
        Write-Host "staged vc_redist.x64.exe"
    } else {
        Write-Warning "runtime\vc_redist.x64.exe missing — installer build will fail without it (run scripts/get-runtime.ps1)."
    }
}

# --- config (user-editable; installer preserves it via onlyifdoesntexist)
Copy-Item "config.example.toml" (Join-Path $StagingDir "config.toml")
Write-Host "staged config.toml (from config.example.toml)"

# --- optional speech model --------------------------------------------
$modelSrc = "models\vosk-model-small-en-us-0.15"
if ($WithModel -and -not (Test-Path (Join-Path $modelSrc "am\final.mdl"))) {
    throw "-WithModel given but $modelSrc not found — run scripts/get-model.ps1 first."
}
if (Test-Path $modelSrc) {
    $modelDst = Join-Path $StagingDir "models\vosk-model-small-en-us-0.15"
    New-Item -ItemType Directory -Force -Path (Split-Path $modelDst) | Out-Null
    Copy-Item -Recurse $modelSrc $modelDst
    Write-Host "staged speech model"
} else {
    Write-Warning "No speech model staged (app will need scripts/get-model.ps1 on the target machine)."
}

Write-Host "Staging complete: $StagingDir"
