<#
.SYNOPSIS
  Read-only UI Automation probe for the new Microsoft Teams client (ms-teams.exe, WebView2).
  Run with Windows PowerShell 5.1:  powershell -NoProfile -ExecutionPolicy Bypass -File uia-probe.ps1

.DESCRIPTION
  Never clicks, focuses, types or invokes anything. Only reads properties.
  Privacy: element Name text is NEVER printed, except for elements whose AutomationId /
  ClassName / Name-less role hints suggest roster/tile/caption/presenter/speaking, truncated to 40
  chars. Elements whose id/class hint at chat/message content are never printed by name.
  Output goes to the console and (with -Meeting) to a log in the temp folder only.

  Modes
    (default)   one structural pass: counts by control type/framework/depth, sample of interesting nodes.
    -TwoPass    runs the structural pass twice (second pass shows whether the tree "woke up").
    -Meeting    watches for -WatchSec (30) seconds, polling every 1s; logs when roster/tile/caption/
                speaking/presenter-like elements appear, disappear or change (names truncated to 40).
#>
param(
  [int]$MaxDepth = 14,
  [int]$TimeoutSec = 25,
  [ValidateSet('Raw','Control','Content')][string]$View = 'Raw',
  [switch]$TwoPass,
  [switch]$Meeting,
  [int]$WatchSec = 30,
  [string]$LogDir = $env:TEMP
)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes

$hintRx  = '(?i)roster|participant|tile|caption|subtitle|presenter|presenting|speaker|speaking|spotlight|stage|video-?(tile|renderer)|attendee|mute|raise|hand|active'
$denyRx  = '(?i)message|chat|reply|compose|ckeditor|conversation|post|channel-?pane|mail|body'
$walker  = switch ($View) {
  'Raw'     { [System.Windows.Automation.TreeWalker]::RawViewWalker }
  'Control' { [System.Windows.Automation.TreeWalker]::ControlViewWalker }
  'Content' { [System.Windows.Automation.TreeWalker]::ContentViewWalker }
}

function Get-TeamsWindows {
  $pids = @(Get-Process -Name 'ms-teams','Teams','msteams' -ErrorAction SilentlyContinue | ForEach-Object Id)
  $root = [System.Windows.Automation.AutomationElement]::RootElement
  $kids = $root.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition)
  foreach ($k in $kids) { try { if ($pids -contains $k.Current.ProcessId) { $k } } catch {} }
}

function Short([string]$s) { if ($null -eq $s) { return '' }; $s = ($s -replace '\s+',' ').Trim(); if ($s.Length -gt 40) { $s.Substring(0,40) + '...' } else { $s } }

function Describe($el, [int]$depth) {
  $c = $el.Current
  $id = $c.AutomationId; $cls = $c.ClassName
  $isHint = ($id -match $hintRx) -or ($cls -match $hintRx)
  $isDeny = ($id -match $denyRx) -or ($cls -match $denyRx)
  $name = $c.Name
  $o = [ordered]@{
    Depth = $depth
    Type  = $c.ControlType.ProgrammaticName -replace '^ControlType\.',''
    Class = $cls
    Id    = $id
    Fw    = $c.FrameworkId
    NamedLen = if ($name) { $name.Length } else { 0 }
    Hint  = [bool]$isHint
    Name  = if ($isHint -and -not $isDeny -and $name) { Short $name } else { $null }
  }
  [pscustomobject]$o
}

# Depth-limited, time-limited DFS. Returns list of descriptors.
function Walk($rootEl, [int]$maxDepth, [datetime]$deadline) {
  $out = New-Object System.Collections.Generic.List[object]
  $stack = New-Object System.Collections.Stack
  $stack.Push(@($rootEl, 0))
  while ($stack.Count -gt 0) {
    if ((Get-Date) -gt $deadline) { $out.Add([pscustomobject]@{Depth=-1;Type='TIMEOUT'}); break }
    $pair = $stack.Pop(); $el = $pair[0]; $d = $pair[1]
    try { $out.Add((Describe $el $d)) } catch { continue }
    if ($d -ge $maxDepth) { continue }
    try {
      $child = $walker.GetFirstChild($el)
      $list = @()
      while ($child -ne $null) { $list += ,$child; $child = $walker.GetNextSibling($child) }
      for ($i = $list.Count - 1; $i -ge 0; $i--) { $stack.Push(@($list[$i], ($d + 1))) }
    } catch {}
  }
  $out
}

function Summarize($nodes, $label) {
  Write-Host "=== $label : $($nodes.Count) nodes ===" -ForegroundColor Cyan
  $real = $nodes | Where-Object { $_.Depth -ge 0 }
  if ($nodes | Where-Object { $_.Type -eq 'TIMEOUT' }) { Write-Host "  (walk hit timeout; partial)" -ForegroundColor Yellow }
  if (-not $real) { return }
  Write-Host ("  max depth reached : {0}" -f ($real | Measure-Object Depth -Maximum).Maximum)
  Write-Host ("  named elements    : {0} ({1:P0})" -f ($real | ? NamedLen -gt 0).Count, (($real | ? NamedLen -gt 0).Count / $real.Count))
  Write-Host "  by framework      :" ; $real | Group Fw | Sort Count -Desc | % { Write-Host ("     {0,-10} {1}" -f $_.Name, $_.Count) }
  Write-Host "  by control type   :" ; $real | Group Type | Sort Count -Desc | Select -First 14 | % { Write-Host ("     {0,-18} {1}" -f $_.Name, $_.Count) }
  Write-Host "  by class (top 12) :" ; $real | Group Class | Sort Count -Desc | Select -First 12 | % { Write-Host ("     {0,-40} {1}" -f $_.Name, $_.Count) }
  Write-Host "  depth histogram   :" ; $real | Group Depth | Sort {[int]$_.Name} | % { Write-Host ("     d{0,-3} {1}" -f $_.Name, $_.Count) }
  $ids = $real | ? { $_.Id } | Group { $_.Id -replace '[0-9a-fA-F]{8}-[0-9a-fA-F-]{27}','<guid>' -replace '[A-Za-z0-9]{20,}','<long>' -replace '\d{6,}','<n>' -replace '(?<=^|[_-])r[0-9a-z]{2,4}$','<r>' } | Sort Count -Desc
  Write-Host ("  elements with AutomationId: {0} distinct" -f $ids.Count)
  Write-Host "  hint-matching elements (id/class suggests roster/tile/caption/presenter/speaking):"
  $real | ? Hint | Select -First 40 | % { Write-Host ("     d{0} {1} cls='{2}' id='{3}' nameLen={4} name='{5}'" -f $_.Depth,$_.Type,$_.Class,$_.Id,$_.NamedLen,$_.Name) }
  Write-Host "  distinct AutomationIds (first 40, ids only, no names):"
  $ids | Select -First 40 | % { Write-Host ("     {0} x{1}" -f $_.Name, $_.Count) }
}

function Run-Pass($label) {
  $wins = @(Get-TeamsWindows)
  Write-Host "Teams top-level windows found: $($wins.Count)"
  foreach ($w in $wins) {
    $c = $w.Current
    Write-Host ("- window class='{0}' fw={1} nameLen={2}" -f $c.ClassName, $c.FrameworkId, $c.Name.Length)
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    $sw = [Diagnostics.Stopwatch]::StartNew()
    $nodes = Walk $w $MaxDepth $deadline
    Summarize $nodes ("$label / '{0}' / {1}ms" -f $c.ClassName, $sw.ElapsedMilliseconds)
  }
}

if (-not $Meeting) {
  Run-Pass 'pass 1'
  if ($TwoPass) { Start-Sleep -Seconds 3; Run-Pass 'pass 2 (after first UIA queries)' }
  return
}

# ---- Meeting watch mode ----
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$log = Join-Path $LogDir ("uia-meeting-{0}.log" -f (Get-Date -Format 'HHmmss'))
function L($m) { $line = "{0} {1}" -f (Get-Date -Format 'HH:mm:ss.fff'), $m; Write-Host $line; Add-Content -Path $log -Value $line }
L "meeting watch start; view=$View depth=$MaxDepth watch=${WatchSec}s (names truncated to 40; hint-matching elements only)"
$prev = @{}
$end = (Get-Date).AddSeconds($WatchSec)
$tick = 0
while ((Get-Date) -lt $end) {
  $tick++
  $cur = @{}
  foreach ($w in @(Get-TeamsWindows)) {
    $wc = $w.Current
    $nodes = Walk $w $MaxDepth (Get-Date).AddSeconds([Math]::Min($TimeoutSec, 8))
    $real = $nodes | ? { $_.Depth -ge 0 }
    if ($tick -eq 1) { L ("window cls='{0}' nodes={1} named={2} maxDepth={3}" -f $wc.ClassName, $real.Count, ($real|?{$_.NamedLen -gt 0}).Count, ($real|Measure-Object Depth -Max).Maximum) }
    foreach ($n in ($real | ? Hint)) {
      # key by type|class|id|name so name changes show as remove+add; speaking changes usually alter Name or class
      $k = "{0}|{1}|{2}|{3}" -f $n.Type,$n.Class,$n.Id,$n.Name
      $cur[$k] = $n
    }
  }
  foreach ($k in $cur.Keys) { if (-not $prev.ContainsKey($k)) { L "+ $k (d$($cur[$k].Depth), nameLen=$($cur[$k].NamedLen))" } }
  foreach ($k in $prev.Keys) { if (-not $cur.ContainsKey($k)) { L "- $k" } }
  $prev = $cur
  Start-Sleep -Milliseconds 700
}
L "meeting watch end. total distinct hint elements at end: $($prev.Count)"
Write-Host "Log: $log"
