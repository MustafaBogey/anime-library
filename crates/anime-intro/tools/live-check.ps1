# Live check: plays the intro once in a real window (release build), with sound unless -Mute,
# then reports frame intervals, the score's drift from the picture, CPU use, and saves window
# captures. Run from the crate root after `cargo build --release --example preview`:
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools/live-check.ps1 [-Size 1920x1080] [-Mute]
param(
    [string]$Size = "1920x1080",
    [switch]$Mute,
    [double[]]$Shots = @(2.6, 5.7),
    [string]$Out = "docs/live"
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class W32 {
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
}
"@
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$exe = (Resolve-Path "target/release/examples/preview.exe").Path
$log = Join-Path $Out "preview-stderr.log"
$env:ANIME_INTRO_LOG = "1"
$env:ANIME_INTRO_QUIT = "1"
$env:ANIME_INTRO_SIZE = $Size
if ($Mute) { $env:ANIME_INTRO_MUTE = "1" } else { Remove-Item Env:ANIME_INTRO_MUTE -ErrorAction SilentlyContinue }

$sw = [Diagnostics.Stopwatch]::StartNew()
$p = Start-Process -FilePath $exe -PassThru -RedirectStandardError $log -WindowStyle Normal
while ($p.MainWindowHandle -eq 0 -and $sw.Elapsed.TotalSeconds -lt 10) { Start-Sleep -Milliseconds 20; $p.Refresh() }
$shown = $sw.Elapsed.TotalSeconds
$h = $p.MainWindowHandle
[W32]::SetForegroundWindow($h) | Out-Null
$cpu0 = $p.TotalProcessorTime
$t0 = $sw.Elapsed.TotalSeconds
foreach ($s in $Shots) {
    while ($sw.Elapsed.TotalSeconds - $shown -lt $s) { Start-Sleep -Milliseconds 5 }
    $p.Refresh(); $h = $p.MainWindowHandle
    $r = New-Object W32+RECT; [W32]::GetClientRect($h, [ref]$r) | Out-Null
    $pt = New-Object W32+POINT; [W32]::ClientToScreen($h, [ref]$pt) | Out-Null
    $w = $r.R - $r.L; $hh = $r.B - $r.T
    if ($w -gt 0 -and $hh -gt 0) {
        $bmp = New-Object Drawing.Bitmap $w, $hh
        $g = [Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($pt.X, $pt.Y, 0, 0, $bmp.Size)
        $file = Join-Path $Out ("window-{0:0.0}s.png" -f $s)
        $bmp.Save($file, [Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
        "capture ~{0:0.0} s after the window showed: {1} ({2}x{3})" -f $s, $file, $w, $hh
    } else {
        "capture at {0:0.0} s skipped: client rect {1}x{2} for window {3}" -f $s, $w, $hh, $h
    }
}
$p.Refresh()
$cpuMid = $p.TotalProcessorTime
$tMid = $sw.Elapsed.TotalSeconds
if (-not $p.WaitForExit(15000)) { $p.CloseMainWindow() | Out-Null; if (-not $p.WaitForExit(3000)) { $p.Kill() } }
$wall = $tMid - $t0
$cpu = ($cpuMid - $cpu0).TotalSeconds
"window showed {0:0.00} s after launch" -f $shown
"CPU while playing: {0:0.00} s of CPU over {1:0.00} s wall = {2:0.0}% of one core ({3:0.0}% of all {4} logical cores)" -f $cpu, $wall, (100 * $cpu / $wall), (100 * $cpu / $wall / [Environment]::ProcessorCount), [Environment]::ProcessorCount
"--- preview log ---"
Get-Content $log | Where-Object { $_ -match "\[intro\]|rune:|error|panic" }
