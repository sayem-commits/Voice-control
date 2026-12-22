<#
.SYNOPSIS
  Downloads the native Vosk runtime (libvosk + MinGW DLLs) and the
  Microsoft VC++ redistributable into .\runtime\ (git-ignored).

.DESCRIPTION
  * Vosk: vosk-win64-0.3.45.zip from the alphacep/vosk-api GitHub release.
    Contains libvosk.dll, libvosk.lib, vosk.h and the MinGW runtime DLLs
    (libgcc_s_seh-1.dll, libstdc++-6.dll, libwinpthread-1.dll) that
    libvosk needs at load time. Everything is copied to runtime\vosk-lib\
    where build.rs finds libvosk.lib for linking and the staging /
    installer steps copy the DLLs next to voice-control.exe.
  * VC++ redistributable: vc_redist.x64.exe from Microsoft (aka.ms),
    saved to runtime\vc_redist.x64.exe for the Inno Setup payload.

  Pass -ExpectedVoskZipSha256 <hash> to pin-verify the Vosk zip
  (Get-FileHash is printed either way; pin the hash in your fork/CI
  after first download — see docs/BUNDLING.md).
#>
[CmdletBinding()]
param(
    [string]$OutDir = "runtime\vosk-lib",
    [string]$RedistDir = "runtime",
    [string]$VoskVersion = "0.3.45",
    [string]$ExpectedVoskZipSha256 = "",
    [switch]$SkipRedist
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"  # avoid slow progress rendering on large downloads

New-Item -ItemType Directory -Force -Path $OutDir, $RedistDir | Out-Null
$zipName = "vosk-win64-$VoskVersion.zip"
$zipUrl = "https://github.com/alphacep/vosk-api/releases/download/v$VoskVersion/$zipName"
$zipPath = Join-Path $RedistDir $zipName

Write-Host "Downloading $zipUrl"
Invoke-WebRequest -Uri $zipUrl -OutFile $zipPath
$hash = (Get-FileHash -Algorithm SHA256 -Path $zipPath).Hash
Write-Host "SHA256($zipName) = $hash"
if ($ExpectedVoskZipSha256 -and $hash -ne $ExpectedVoskZipSha256.ToUpperInvariant()) {
    throw "SHA256 mismatch for ${zipName}: got $hash, expected $($ExpectedVoskZipSha256.ToUpperInvariant())"
}

$extractDir = Join-Path $RedistDir "vosk-extract"
if (Test-Path $extractDir) { Remove-Item -Recurse -Force $extractDir }
Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

# The zip may contain a top-level folder; locate files recursively.
$required = @("libvosk.dll", "libvosk.lib", "libgcc_s_seh-1.dll", "libstdc++-6.dll", "libwinpthread-1.dll")
foreach ($name in $required) {
    $found = Get-ChildItem -Path $extractDir -Recurse -Filter $name | Select-Object -First 1
    if (-not $found) { throw "Required file $name not found inside $zipName" }
    Copy-Item -Force $found.FullName (Join-Path $OutDir $name)
    $h = (Get-FileHash -Algorithm SHA256 -Path (Join-Path $OutDir $name)).Hash
    Write-Host ("  {0} -> {1}  SHA256={2}" -f $name, $OutDir, $h)
}
$header = Get-ChildItem -Path $extractDir -Recurse -Filter "vosk.h" | Select-Object -First 1
if ($header) { Copy-Item -Force $header.FullName (Join-Path $OutDir "vosk.h") }

if (-not $SkipRedist) {
    $redistUrl = "https://aka.ms/vs/17/release/vc_redist.x64.exe"
    $redistPath = Join-Path $RedistDir "vc_redist.x64.exe"
    Write-Host "Downloading $redistUrl"
    Invoke-WebRequest -Uri $redistUrl -OutFile $redistPath
    $rh = (Get-FileHash -Algorithm SHA256 -Path $redistPath).Hash
    Write-Host "SHA256(vc_redist.x64.exe) = $rh"
}

Write-Host "Vosk runtime ready in $OutDir (build with VOSK_LIB_PATH pointing there, or keep the default runtime\vosk-lib)."
