<#
.SYNOPSIS
  DualSenseMini tray smoke test: parked CPU, tray-click show, second-launch
  show, and minimized CPU. Exits non-zero if any check fails.

.DESCRIPTION
  Regression guard for the hidden-window event-loop spin: when parked in
  the tray (or minimized), update() gets no frames, so tray Show/Quit,
  second-launch show and idle power-off must not depend on frames, and
  the process must not peg a core. Run after building:

    cargo build --release
    pwsh -File scripts\smoke.ps1

  Options:
    -Exe <path>   exe to test (default: target\release\dualsense-mini.exe)
    -KeepRunning  leave the app running at the end instead of stopping it
#>
param(
    [string]$Exe = "",
    [switch]$KeepRunning
)
$ErrorActionPreference = "Stop"

if (-not $Exe) {
    $Exe = Join-Path (Split-Path -Parent $PSScriptRoot) "target\release\dualsense-mini.exe"
}
if (-not (Test-Path $Exe)) {
    Write-Error "exe not found: $Exe (build first: cargo build --release)"
}

Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public class SmokeWin {
  [DllImport("user32.dll")] public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr c);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int c);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr l);
  public static IntPtr MainHwnd = IntPtr.Zero;
  public static IntPtr TrayHwnd = IntPtr.Zero;
  public static bool FindCb(IntPtr h, IntPtr l) {
    var t = new StringBuilder(256); GetWindowText(h, t, 256);
    var c = new StringBuilder(256); GetClassName(h, c, 256);
    if (t.ToString().StartsWith("DualSenseMini v")) MainHwnd = h;
    if (c.ToString() == "tray_icon_app") TrayHwnd = h;
    return true;
  }
}
'@
[void][SmokeWin]::SetThreadDpiAwarenessContext([IntPtr](-4))

$script:failures = 0
function Check($name, $ok, $detail) {
    if ($ok) { Write-Output ("PASS " + $name + " (" + $detail + ")") }
    else { Write-Output ("FAIL " + $name + " (" + $detail + ")"); $script:failures++ }
}
function Find-Wins {
    [SmokeWin]::MainHwnd = [IntPtr]::Zero
    [SmokeWin]::TrayHwnd = [IntPtr]::Zero
    $cb = [SmokeWin+EnumProc][SmokeWin]::FindCb
    [void][SmokeWin]::EnumWindows($cb, [IntPtr]::Zero)
}
function Visible { Find-Wins; return [SmokeWin]::MainHwnd -ne [IntPtr]::Zero -and [SmokeWin]::IsWindowVisible([SmokeWin]::MainHwnd) }
function CpuDelta($proc, $secs) {
    if ($proc.HasExited) { return 999 }
    $c1 = (Get-Process -Id $proc.Id).CPU
    Start-Sleep -Seconds $secs
    $c2 = (Get-Process -Id $proc.Id).CPU
    return [math]::Round($c2 - $c1, 3)
}
function Park {
    Find-Wins
    [void][SmokeWin]::PostMessage([SmokeWin]::MainHwnd, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
    Start-Sleep -Seconds 2
}

$old = Get-Process dualsense-mini -ErrorAction SilentlyContinue
if ($old) {
    $old | Stop-Process -Force
    $old | Wait-Process -Timeout 10 -ErrorAction SilentlyContinue
}
Start-Sleep -Milliseconds 700
$proc = Start-Process $Exe -RedirectStandardOutput "$env:TEMP\dsmoke_out.txt" -RedirectStandardError "$env:TEMP\dsmoke_err.txt" -PassThru
try {
    $deadline = (Get-Date).AddSeconds(20)
    while (-not (Visible) -and -not $proc.HasExited -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 500 }
    $startDetail = if ($proc.HasExited) { "process exited (single-instance bounce?)" } else { "window up" }
    Check "starts visible" (Visible) $startDetail

    Park
    Check "parks hidden" (-not (Visible)) "after WM_CLOSE"
    $cpu = CpuDelta $proc 3
    Check "parked CPU near zero" ($cpu -lt 0.75) ("delta=" + $cpu + "s/3s")

    Find-Wins
    [void][SmokeWin]::PostMessage([SmokeWin]::TrayHwnd, 6002, [IntPtr]::Zero, [IntPtr](0x0201))
    Start-Sleep -Seconds 2
    Check "tray click shows" (Visible) "after tray left-click"

    Park
    $cpu = CpuDelta $proc 3
    Check "re-parked CPU near zero" ($cpu -lt 0.75) ("delta=" + $cpu + "s/3s")

    $p2 = Start-Process $Exe -RedirectStandardOutput "$env:TEMP\dsmoke_out2.txt" -RedirectStandardError "$env:TEMP\dsmoke_err2.txt" -PassThru
    Start-Sleep -Seconds 2
    Check "second launch shows" (Visible) "after relaunch (single-instance)"

    Find-Wins
    [void][SmokeWin]::ShowWindow([SmokeWin]::MainHwnd, 6)
    Start-Sleep -Milliseconds 800
    $cpu = CpuDelta $proc 3
    Check "minimized CPU near zero" ($cpu -lt 0.75) ("delta=" + $cpu + "s/3s")
    Find-Wins
    [void][SmokeWin]::ShowWindow([SmokeWin]::MainHwnd, 9)
    Start-Sleep -Seconds 1
    Check "restore from taskbar" (Visible) "after SW_RESTORE"
}
finally {
    if (-not $KeepRunning) {
        Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
    }
}

if ($script:failures -gt 0) {
    Write-Output ("SMOKE FAILED: " + $script:failures + " check(s)")
    exit 1
}
Write-Output "SMOKE PASSED"