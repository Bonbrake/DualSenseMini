# Install the release build to a permanent per-user folder and repair
# shortcuts that pointed at a since-deleted build output (target\).
# Re-run after `cargo clean` or moving the repo. Safe to re-run.
param(
    [switch]$SkipBuild
)

$ErrorActionPreference = 'Stop'
$repoRoot = Split-Path -Parent $PSScriptRoot
$installDir = Join-Path $env:LOCALAPPDATA 'Programs\DualSenseMini'
$installExe = Join-Path $installDir 'dualsense-mini.exe'

if (Get-Process -Name 'dualsense-mini' -ErrorAction SilentlyContinue) {
    throw 'DualSenseMini is running. Quit it from the tray icon, then re-run this script.'
}

if (-not $SkipBuild) {
    Push-Location $repoRoot
    try {
        cargo build --release --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
}

$srcExe = Join-Path $repoRoot 'target\release\dualsense-mini.exe'
$srcDll = Join-Path $repoRoot 'ViGEmClient.dll'
if (-not (Test-Path -LiteralPath $srcExe)) {
    throw "Release exe not found at $srcExe. Run without -SkipBuild to build it."
}

New-Item -ItemType Directory -Path $installDir -Force | Out-Null
Copy-Item -LiteralPath $srcExe -Destination $installExe -Force
Copy-Item -LiteralPath $srcDll -Destination (Join-Path $installDir 'ViGEmClient.dll') -Force

$shell = New-Object -ComObject WScript.Shell
function Set-DualSenseShortcut([string]$Path) {
    $s = $shell.CreateShortcut($Path)
    $s.TargetPath = $installExe
    $s.WorkingDirectory = $installDir
    $s.IconLocation = "$installExe,0"
    $s.Description = 'DualSenseMini - DualSense controller settings, light bar, vibration and Xbox 360 mode'
    $s.WindowStyle = 1
    $s.Save()
    Write-Host "shortcut: $Path"
}

Set-DualSenseShortcut (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\DualSenseMini.lnk')

# Windows decides what is pinned; only repair an existing pin in place.
$pinned = Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar\DualSenseMini.lnk'
if (Test-Path -LiteralPath $pinned) {
    Set-DualSenseShortcut $pinned
}

# Preserve the app's autostart on/off state; only fix its path when the
# registry entry already exists. The app's own toggle owns creating it.
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$run = Get-ItemProperty -Path $runKey -Name 'DualSenseMini' -ErrorAction SilentlyContinue
if ($run) {
    Set-ItemProperty -Path $runKey -Name 'DualSenseMini' -Value ('"' + $installExe + '" --tray')
    # A config.json that predates this install cannot know autostart is on.
    $cfgPath = Join-Path $installDir 'config.json'
    if (-not (Test-Path -LiteralPath $cfgPath)) {
        Set-Content -LiteralPath $cfgPath -Value '{"autostart": true}'
    }
    Write-Host 'autostart: path repaired'
}

Write-Host "Installed: $installExe"
Write-Host 'Tip: pin DualSenseMini to the taskbar from the Start Menu (right-click > More > Pin to taskbar).'