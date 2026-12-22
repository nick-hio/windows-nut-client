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
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\InstallMonitor.ps1 -Port $port
if ($LASTEXITCODE) { throw "Boot installer failed with exit code $LASTEXITCODE" }
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
try {
    $task = Get-ScheduledTask -TaskName WindowsNUTMonitor
    if ($task.Settings.StopIfGoingOnBatteries -or $task.Settings.DisallowStartIfOnBatteries) { throw 'Battery restriction' }
    if ($task.Principal.UserId -notin @('SYSTEM', 'NT AUTHORITY\SYSTEM', 'S-1-5-18')) { throw 'Wrong task account' }
    if ($task.Triggers.CimClass.CimClassName -notcontains 'MSFT_TaskBootTrigger') { throw 'Missing startup trigger' }
    if ([Xml.XmlConvert]::ToTimeSpan($task.Settings.ExecutionTimeLimit) -ne [TimeSpan]::Zero) { throw 'Task time limit' }
    $tokenFile = Join-Path $dir '.env'
    for ($i=0; $i -lt 30 -and !(Test-Path $tokenFile); $i++) { Start-Sleep 1 }
    foreach ($path in $dir,$tokenFile,(Join-Path $dir 'windows-nut-client.exe')) {
        $acl = Get-Acl -LiteralPath $path
        if ($path -eq $dir -and !$acl.AreAccessRulesProtected) { throw 'Inherited installation ACL' }
        foreach ($entry in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            if ($entry.AccessControlType -eq 'Allow' -and $entry.IdentityReference.Value -notin @('S-1-5-18','S-1-5-32-544')) {
                throw "Unexpected access to $path"
            }
        }
    }
    $admin = (Get-Content -LiteralPath $tokenFile -Raw).Trim().Split('=')[1]
    if ($admin.Length -ne 64) { throw 'Missing generated token' }
    $base = "http://127.0.0.1:$port"
    $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    $prefs = Invoke-RestMethod "$base/api/config" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    if ($prefs.desktop) { throw 'Unexpected interactive controller for SYSTEM task' }
    if (!$status.dry_run -or $status.machines) { throw 'Unsafe defaults' }
    if ((Invoke-WebRequest $base -UseBasicParsing).Content -notmatch 'Windows NUT Client') { throw 'Missing dashboard' }
} finally {
    Stop-ScheduledTask -TaskName WindowsNUTMonitor
    Unregister-ScheduledTask -TaskName WindowsNUTMonitor -Confirm:$false
}
