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
    $service = Get-CimInstance Win32_Service -Filter "Name='WindowsNUTMonitor'"
    if ($service.State -ne 'Running' -or $service.StartMode -ne 'Auto' -or $service.StartName -ne 'LocalSystem') { throw 'Unexpected service state' }
    $key = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\WindowsNUTMonitor'
    if (!$key.FailureActionsOnNonCrashFailures) { throw 'No startup failure recovery' }
    Restart-Service WindowsNUTMonitor
    $tokenFile = Join-Path $dir '.env'
    for ($i=0; $i -lt 30 -and !(Test-Path $tokenFile); $i++) { Start-Sleep 1 }
    foreach ($path in $dir,$tokenFile,(Join-Path $dir 'wnc.exe')) {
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
    Start-Sleep 2
    $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    $prefs = Invoke-RestMethod "$base/api/config" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    if ($prefs.desktop) { throw 'Unexpected interactive controller for SYSTEM task' }
    if (!$status.dry_run -or $status.machines) { throw 'Unsafe defaults' }
    if ((Invoke-WebRequest $base -UseBasicParsing).Content -notmatch 'Windows NUT Client') { throw 'Missing dashboard' }
    # This candidate registers with SCM but never acknowledges the first
    # poll. It declines STOP so the helper must recover the verified process.
    $hung = Join-Path $dir 'unresponsive.exe'
    Add-Type -TypeDefinition @'
using System.ServiceProcess;
public class Unresponsive : ServiceBase {
    public Unresponsive() {
        ServiceName = "WindowsNUTMonitor";
        CanStop = System.IO.File.Exists(System.IO.Path.Combine(System.AppDomain.CurrentDomain.BaseDirectory, "hang-on-stop"));
        AutoLog = false;
    }
    protected override void OnStop() {
        RequestAdditionalTime(100000);
        System.Threading.Thread.Sleep(100000);
    }
    protected override void OnStart(string[] args) {
        if (System.IO.File.Exists(System.IO.Path.Combine(System.AppDomain.CurrentDomain.BaseDirectory, "stay-pending"))) {
            RequestAdditionalTime(100000);
            System.Threading.Thread.Sleep(100000);
        }
    }
    public static void Main() { ServiceBase.Run(new Unresponsive()); }
}
'@ -ReferencedAssemblies 'System.ServiceProcess.dll','System.dll' -OutputAssembly $hung -OutputType ConsoleApplication
    foreach ($scenario in 'normal','exit','hung','pending','stopping') {
        Stop-Service WindowsNUTMonitor
        $previous = Join-Path $dir 'wnc.previous.exe'
        $exe = Join-Path $dir 'wnc.exe'
        Copy-Item -LiteralPath $exe -Destination $previous -Force
        $staged = Join-Path $dir 'staged.exe'
        if ($scenario -eq 'stopping') {
            Remove-Item (Join-Path $dir 'stay-pending')
            New-Item (Join-Path $dir 'hang-on-stop') -ItemType File | Out-Null
        }
        if ($scenario -eq 'pending') { New-Item (Join-Path $dir 'stay-pending') -ItemType File | Out-Null }
        if ($scenario -in 'hung','pending','stopping') { Copy-Item -LiteralPath $hung -Destination $staged }
        elseif ($scenario -eq 'exit') { Copy-Item -LiteralPath "$env:SystemRoot\System32\whoami.exe" -Destination $staged }
        else { Copy-Item -LiteralPath $exe -Destination $staged }
        $marker = Join-Path $dir 'config.yaml.update'
        $gapStart = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        [IO.File]::WriteAllText($marker, [string]$gapStart)
        $helper = Start-Process $previous -ArgumentList ('--finish-update "{0}" --service' -f $staged) -PassThru
        if (!$helper.WaitForExit(120000) -or $helper.ExitCode) { throw "Service update helper failed ($scenario)" }
        for ($i=0; $i -lt 100 -and (Test-Path $marker); $i++) { Start-Sleep -Milliseconds 100 }
        if ((Test-Path $marker) -or (Get-Service WindowsNUTMonitor).Status -ne 'Running') { throw 'Service failed to resume' }
        $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
        if (!$status.dry_run) { throw 'Update changed shutdown policy' }
        if ($status.history.update -notcontains $gapStart) { throw 'Update gap timestamp lost' }
    }
} finally {
    Stop-Service WindowsNUTMonitor
    sc.exe delete WindowsNUTMonitor
}
