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

# Exercise the real monitor as SYSTEM, with only the sample dry-run settings.
Remove-Item Function:\Invoke-RestMethod
$probe = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
$probe.Start()
$port = $probe.LocalEndpoint.Port
try {
    & .\windows\InstallMonitor.ps1 -Port $port
    throw 'Busy installation port accepted'
} catch {
    if ($_.Exception.Message -notlike '*Select another -Port*') { throw }
} finally {
    $probe.Stop()
}
& .\windows\InstallMonitor.ps1 -Port $port
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
try {
    $task = Get-ScheduledTask -TaskName WindowsNUTMonitor
    if ($task.Settings.StopIfGoingOnBatteries -or $task.Settings.DisallowStartIfOnBatteries) { throw 'Battery restriction' }
    $tokenFile = Join-Path $dir '.env'
    for ($i=0; $i -lt 30 -and !(Test-Path $tokenFile); $i++) { Start-Sleep 1 }
    $admin = (Get-Content -LiteralPath $tokenFile -Raw).Trim().Split('=')[1]
    if ($admin.Length -ne 64) { throw 'Missing generated token' }
    $base = "http://127.0.0.1:$port"
    $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    if (!$status.machines.desktop.dry_run -or $status.machines.desktop.method -ne 'local') { throw 'Unsafe defaults' }
    if ((Invoke-WebRequest $base -UseBasicParsing).Content -notmatch 'Windows NUT Client') { throw 'Missing dashboard' }
} finally {
    Stop-ScheduledTask -TaskName WindowsNUTMonitor
    Unregister-ScheduledTask -TaskName WindowsNUTMonitor -Confirm:$false
}
