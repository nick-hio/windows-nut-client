# Run only on a disposable Windows CI runner.
#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'CI only' }
$root = Join-Path $env:ProgramData ([Guid]::NewGuid().ToString())
$install = Join-Path $root 'Custom Agent'
$state = Join-Path $root 'Custom State'
New-Item -ItemType Directory -Path $root | Out-Null
$token = ConvertTo-SecureString ([Guid]::NewGuid().ToString('N')) -AsPlainText -Force
# Only the install preflight is stubbed. The new task must record a connection failure.
function Invoke-RestMethod { return @{power='unknown';action='idle'} }
try {
    & .\windows\Install.ps1 -InstallDirectory $install -StateDirectory $root -Token $token
    throw 'Existing directory accepted'
} catch {
    if ($_.Exception.Message -notlike '*Already exists*') { throw }
}
if ((Test-Path $install) -or !(Test-Path $root)) { throw 'Incorrect rollback' }
& .\windows\Install.ps1 -InstallDirectory $install -StateDirectory $state -Token $token -Server 'http://127.0.0.1:1'
try {
    $file = Join-Path $state 'state.json'
    for ($i=0; $i -lt 30 -and !(Test-Path $file); $i++) { Start-Sleep 1 }
    if ((Get-Content $file -Raw | ConvertFrom-Json).power -ne 'unknown') { throw 'Missing offline state' }
    if (!(Get-Acl (Join-Path $install 'settings.json')).Access) { throw 'No ACL' }
    $task = Get-ScheduledTask -TaskName WindowsNUTClient
    if ($task.Settings.StopIfGoingOnBatteries -or $task.Settings.DisallowStartIfOnBatteries) { throw 'Battery restriction' }
} finally {
    & (Join-Path $install 'Uninstall.ps1')
}
if (Test-Path (Join-Path $install 'settings.json')) { throw 'Credentials remain' }
if (Get-ScheduledTask -TaskName WindowsNUTClient -ErrorAction SilentlyContinue) { throw 'Task remains' }
