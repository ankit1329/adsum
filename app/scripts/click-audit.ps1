# Click/visibility audit: which on-screen points would an Adsum window (or its WebView2 children) catch?
# Read-only: never clicks. Usage: powershell -NoProfile -ExecutionPolicy Bypass -File click-audit.ps1 [-Step 16]
param([int]$Step = 16)

Add-Type @"
using System;
using System.Text;
using System.Runtime.InteropServices;
using System.Collections.Generic;
public static class CA {
  public delegate bool EnumProc(IntPtr h, IntPtr l);
  [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr l);
  [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
  [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr h, out RECT r);
  [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int i);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
  [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
  [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h, uint f);
  [DllImport("user32.dll")] public static extern int GetSystemMetrics(int i);
  [DllImport("dwmapi.dll")] public static extern int DwmGetWindowAttribute(IntPtr h, int a, out int v, int s);
  [StructLayout(LayoutKind.Sequential)] public struct RECT { public int L, T, R, B; }
  [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
  public static List<IntPtr> Top() { var l = new List<IntPtr>(); EnumWindows((h, p) => { l.Add(h); return true; }, IntPtr.Zero); return l; }
  public static string Cls(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
  public static int TitleLen(IntPtr h) { var s = new StringBuilder(512); return GetWindowText(h, s, 512); }
  public static uint Pid(IntPtr h) { uint p; GetWindowThreadProcessId(h, out p); return p; }
  public static bool Cloaked(IntPtr h) { int v; return DwmGetWindowAttribute(h, 14, out v, 4) == 0 && v != 0; }
}
"@

$adsum = @(Get-Process adsum -ErrorAction SilentlyContinue)
if (-not $adsum) { "No adsum.exe running."; exit 0 }
$pids = @{}
foreach ($p in $adsum) {
  $pids[[uint32]$p.Id] = "adsum"
  # WebView2 children of each adsum process
  Get-CimInstance Win32_Process -Filter "ParentProcessId=$($p.Id)" | ForEach-Object {
    $pids[[uint32]$_.ProcessId] = $_.Name
    Get-CimInstance Win32_Process -Filter "ParentProcessId=$($_.ProcessId)" | ForEach-Object { $pids[[uint32]$_.ProcessId] = $_.Name }
  }
}
"adsum processes: $($adsum.Id -join ', ')  (+ $($pids.Count - $adsum.Count) child processes)"

"`n-- Top-level windows owned by Adsum --"
foreach ($h in [CA]::Top()) {
  $wpid = [CA]::Pid($h)
  if (-not $pids.ContainsKey($wpid)) { continue }
  $r = New-Object CA+RECT; [void][CA]::GetWindowRect($h, [ref]$r)
  $ex = [CA]::GetWindowLong($h, -20)
  $flags = @()
  if ($ex -band 0x80000) { $flags += "LAYERED" }
  if ($ex -band 0x20) { $flags += "TRANSPARENT" }
  if ($ex -band 0x8) { $flags += "TOPMOST" }
  if ($ex -band 0x8000000) { $flags += "NOACTIVATE" }
  "{0,-10} visible={1,-5} cloaked={2,-5} {3}x{4} at ({5},{6})  class={7} titleLen={8} [{9}] pid={10}" -f `
    $h, [CA]::IsWindowVisible($h), [CA]::Cloaked($h), ($r.R - $r.L), ($r.B - $r.T), $r.L, $r.T, [CA]::Cls($h), [CA]::TitleLen($h), ($flags -join ','), $wpid
}

"`n-- Hit test: screen points that land on an Adsum window (step $Step px) --"
$vx = [CA]::GetSystemMetrics(76); $vy = [CA]::GetSystemMetrics(77); $vw = [CA]::GetSystemMetrics(78); $vh = [CA]::GetSystemMetrics(79)
$hits = @{}
for ($y = $vy; $y -lt $vy + $vh; $y += $Step) {
  for ($x = $vx; $x -lt $vx + $vw; $x += $Step) {
    $pt = New-Object CA+POINT; $pt.X = $x; $pt.Y = $y
    $w = [CA]::WindowFromPoint($pt)
    if ($w -eq [IntPtr]::Zero) { continue }
    $root = [CA]::GetAncestor($w, 2)
    $wpid = [CA]::Pid($root)
    if ($pids.ContainsKey($wpid)) {
      $k = "$root"
      if (-not $hits.ContainsKey($k)) { $hits[$k] = @{n = 0; minx = $x; miny = $y; maxx = $x; maxy = $y; vis = [CA]::IsWindowVisible($root); cls = [CA]::Cls($root)} }
      $e = $hits[$k]; $e.n++; if ($x -lt $e.minx) { $e.minx = $x }; if ($y -lt $e.miny) { $e.miny = $y }; if ($x -gt $e.maxx) { $e.maxx = $x }; if ($y -gt $e.maxy) { $e.maxy = $y }
    }
  }
}
if ($hits.Count -eq 0) { "None: no Adsum window catches clicks at the sampled points." }
foreach ($k in $hits.Keys) {
  $e = $hits[$k]
  "window {0} class={1} visible={2}: catches {3} sample points, area ~({4},{5})-({6},{7}) = ~{8}x{9} px" -f $k, $e.cls, $e.vis, $e.n, $e.minx, $e.miny, $e.maxx, $e.maxy, ($e.maxx - $e.minx + $Step), ($e.maxy - $e.miny + $Step)
}
