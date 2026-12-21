#Requires -RunAsAdministrator
[CmdletBinding()]
param([string]$Binary = "$PSScriptRoot\..\target\release\windows-nut-client.exe")
$ErrorActionPreference = 'Stop'
$name = 'WindowsNUTMonitor'
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
$exe = Join-Path $dir 'windows-nut-client.exe'
if (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue) { throw "$name already exists" }
if (!(Test-Path -LiteralPath $Binary -PathType Leaf)) { throw "Missing executable: $Binary" }

# Use a fresh folder under Program Files. Protect it before the first token is written.
New-Item -ItemType Directory -Path $dir | Out-Null
$task = $null
try {
    & "$env:SystemRoot\System32\icacls.exe" $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F'
    if ($LASTEXITCODE) { throw 'Cannot protect monitor directory' }
    Copy-Item -LiteralPath $Binary -Destination $exe
    $action = New-ScheduledTaskAction -Execute $exe -WorkingDirectory $dir
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 255 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
    $task = Register-ScheduledTask -TaskName $name -User SYSTEM -RunLevel Highest -Action $action -Trigger (New-ScheduledTaskTrigger -AtStartup) -Settings $settings
    Start-ScheduledTask -TaskName $name
    Write-Host "Started $name. Check http://127.0.0.1:8080/ and read the admin token from $dir\.env as administrator."
} catch {
    if ($task) {
        $task | Stop-ScheduledTask -ErrorAction Continue
        $task | Unregister-ScheduledTask -Confirm:$false -ErrorAction Continue
    }
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction Continue
    throw
}
