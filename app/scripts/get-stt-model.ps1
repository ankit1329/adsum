# Downloads a sherpa-onnx speech-to-text model into Adsum's model folder and removes the archive.
param([string]$Name = 'sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8')
$ErrorActionPreference = 'Stop'
$models = Join-Path $env:LOCALAPPDATA 'com.adsum.app\models'
New-Item -ItemType Directory -Force $models | Out-Null
$archive = Join-Path $models "$Name.tar.bz2"
$url = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/$Name.tar.bz2"
Write-Host "Downloading $url"
curl.exe -L --fail -o $archive $url
Write-Host 'Extracting...'
tar -xjf $archive -C $models
Remove-Item $archive
Get-ChildItem (Join-Path $models $Name) | Select-Object Name, @{n='MB';e={[math]::Round($_.Length/1MB,1)}} | Format-Table -AutoSize
Write-Host 'DONE'
