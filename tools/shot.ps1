# Starts the app on a given data folder and saves pictures of its window.
param([string]$Dir, [string]$Out, [string]$Clicks = "")
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System; using System.Runtime.InteropServices;
public class W {
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr h, IntPtr dc, uint f);
  [DllImport("user32.dll")] public static extern IntPtr FindWindowEx(IntPtr p, IntPtr a, string c, string t);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr h, int x, int y, int w, int hh, bool r);
  [DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
  [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr h);
  public struct RECT { public int L, T, R, B; }
}
"@
[W]::SetProcessDPIAware() | Out-Null
$env:DCHAT_DIR = $Dir; $env:DCHAT_LOOPBACK = "1"
$p = Start-Process -FilePath "$PSScriptRoot\..\.cache\testpeer\direct_chat.exe" -PassThru
Start-Sleep -Seconds 4
$p.Refresh(); $h = $p.MainWindowHandle
$k = [W]::GetDpiForWindow($h) / 96.0
[W]::MoveWindow($h, 60, 60, [int](420 * $k), [int](780 * $k), $true) | Out-Null
Start-Sleep -Seconds 1
function Shot($name) {
  $r = New-Object W+RECT; [W]::GetWindowRect($h, [ref]$r) | Out-Null
  $bmp = New-Object System.Drawing.Bitmap ($r.R - $r.L), ($r.B - $r.T)
  $g = [System.Drawing.Graphics]::FromImage($bmp); $dc = $g.GetHdc()
  [W]::PrintWindow($h, $dc, 2) | Out-Null; $g.ReleaseHdc($dc); $g.Dispose()
  $bmp.Save("$Out\$name.png"); $bmp.Dispose()
}
Shot "1"
Write-Output "scale $k"
$view = [W]::FindWindowEx($h, [IntPtr]::Zero, [NullString]::Value, [NullString]::Value)
Write-Output "view $view"
$i = 2
foreach ($c in ($Clicks -split ";" | Where-Object { $_ })) {
  $xy = $c -split ","; $l = [IntPtr](([int]([int]$xy[1] * $k) -shl 16) -bor [int]([int]$xy[0] * $k))
  [W]::PostMessage($view, 0x0200, [IntPtr]0, $l) | Out-Null
  [W]::PostMessage($view, 0x0201, [IntPtr]1, $l) | Out-Null
  [W]::PostMessage($view, 0x0202, [IntPtr]0, $l) | Out-Null
  Start-Sleep -Seconds 2; Shot "$i"; $i++
}
Stop-Process -Id $p.Id
