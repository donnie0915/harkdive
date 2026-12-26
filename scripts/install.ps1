#Requires -Version 5.1
<#
.SYNOPSIS
    Install HarkDive (CLI + daemon + Overlay) for Windows x64.
.DESCRIPTION
    Copies harkdive.exe and harkdive-overlay.exe into %LOCALAPPDATA%\Programs\HarkDive,
    idempotently adds that directory to the user PATH, initializes config.toml,
    starts the background loopback daemon, and launches the overlay (Ctrl+Shift+H).
#>
[CmdletBinding()]
param(
    [switch]$NoDaemon,
    [switch]$NoOverlay
)

$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$InstallDir = Join-Path $env:LOCALAPPDATA "Programs\HarkDive"

Write-Host "[1/5] Preparing install directory: $InstallDir" -ForegroundColor Cyan
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

$CoreSrc = Join-Path $ScriptDir "harkdive.exe"
$OverlaySrc = Join-Path $ScriptDir "harkdive-overlay.exe"

if (-not (Test-Path $CoreSrc)) {
    throw "Missing harkdive.exe next to this script ($CoreSrc)."
}

Write-Host "[2/5] Copying binaries..." -ForegroundColor Cyan
Copy-Item -Path $CoreSrc -Destination (Join-Path $InstallDir "harkdive.exe") -Force
if (Test-Path $OverlaySrc) {
    Copy-Item -Path $OverlaySrc -Destination (Join-Path $InstallDir "harkdive-overlay.exe") -Force
}

Write-Host "[3/5] Updating user PATH..." -ForegroundColor Cyan
$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
$Segments = @()
if ($UserPath) {
    $Segments = $UserPath -split ";" | Where-Object { $_.Trim() -ne "" }
}
$AlreadyInPath = $Segments | Where-Object { $_.TrimEnd("\") -ieq $InstallDir.TrimEnd("\") }
if (-not $AlreadyInPath) {
    $NewPath = (@($Segments) + $InstallDir) -join ";"
    [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
    $env:Path = "$env:Path;$InstallDir"
    Write-Host "    Added $InstallDir to user PATH." -ForegroundColor Green
} else {
    Write-Host "    $InstallDir is already in user PATH." -ForegroundColor DarkGray
}

$CoreExe = Join-Path $InstallDir "harkdive.exe"
Write-Host "[4/5] Initializing configuration..." -ForegroundColor Cyan
& $CoreExe config init | Out-Null

if (-not $NoDaemon) {
    Write-Host "[5/5] Starting HarkDive background daemon..." -ForegroundColor Cyan
    & $CoreExe daemon start | Out-Host
} else {
    Write-Host "[5/5] Skipping daemon start (-NoDaemon)." -ForegroundColor DarkGray
}

$OverlayExe = Join-Path $InstallDir "harkdive-overlay.exe"
if (-not $NoOverlay -and (Test-Path $OverlayExe)) {
    Write-Host "Launching HarkDiveOverlay (hotkey: Ctrl+Shift+H)..." -ForegroundColor Cyan
    Start-Process -FilePath $OverlayExe | Out-Null
}

Write-Host ""
Write-Host "HarkDive installation complete!" -ForegroundColor Green
Write-Host "  CLI:     $CoreExe"
Write-Host "  Config:  $(Join-Path $env:APPDATA 'harkdive\config.toml')"
Write-Host "  Overlay: $OverlayExe (press Ctrl+Shift+H to toggle)"
Write-Host "  Verify:  harkdive doctor --json"
