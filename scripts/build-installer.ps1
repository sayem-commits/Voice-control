<#
.SYNOPSIS
  Local one-shot Windows build: fetch runtime+model (if needed), build
  the release binary, stage the bundle, and compile the Inno Setup
  installer into .\dist-installer\.

.EXAMPLE
  powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1
  powershell -ExecutionPolicy Bypass -File scripts\build-installer.ps1 -Version 0.2.0 -WithModel
#>
[CmdletBinding()]
param(
    [string]$Version = "0.1.0",
    [switch]$WithModel,
    [switch]$SkipFetch
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $SkipFetch) {
    if (-not (Test-Path "runtime\vosk-lib\libvosk.dll")) {
        & "$PSScriptRoot\get-runtime.ps1"
    }
    if ($WithModel -and -not (Test-Path "models\vosk-model-small-en-us-0.15\am\final.mdl")) {
        & "$PSScriptRoot\get-model.ps1"
    }
}

$env:VOSK_LIB_PATH = (Resolve-Path "runtime\vosk-lib").Path
Write-Host "Building release binary (x86_64-pc-windows-msvc, features: windows-live)…"
cargo build --release --target x86_64-pc-windows-msvc --features windows-live
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }

& "$PSScriptRoot\stage-bundle.ps1" -TargetDir "target\x86_64-pc-windows-msvc\release" -WithModel:$WithModel

$iscc = @(
    "$env:ProgramFiles\Inno Setup 6\ISCC.exe",
    "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe"
) | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $iscc) {
    throw "Inno Setup 6 (ISCC.exe) not found. Install it with: choco install innosetup  (or winget install JRSoftware.InnoSetup)"
}

$staging = (Resolve-Path "staging").Path
Write-Host "Compiling installer with $iscc …"
& $iscc "installer\voice-control.iss" "/DBuildDir=$staging" "/DMyAppVersion=$Version"
if ($LASTEXITCODE -ne 0) { throw "Inno Setup compilation failed" }

Write-Host "Installer ready: dist-installer\VoiceControl-Setup-$Version.exe"
