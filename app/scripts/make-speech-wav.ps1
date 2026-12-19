# Writes a ~30 s meeting-style speech sample as 16 kHz mono 16-bit WAV using Windows' built-in voice (no speakers needed).
# Run with Windows PowerShell 5.1 (System.Speech is not in PowerShell 7).
param([string]$Out = (Join-Path $PSScriptRoot '..\..\.models\speech-sample.wav'))
Add-Type -AssemblyName System.Speech
$s = New-Object System.Speech.Synthesis.SpeechSynthesizer
$fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo 16000, ([System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen), ([System.Speech.AudioFormat.AudioChannel]::Mono)
$s.SetOutputToWaveFile($Out, $fmt)
$s.Speak('Hello Adsum. The quarterly review moved to Thursday, and Priya will send the budget numbers by noon. ' +
  'Before that, we need to decide whether the invoice matching service ships in January or waits for the audit fixes. ' +
  'Rahul thinks the error rate on duplicate payments is still too high, around four percent, so he wants another week of testing. ' +
  'Action items: Ankit drafts the release notes, Meera checks the vendor list, and everyone reviews the dashboard before Monday.')
$s.Dispose()
Write-Host "WROTE $Out"
