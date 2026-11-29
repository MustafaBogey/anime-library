# Drives a running AnimeRune window for end-to-end checks: screenshots (screen pixels, so the
# GPU-composited video is included), clicks, moves, wheel and keys at window-relative physical
# pixels (the same coordinates as the screenshots), and a CPU sample.
#
#   drive.ps1 snap  -Out shot.png
#   drive.ps1 click -X 400 -Y 300        drive.ps1 dbl -X 400 -Y 300
#   drive.ps1 move  -X 400 -Y 300        drive.ps1 wheel -X 400 -Y 300 -Delta 120
#   drive.ps1 drag  -X 400 -Y 300 -Delta -300   (sideways, with a fling)
#   drive.ps1 keys  -Keys "{ESC}"        (SendKeys syntax: " ", "{LEFT}", "+{RIGHT}", "a")
#   drive.ps1 cpu   -Seconds 10          (% of one core, averaged)
#   drive.ps1 rect                       drive.ps1 size -X 1200 -Y 900   (outer size, physical px)
param(
    [Parameter(Position = 0)][string]$Cmd = "rect",
    [string]$Process = "AnimeRune",
    [string]$Out = "shot.png",
    [int]$X = 0, [int]$Y = 0, [int]$Delta = 120,
    [string]$Keys = "",
    [double]$Seconds = 10
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type -AssemblyName System.Windows.Forms
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [StructLayout(LayoutKind.Sequential)] public struct R { public int L, T, Ri, B; }
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out R r);
  [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool repaint);
  [DllImport("user32.dll")] public static extern void mouse_event(uint f, int dx, int dy, int data, UIntPtr extra);
  [DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint f, UIntPtr extra);
  [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
}
"@
[W]::SetProcessDPIAware() | Out-Null

$p = Get-Process $Process -ErrorAction Stop | Where-Object { $_.MainWindowHandle -ne 0 } | Select-Object -First 1
if (-not $p) { throw "no window for $Process" }
$h = $p.MainWindowHandle

function Focus {
    if ([W]::GetForegroundWindow() -ne $h) {
        # an Alt tap lets a background process take the foreground
        [W]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [W]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
        [W]::SetForegroundWindow($h) | Out-Null
        Start-Sleep -Milliseconds 250
    }
}
function Rect { $r = New-Object W+R; [W]::GetWindowRect($h, [ref]$r) | Out-Null; $r }
function At([int]$x, [int]$y) { $r = Rect; [W]::SetCursorPos($r.L + $x, $r.T + $y) | Out-Null }

switch ($Cmd) {
    "size" { $r = Rect; [void][W]::MoveWindow($h, $r.L, $r.T, $X, $Y, $true); "sized ${X}x$Y" }
    "rect" { $r = Rect; "rect $($r.L),$($r.T) $($r.Ri - $r.L)x$($r.B - $r.T)" }
    "snap" {
        Focus
        $r = Rect; $w = $r.Ri - $r.L; $hh = $r.B - $r.T
        $bmp = New-Object System.Drawing.Bitmap $w, $hh
        $g = [System.Drawing.Graphics]::FromImage($bmp)
        $g.CopyFromScreen($r.L, $r.T, 0, 0, $bmp.Size)
        $bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
        $g.Dispose(); $bmp.Dispose()
        "saved $Out ${w}x$hh"
    }
    "move" { Focus; At $X $Y; "moved $X,$Y" }
    "click" {
        Focus; At $X $Y; Start-Sleep -Milliseconds 60
        [W]::mouse_event(0x02, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 40
        [W]::mouse_event(0x04, 0, 0, 0, [UIntPtr]::Zero); "clicked $X,$Y"
    }
    "drag" {
        # press at (X, Y), travel Delta px sideways in 20 steps over ~200 ms, release
        Focus; At $X $Y; Start-Sleep -Milliseconds 60
        [W]::mouse_event(0x02, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 30
        foreach ($i in 1..20) { At ($X + [int]($Delta * $i / 20)) $Y; Start-Sleep -Milliseconds 10 }
        [W]::mouse_event(0x04, 0, 0, 0, [UIntPtr]::Zero); "dragged $X,$Y by $Delta"
    }
    "dbl" {
        Focus; At $X $Y; Start-Sleep -Milliseconds 60
        foreach ($i in 1..2) {
            [W]::mouse_event(0x02, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 30
            [W]::mouse_event(0x04, 0, 0, 0, [UIntPtr]::Zero); Start-Sleep -Milliseconds 70
        }
        "double-clicked $X,$Y"
    }
    "wheel" { Focus; At $X $Y; Start-Sleep -Milliseconds 60; [W]::mouse_event(0x0800, 0, 0, $Delta, [UIntPtr]::Zero); "wheel $Delta" }
    "keys" { Focus; [System.Windows.Forms.SendKeys]::SendWait($Keys); "sent $Keys" }
    "cpu" {
        $a = (Get-Process -Id $p.Id).TotalProcessorTime.TotalSeconds
        Start-Sleep -Milliseconds ([int]($Seconds * 1000))
        $b = (Get-Process -Id $p.Id).TotalProcessorTime.TotalSeconds
        "cpu {0:N1}% of one core over {1}s ({2:N1}% of {3} threads)" -f (($b - $a) / $Seconds * 100), $Seconds, (($b - $a) / $Seconds * 100 / [Environment]::ProcessorCount), [Environment]::ProcessorCount
    }
    default { throw "unknown command $Cmd" }
}
