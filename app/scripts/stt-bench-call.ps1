# STT benchmark on online-call audio (clips from make-call-clips.mjs). Denoiser off. Appends to .models\bench-results.csv and .models\bench-log.txt.
# Usage: pwsh scripts/stt-bench-call.ps1 -Exe <path to a COPY of adsum.exe> [-Models moonshine-tiny,moonshine-base,parakeet]
param(
  [Parameter(Mandatory)][string]$Exe,
  [string[]]$Models = @('moonshine-tiny', 'moonshine-base', 'parakeet'),
  [string[]]$Clips = @('clean', 'opus16', 'opus8_loss5', 'g711', 'room_opus16', 'cheapmic_opus16')
)
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$modelDirs = @{
  'moonshine-tiny' = Join-Path $root '.models\moonshine-tiny'
  'moonshine-base' = Join-Path $root '.models\moonshine'
  'parakeet'       = Join-Path $env:LOCALAPPDATA 'com.adsum.app\models'
}
$wer = Join-Path $PSScriptRoot 'wer.mjs'
$csv = Join-Path $root '.models\bench-results.csv'; $log = Join-Path $root '.models\bench-log.txt'
$rows = @()
foreach ($m in $Models) { foreach ($c in $Clips) {
  $wav = if ($c -eq 'clean') { Join-Path $root '.models\speech-sample.wav' } else { Join-Path $root ".models\call\$c.wav" }
  $env:ADSUM_MODELS_DIR = $modelDirs[$m]; $env:ADSUM_SELFTEST_WAV = $wav; $env:ADSUM_SELFTEST_SECS = '1'
  $env:ADSUM_STT_MODEL = ($m -replace 'moonshine-base','moonshine-base' ); $env:ADSUM_SELFTEST_WAV_ONLY = '1'; $env:ADSUM_DENOISE = '0'
  $out = Join-Path $env:TEMP 'adsum-stt-bench-call.txt'
  $p = Start-Process $Exe -ArgumentList '--selftest' -NoNewWindow -PassThru -RedirectStandardOutput $out
  $peak = 0
  while (-not $p.HasExited) { $p.Refresh(); if ($p.PrivateMemorySize64 -gt $peak) { $peak = $p.PrivateMemorySize64 }; Start-Sleep -Milliseconds 100 }
  $txt = Get-Content $out -Raw
  $load = if ($txt -match 'STT load ([\d.]+)s') { [double]$Matches[1] } else { $null }
  $rtf = if ($txt -match 'RTF ([\d.]+)') { [double]$Matches[1] } else { $null }
  $hyp = if ($txt -match 'STT wav: "(.*)"\s+decode') { $Matches[1] } else { '' }
  $loaded = if ($txt -match 'STT load [\d.]+s from ([^\r\n]*)') { Split-Path $Matches[1] -Leaf } else { '?' }
  $note = if ($txt -match 'STT wav (streaming:[^\r\n]*)') { $Matches[1] } else { '' }
  $w = $hyp | node $wer - 2>$null
  $cond = if ($c -eq 'clean') { 'clean' } else { "call_$c" }
  $rows += [pscustomobject]@{ Model = $m; Clip = $cond; Denoise = 0; WER = [double]$w; RTF = $rtf; LoadS = $load; PeakMB = [math]::Round($peak / 1MB); Note = "model=$loaded"; Text = $hyp }
  $line = "{0,-15} {1,-20} WER {2,5}%  RTF {3}  load {4}s  peak {5} MB" -f $m, $cond, $w, $rtf, $load, [math]::Round($peak / 1MB)
  Write-Host $line; Add-Content $log $line; Add-Content $log "    $hyp"
} }
Add-Content $csv (($rows | ConvertTo-Csv -NoTypeInformation) | Select-Object -Skip 1)

