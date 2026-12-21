# Only the temporary test copy can receive synthetic shutdown requests.
param([string]$Directory, [string]$Endpoint, [string]$Token)
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Path $Directory | Out-Null
$source = Get-Content -LiteralPath "$PSScriptRoot/../windows/Agent.ps1" -Raw
$target = '"$env:SystemRoot\System32\shutdown.exe"'
if (!$source.Contains($target)) { throw 'Cannot intercept shutdown command' }
$copy = $source.Replace($target, '"$PSScriptRoot/record.ps1"')
# Keep simulated outages short. Only the temporary copy polls once per second.
$copy = $copy.Replace('Start-Sleep -Seconds 5', 'Start-Sleep -Seconds 1')
if ($copy -match 'shutdown\.exe') { throw 'Unexpected shutdown command' }
$copy | Set-Content -LiteralPath "$Directory/Agent.ps1" -Encoding UTF8
@'
Add-Content -LiteralPath "$PSScriptRoot/requests.txt" -Value ($args -join ' ')
exit 0
'@ | Set-Content -LiteralPath "$Directory/record.ps1" -Encoding UTF8
@{ Endpoint=$Endpoint; StateDirectory=$Directory; Token=$Token } |
    ConvertTo-Json | Set-Content -LiteralPath "$Directory/settings.json" -Encoding UTF8
