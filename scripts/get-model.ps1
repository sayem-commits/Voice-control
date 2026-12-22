<#
.SYNOPSIS
  Downloads the Vosk small English speech model into .\models\
  (git-ignored; ~40 MB — models are never committed to git).

.DESCRIPTION
  vosk-model-small-en-us-0.15 (Kaldi/Vosk, Apache-2.0) from
  https://alphacephei.com/vosk/models — the only model that supports
  Vosk's grammar mode needed for reliable command recognition.
  The SHA-256 below is pinned and verified; the script refuses to
  install a download whose hash differs.
#>
[CmdletBinding()]
param(
    [string]$OutDir = "models",
    [switch]$Force
)
$ErrorActionPreference = "Stop"
$ProgressPreference = "SilentlyContinue"  # avoid slow progress rendering on large downloads

$ModelName = "vosk-model-small-en-us-0.15"
$Url = "https://alphacephei.com/vosk/models/$ModelName.zip"
$ExpectedSha256 = "30F26242C4EB449F948E42CB302DD7A686CB29A3423A8367F99FF41780942498"

$dest = Join-Path $OutDir $ModelName
if ((Test-Path (Join-Path $dest "am\final.mdl")) -and -not $Force) {
    Write-Host "Model already present at $dest (use -Force to re-download)."
    return
}

New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$zipPath = Join-Path $OutDir "$ModelName.zip"
Write-Host "Downloading $Url"
Invoke-WebRequest -Uri $Url -OutFile $zipPath

$hash = (Get-FileHash -Algorithm SHA256 -Path $zipPath).Hash
Write-Host "SHA256 = $hash"
if ($hash -ne $ExpectedSha256) {
    throw "SHA256 mismatch! Expected $ExpectedSha256, got $hash. Refusing to install (download corrupted or upstream changed — verify at https://alphacephei.com/vosk/models before updating the pin)."
}

$extractDir = Join-Path $OutDir "extract"
if (Test-Path $extractDir) { Remove-Item -Recurse -Force $extractDir }
Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

if (Test-Path $dest) { Remove-Item -Recurse -Force $dest }
Move-Item (Join-Path $extractDir $ModelName) $dest
Remove-Item -Recurse -Force $extractDir
Remove-Item -Force $zipPath

if (-not (Test-Path (Join-Path $dest "am\final.mdl"))) {
    throw "Model extraction failed: am\final.mdl missing under $dest"
}
Write-Host "Model installed to $dest"
