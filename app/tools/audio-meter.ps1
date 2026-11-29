# Proves the intro's score reaches the speakers from the real app: samples the default output
# endpoint's peak meter (WASAPI IAudioMeterInformation) for 1 s of silence, launches the exe,
# then prints the loudest peak of each second. Keep other sound off while it runs.
#   powershell -NoProfile -ExecutionPolicy Bypass -File app\tools\audio-meter.ps1 [-Exe path] [-Seconds 8]
param([string]$Exe = "", [double]$Seconds = 8)
$ErrorActionPreference = "Stop"
if (-not $Exe) { $Exe = Join-Path (Split-Path -Parent (Split-Path -Parent $PSScriptRoot)) "dist\AnimeRune\AnimeRune.exe" }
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
public static class ArMeter {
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
[ArMeter]::Open()
function PeakOver([double]$s) {
    $sw = [Diagnostics.Stopwatch]::StartNew(); $max = 0.0
    while ($sw.Elapsed.TotalSeconds -lt $s) { $max = [math]::Max($max, [ArMeter]::Peak()); Start-Sleep -Milliseconds 20 }
    return $max
}
"silence before launch: {0:N4}" -f (PeakOver 1.0)
Start-Process -FilePath $Exe -WorkingDirectory (Split-Path -Parent $Exe) | Out-Null
for ($i = 1; $i -le $Seconds; $i++) { "second {0}: peak {1:N4}" -f $i, (PeakOver 1.0) }
