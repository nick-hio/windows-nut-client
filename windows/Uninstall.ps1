#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'
$task = Get-ScheduledTask -TaskName 'WindowsNUTClient' -TaskPath '\'
$agent = Join-Path $PSScriptRoot 'Agent.ps1'
if (!$task.Actions[0].Arguments.EndsWith('"' + $agent + '"', [StringComparison]::OrdinalIgnoreCase)) {
    throw 'Run the uninstall script from the installed directory.'
}
$task | Stop-ScheduledTask
$task | Unregister-ScheduledTask -Confirm:$false
Remove-Item -LiteralPath (Join-Path $PSScriptRoot 'settings.json'), $agent
Write-Host 'Task and credentials removed. Remove the remaining script and state files when no longer needed.'
