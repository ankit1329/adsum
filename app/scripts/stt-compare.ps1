# Transcribes the generated speech sample with one model folder and reports load/decode speed and peak private memory.
param([Parameter(Mandatory)][string]$ModelsDir, [string]$Wav = (Join-Path $PSScriptRoot '..\..\.models\speech-sample.wav'), [string]$Profile = 'release')
$env:ADSUM_MODELS_DIR = $ModelsDir
$env:ADSUM_SELFTEST_WAV = (Resolve-Path $Wav).Path
$env:ADSUM_SELFTEST_SECS = '1'
$exe = Join-Path $PSScriptRoot "..\src-tauri\target\$Profile\adsum.exe"
$out = Join-Path $env:TEMP 'adsum-stt-compare.txt'
$p = Start-Process $exe -ArgumentList '--selftest' -NoNewWindow -PassThru -RedirectStandardOutput $out
$peak = 0; $cpu = 0
while (-not $p.HasExited) {
    $p.Refresh()
    if ($p.PrivateMemorySize64 -gt $peak) { $peak = $p.PrivateMemorySize64 }
    $cpu = $p.TotalProcessorTime.TotalSeconds
    Start-Sleep -Milliseconds 100
}
Get-Content $out | Select-String 'STT'
Write-Host ("RESOURCES: CPU {0:N1}s, peak private {1:N0} MB" -f $cpu, ($peak / 1MB))
Remove-Item $out
