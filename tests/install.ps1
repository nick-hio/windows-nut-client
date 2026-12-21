# Run only on a disposable Windows CI runner.
#Requires -RunAsAdministrator
$ErrorActionPreference = 'Stop'
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'CI only' }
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
    if (!$status.dry_run -or $status.machines) { throw 'Unsafe defaults' }
    if ((Invoke-WebRequest $base -UseBasicParsing).Content -notmatch 'Windows NUT Client') { throw 'Missing dashboard' }
} finally {
    Stop-ScheduledTask -TaskName WindowsNUTMonitor
    Unregister-ScheduledTask -TaskName WindowsNUTMonitor -Confirm:$false
}
