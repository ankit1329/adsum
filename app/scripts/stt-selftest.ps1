# Runs the spike self-test while Windows speaks a sentence through the speakers,
# and samples the process's CPU time and peak private memory.
param([string]$ModelsDir = '')
$ErrorActionPreference = 'Stop'
$env:ADSUM_SELFTEST_SECS = '9'
if ($ModelsDir) { $env:ADSUM_MODELS_DIR = $ModelsDir }
$exe = Join-Path $PSScriptRoot '..\src-tauri\target\debug\adsum.exe'
$say = 'Hello Adsum. The quarterly review moved to Thursday, and Priya will send the budget numbers by noon.'
Start-Process powershell.exe -WindowStyle Hidden -ArgumentList '-NoProfile', '-Command', "Start-Sleep -Milliseconds 800; Add-Type -AssemblyName System.Speech; (New-Object System.Speech.Synthesis.SpeechSynthesizer).Speak('$say')"
$p = Start-Process $exe -ArgumentList '--selftest' -NoNewWindow -PassThru
$peak = 0
while (-not $p.HasExited) {
    $p.Refresh()
    if ($p.PrivateMemorySize64 -gt $peak) { $peak = $p.PrivateMemorySize64 }
    $cpu = $p.TotalProcessorTime.TotalSeconds
    Start-Sleep -Milliseconds 200
}
$wall = ($p.ExitTime - $p.StartTime).TotalSeconds
Write-Host ("RESOURCES: wall {0:N1}s, CPU {1:N1}s across cores, peak private {2:N0} MB, logical cores {3}" -f $wall, $cpu, ($peak / 1MB), [Environment]::ProcessorCount)
Write-Host "EXPECTED: $say"
