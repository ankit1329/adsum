# Writes 4 "other people talking" tracks (16 kHz mono WAV) with the installed Windows voices, varying voice, rate and pitch.
# Used by make-noisy.mjs as office babble. Run with Windows PowerShell 5.1 (System.Speech is not in PowerShell 7).
param([string]$OutDir = (Join-Path $PSScriptRoot '..\..\.models\noise'))
Add-Type -AssemblyName System.Speech
New-Item -ItemType Directory -Force $OutDir | Out-Null
$OutDir = (Resolve-Path $OutDir).Path
$voices = @($s0 = New-Object System.Speech.Synthesis.SpeechSynthesizer; $s0.GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object { $_.VoiceInfo.Name })
$s0.Dispose()
$texts = @(
  'Did you see the email from facilities about the air conditioning being serviced on Friday afternoon? They said the third floor might be warm and we should book the meeting rooms early. I already moved my one on one with Sandeep to the cafeteria because the projector in room four keeps flickering. Also the printer on our side is out of toner again, so please send things to the one near the lifts. By the way the lunch order closes at eleven thirty, and Neha is collecting the money for the farewell cake.',
  'So the customer called again about the shipment that never arrived, and I told them the carrier has flagged it as delayed at the border. They want a refund or a replacement by next week, and honestly I think we should just send a replacement and sort the paperwork afterwards. Can someone check the warehouse system for the tracking number? I pasted it in the ticket but the link seems broken. Meanwhile finance is asking why the credit note is still pending from the last quarter.',
  'I think the deployment slipped because the staging database was out of sync with the schema changes, and nobody noticed until the smoke tests failed on Tuesday night. We rolled back, fixed the migration order, and now the pipeline is green again. Next sprint we need to add a check for that, plus update the runbook so the on call person knows which dashboard to open first. Oh, and the certificate for the internal tools expires in two weeks, so somebody please put a reminder in the calendar.',
  'Okay everyone, quick update from my side. The hiring panel finished three interviews yesterday and the feedback is mostly positive, although the second candidate struggled with the system design question. We have two more slots tomorrow morning. Separately, the offsite budget got approved, so we are looking at Pune or Goa in March, and I need a headcount by Wednesday. If you have dietary requirements or travel constraints, reply on the thread so travel desk can plan accordingly.'
)
# voice index, rate, pitch (SSML prosody)
$plan = @(@(0, 2, 'high'), @(1, -1, 'medium'), @(0, -2, 'low'), @(1, 3, 'x-low'))
for ($i = 0; $i -lt 4; $i++) {
  $p = $plan[$i]
  $voice = $voices[$p[0] % $voices.Count]
  $s = New-Object System.Speech.Synthesis.SpeechSynthesizer
  $s.SelectVoice($voice)
  $fmt = New-Object System.Speech.AudioFormat.SpeechAudioFormatInfo 16000, ([System.Speech.AudioFormat.AudioBitsPerSample]::Sixteen), ([System.Speech.AudioFormat.AudioChannel]::Mono)
  $f = Join-Path $OutDir ("babble-{0}.wav" -f ($i + 1))
  $s.SetOutputToWaveFile($f, $fmt)
  $ssml = "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='en-US'><prosody pitch='$($p[2])' rate='$($p[1])'>$($texts[$i])</prosody></speak>"
  $s.SpeakSsml($ssml)
  $s.Dispose()
  Write-Host "WROTE $f ($voice)"
}
