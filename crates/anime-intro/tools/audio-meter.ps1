# Proves the score reaches the speakers: samples the default output endpoint's peak meter
# (WASAPI IAudioMeterInformation) for 1 s of silence, then while the preview plays the intro.
# The meter reads the whole endpoint, so keep other sound off while running it.
#   powershell -NoProfile -ExecutionPolicy Bypass -File tools/audio-meter.ps1
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;
[ComImport, Guid("BCDE0395-E52F-467C-8E3D-C4579291692E")] class MMDeviceEnumeratorCo {}
[Guid("A95664D2-9614-4F35-A746-DE8DB63617E6"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDeviceEnumerator {
  int EnumAudioEndpoints(int flow, int mask, out IntPtr devices);
  int GetDefaultAudioEndpoint(int flow, int role, out IMMDevice device);
}
[Guid("D666063F-1587-4E43-81F1-B948E807363F"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IMMDevice {
  int Activate(ref Guid iid, int ctx, IntPtr p, [MarshalAs(UnmanagedType.IUnknown)] out object o);
}
[Guid("C02216F6-8C67-4B5B-9D00-D008E73E0064"), InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IAudioMeterInformation { int GetPeakValue(out float peak); }
public static class Meter {
  static IAudioMeterInformation m;
  public static void Open() {
    var e = (IMMDeviceEnumerator)new MMDeviceEnumeratorCo();
    IMMDevice d; Marshal.ThrowExceptionForHR(e.GetDefaultAudioEndpoint(0, 1, out d));
    var iid = typeof(IAudioMeterInformation).GUID; object o;
    Marshal.ThrowExceptionForHR(d.Activate(ref iid, 23, IntPtr.Zero, out o));
    m = (IAudioMeterInformation)o;
  }
  public static float Peak() { float p; m.GetPeakValue(out p); return p; }
}
"@
[Meter]::Open()
function Sample([double]$seconds) {
    $sw = [Diagnostics.Stopwatch]::StartNew(); $v = @()
    while ($sw.Elapsed.TotalSeconds -lt $seconds) { $v += [Meter]::Peak(); Start-Sleep -Milliseconds 25 }
    return $v
}
$quiet = Sample 1.0
$env:ANIME_INTRO_QUIT = "1"; $env:ANIME_INTRO_SIZE = "960x540"
Remove-Item Env:ANIME_INTRO_MUTE -ErrorAction SilentlyContinue
$p = Start-Process -FilePath (Resolve-Path "target/release/examples/preview.exe").Path -PassThru
$sw = [Diagnostics.Stopwatch]::StartNew(); $trace = @()
while (-not $p.HasExited -and $sw.Elapsed.TotalSeconds -lt 12) { $trace += ,@($sw.Elapsed.TotalSeconds, [Meter]::Peak()); Start-Sleep -Milliseconds 25 }
if (-not $p.HasExited) { $p.Kill() }
$playing = $trace | ForEach-Object { $_[1] }
"quiet endpoint peak: max {0:0.0000}" -f ($quiet | Measure-Object -Maximum).Maximum
"during the intro:    max {0:0.0000}, mean {1:0.0000} over {2} samples" -f ($playing | Measure-Object -Maximum).Maximum, ($playing | Measure-Object -Average).Average, $playing.Count
$first = $trace | Where-Object { $_[1] -gt 0.001 } | Select-Object -First 1
if ($first) { "first sound {0:0.00} s after launch" -f $first[0] }
foreach ($s in 1..8) {
    $w = $trace | Where-Object { $_[0] -ge $s - 1 -and $_[0] -lt $s } | ForEach-Object { $_[1] }
    if ($w) { "  {0}-{1} s: peak {2:0.0000}" -f ($s - 1), $s, ($w | Measure-Object -Maximum).Maximum }
}
