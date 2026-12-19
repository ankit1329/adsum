# Repeatable STT benchmark: every model x clip, with and without the GTCRN denoiser. Release build required.
# Usage: pwsh scripts/stt-bench.ps1 [-Models zipformer,moonshine-tiny,moonshine-base,parakeet] [-Clips clean,babble10,babble5,farfield] [-NoDenoise]
# Prereqs: models in .models\ (see get-stt-model.ps1), clips from make-babble.ps1 (PS 5.1) + `node make-noisy.mjs`.
# Output: table on screen plus .models\bench-results.csv
param(
  [string[]]$Models = @('zipformer', 'moonshine-tiny', 'moonshine-base', 'parakeet'),
  [string[]]$Clips = @('clean', 'babble10', 'babble5', 'farfield'),
  [switch]$NoDenoise
)
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$exe = Join-Path $root 'app\src-tauri\target\release\adsum.exe'
$modelDirs = @{
  'zipformer'      = Join-Path $root '.models\zipformer'
  'moonshine-tiny' = Join-Path $root '.models\moonshine-tiny'
  'moonshine-base' = Join-Path $root '.models\moonshine'
  'parakeet'       = Join-Path $env:LOCALAPPDATA 'com.adsum.app\models'
}
$clipFiles = @{
  'clean' = Join-Path $root '.models\speech-sample.wav'
  'babble10' = Join-Path $root '.models\noise\babble10.wav'
  'babble5' = Join-Path $root '.models\noise\babble5.wav'
  'farfield' = Join-Path $root '.models\noise\farfield.wav'
}
$wer = Join-Path $PSScriptRoot 'wer.mjs'
$rows = @()
foreach ($m in $Models) {
  foreach ($dn in $(if ($NoDenoise) { @(0) } else { @(0, 1) })) {
    foreach ($c in $Clips) {
      $env:ADSUM_MODELS_DIR = $modelDirs[$m]
      $env:ADSUM_SELFTEST_WAV = $clipFiles[$c]
      $env:ADSUM_SELFTEST_SECS = '1'
      $env:ADSUM_SELFTEST_WAV_ONLY = '1'
      $env:ADSUM_DENOISE = "$dn"
      $env:ADSUM_DENOISE_MODEL = Join-Path $root '.models\denoise\gtcrn_simple.onnx'
      $out = Join-Path $env:TEMP 'adsum-stt-bench.txt'
      $p = Start-Process $exe -ArgumentList '--selftest' -NoNewWindow -PassThru -RedirectStandardOutput $out
      $peak = 0
      while (-not $p.HasExited) {
        $p.Refresh(); if ($p.PrivateMemorySize64 -gt $peak) { $peak = $p.PrivateMemorySize64 }
        Start-Sleep -Milliseconds 100
      }
      $txt = Get-Content $out -Raw
      $load = if ($txt -match 'STT load ([\d.]+)s') { [double]$Matches[1] } else { $null }
      $rtf = if ($txt -match 'RTF ([\d.]+)') { [double]$Matches[1] } else { $null }
      $hyp = if ($txt -match 'STT wav: "(.*)"\s+decode') { $Matches[1] } else { '' }
      $note = if ($txt -match 'STT wav (streaming:[^\r\n]*)') { $Matches[1] } else { '' }
      $w = $hyp | node $wer - 2>$null
      $rows += [pscustomobject]@{ Model = $m; Clip = $c; Denoise = $dn; WER = [double]$w; RTF = $rtf; LoadS = $load; PeakMB = [math]::Round($peak / 1MB); Note = $note; Text = $hyp }
      Write-Host ("{0,-15} {1,-9} dn={2} WER {3,5}%  RTF {4}  load {5}s  peak {6} MB" -f $m, $c, $dn, $w, $rtf, $load, [math]::Round($peak / 1MB))
    }
  }
}
$rows | Export-Csv (Join-Path $root '.models\bench-results.csv') -NoTypeInformation
"`nWER % (lower is better); columns = clip, rows = model / denoiser"
$rows | Group-Object Model, Denoise | ForEach-Object {
  $o = [ordered]@{ Model = $_.Group[0].Model; Denoise = $_.Group[0].Denoise }
  foreach ($r in $_.Group) { $o[$r.Clip] = $r.WER }
  $o['RTF(avg)'] = [math]::Round((($_.Group | Measure-Object RTF -Average).Average), 3)
  $o['LoadS'] = [math]::Round((($_.Group | Measure-Object LoadS -Average).Average), 2)
  $o['PeakMB'] = ($_.Group | Measure-Object PeakMB -Maximum).Maximum
  [pscustomobject]$o
} | Format-Table -AutoSize
