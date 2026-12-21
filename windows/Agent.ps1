# Run by the scheduled task. Use -Once to check a dry-run setup interactively.
param([switch]$Once)
$ErrorActionPreference = 'Stop'
$settings = Get-Content -LiteralPath (Join-Path $PSScriptRoot 'settings.json') -Raw -Encoding UTF8 | ConvertFrom-Json
$headers = @{ Authorization = "Bearer $($settings.Token)" }
$statePath = Join-Path $settings.StateDirectory 'state.json'
$shutdownSent = $false

function Write-UpsState($State) {
    $State | Add-Member -NotePropertyName updated_at -NotePropertyValue ([DateTime]::UtcNow.ToString('o')) -Force
    $temp = Join-Path $settings.StateDirectory ([IO.Path]::GetRandomFileName())
    try {
        [IO.File]::WriteAllText($temp, ($State | ConvertTo-Json -Compress))
        if ([IO.File]::Exists($statePath)) {
            [IO.File]::Replace($temp, $statePath, "$temp.old")
            [IO.File]::Delete("$temp.old")
        } else {
            [IO.File]::Move($temp, $statePath)
        }
    } finally {
        if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) }
    }
}

do {
    try {
        $state = Invoke-RestMethod -Uri $settings.Endpoint -Headers $headers -Method Get -TimeoutSec 5 -MaximumRedirection 0 -UseBasicParsing
        if ($state.power -isnot [string] -or $state.action -isnot [string] -or
            $state.power -notin @('online','on_battery','low_battery','forced_shutdown','unknown')) {
            throw 'Invalid power state'
        }
    } catch {
        $state = [pscustomobject]@{ power = 'unknown'; action = 'idle' }
    }
    try { Write-UpsState $state } catch { Write-Warning 'Could not write state.json' }
    if ($state.power -eq 'online') { $shutdownSent = $false }
    if (-not $shutdownSent -and $state.action -eq 'shutdown' -and
        $state.power -in @('on_battery','low_battery','forced_shutdown')) {
        & "$env:SystemRoot\System32\shutdown.exe" /s /t 0
        $shutdownSent = ($LASTEXITCODE -eq 0)
    }
    if (-not $Once) { Start-Sleep -Seconds 5 }
} while (-not $Once)
