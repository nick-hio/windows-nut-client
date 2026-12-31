# Run only on a disposable Windows CI runner.
#Requires -RunAsAdministrator
param([string]$Published)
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
if ((Get-Service WindowsNUTMonitor -ErrorAction SilentlyContinue) -or (Test-Path "$env:ProgramFiles/WindowsNUTClient")) {
    throw 'Failed manual port check left a partial installation'
}
# Exercise the same handoff as the desktop without a UAC or dialog prompt.
$binary = (Resolve-Path '.\target\release\wnc.exe').Path
$config = Join-Path $env:RUNNER_TEMP 'desktop settings.yaml'
$seed = [guid]::NewGuid().ToString('N')
# A fresh manual install can seed from the source folder without retaining
# the plaintext .env or changing credentials on a later invocation.
$seedDir = Join-Path $env:RUNNER_TEMP ([guid]::NewGuid().ToString('N'))
$sourceDir = Join-Path $seedDir 'source'
$null = New-Item -ItemType Directory -Path $sourceDir -Force
try {
    Copy-Item -LiteralPath $binary -Destination "$seedDir/wnc.exe"
    "WNC_ADMIN_TOKEN=$seed" | Set-Content "$sourceDir/.env" -Encoding ascii
    & "$seedDir/wnc.exe" --seed-service $sourceDir
    if ($LASTEXITCODE -or (Test-Path "$seedDir/.env") -or !(Test-Path "$seedDir/config.yaml")) { throw 'Service seeding failed' }
    if ((Get-Content "$seedDir/config.yaml") -notcontains 'history_days: 90') { throw 'Unexpected service history limit' }
    $initial = (Get-FileHash "$seedDir/config.yaml.auth.sqlite3").Hash
    'WNC_ADMIN_TOKEN=later' | Set-Content "$sourceDir/.env" -Encoding ascii
    & "$seedDir/wnc.exe" --seed-service $sourceDir
    if ($LASTEXITCODE -or (Get-FileHash "$seedDir/config.yaml.auth.sqlite3").Hash -ne $initial) { throw 'Service password changed' }
} finally {
    Remove-Item -LiteralPath $seedDir -Recurse -Force
}
# Keep a process handle so Windows PowerShell 5.1 can read the exit code
# even after a fast preflight failure.
function Start-WncProcess([string]$Arguments) {
    $start = [Diagnostics.ProcessStartInfo]::new($binary, $Arguments)
    $start.UseShellExecute = $false
    [Diagnostics.Process]::Start($start)
}
$eventName = 'Global\WNC-Ready-' + [guid]::NewGuid().ToString('N')
$event = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::AutoReset, $eventName)
$desktop = $null
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
try {
    @('nut: {host: 127.0.0.1, port: 1, ups: migrated}', 'shutdown: {dry_run: true}') | Set-Content -LiteralPath $config -Encoding ascii
    $env:WNC_ADMIN_TOKEN = $seed
    $desktop = Start-Process $binary -ArgumentList ('--no-window --config "{0}" --port {1}' -f $config,$port) -PassThru -NoNewWindow
    Remove-Item Env:WNC_ADMIN_TOKEN
    for ($i=0; $i -lt 100 -and !(Test-Path "$config.auth.sqlite3"); $i++) { Start-Sleep -Milliseconds 100 }
    # The SYSTEM service must read an encrypted login saved by the desktop.
    $base = "http://127.0.0.1:$port"
    $login = @{password=$seed} | ConvertTo-Json
    for ($i=0; $i -lt 20; $i++) {
        try {
            $session = Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body $login -UseBasicParsing
            break
        } catch { if ($i -eq 19) { throw }; Start-Sleep -Milliseconds 250 }
    }
    $headers = @{Authorization="Bearer $($session.token)"}
    $doc = Invoke-RestMethod "$base/api/config" -Headers $headers -UseBasicParsing
    $doc.config.nut.authenticate = $true
    $doc.config.nut | Add-Member -NotePropertyName username -NotePropertyValue monitor
    $body = @{revision=$doc.revision; config=$doc.config; passwords=@{'0'='fixture'}} | ConvertTo-Json -Depth 10
    $null = Invoke-RestMethod "$base/api/config" -Headers $headers -Method Put -ContentType application/json -Body $body -UseBasicParsing
    $hash = (Get-FileHash -LiteralPath $config).Hash
    $arguments = '--install-service {0} --config "{1}" --port {2} --ready-event {3} --no-window --config-hash {4}' -f $desktop.Id,$config,$port,$eventName,$hash
    Add-Content -LiteralPath $config -Value '# changed after approval' -Encoding ascii
    $rejected = Start-WncProcess $arguments
    if (!$rejected.WaitForExit(60000) -or $rejected.ExitCode -ne 1) { throw "Unexpected preflight result $($rejected.ExitCode)" }
    if ($event.WaitOne(0) -or $desktop.HasExited) { throw 'Rejected configuration interrupted the desktop' }
    # Match the hash but supply invalid YAML. The actual SYSTEM service must
    # reject the snapshot before the installer can request desktop approval.
    $original = [IO.File]::ReadAllBytes($config)
    Add-Content -LiteralPath $config -Value 'invalid: [' -Encoding ascii
    $rejected = Start-WncProcess ($arguments.Replace($hash, (Get-FileHash -LiteralPath $config).Hash))
    if (!$rejected.WaitForExit(60000) -or $rejected.ExitCode -ne 1) { throw 'Service accepted invalid settings' }
    if ($event.WaitOne(0) -or $desktop.HasExited -or (Get-Service WindowsNUTMonitor -ErrorAction SilentlyContinue)) { throw 'Failed SYSTEM validation left an incomplete handoff' }
    [IO.File]::WriteAllBytes($config, $original)
    $arguments = $arguments.Replace($hash, (Get-FileHash -LiteralPath $config).Hash)
    $installer = Start-WncProcess $arguments
    if (!$event.WaitOne(60000)) { throw 'Service installer did not request desktop exit' }
    # Restore the signal consumed by the test to simulate an unapproved exit.
    [void]$event.Set()
    $standby = Get-CimInstance Win32_Service -Filter "Name='WindowsNUTMonitor'"
    if ($standby.StartMode -ne 'Manual' -or $standby.State -ne 'Running') { throw 'Expected a manual service waiting for approval' }
    if (Test-Path "$env:ProgramFiles/WindowsNUTClient/config.yaml.lock") { throw 'Service entered monitor before approval' }
    $desktop.Kill()
    $desktop.WaitForExit()
    if (!$installer.WaitForExit(60000) -or $installer.ExitCode -ne 1) { throw 'Desktop crash accepted as approval' }
    if ($event.WaitOne(0)) { throw 'Installer left a live approval request' }
    $oldId = $desktop.Id
    $desktop = Start-Process $binary -ArgumentList ('--no-window --config "{0}" --port {1}' -f $config,$port) -PassThru -NoNewWindow
    $arguments = $arguments.Replace("--install-service $oldId ", "--install-service $($desktop.Id) ")
    $arguments = $arguments.Replace("--port $port ", "--preferred-port $port ")
    # Let desktop migration finish first so the installer must encrypt the fixture.
    for ($i=0; $i -lt 20; $i++) {
        try {
            $null = Invoke-RestMethod "$base/api/login" -UseBasicParsing -TimeoutSec 2
            break
        } catch { if ($i -eq 19 -or $desktop.HasExited) { throw }; Start-Sleep -Milliseconds 250 }
    }
    $sourceEnv = Join-Path (Split-Path -Parent $binary) '.env'
    if (Test-Path $sourceEnv) { throw 'Unexpected test environment file' }
    $shared = [guid]::NewGuid().ToString('N')
    "NUT_PASSWORD=$shared" | Set-Content -LiteralPath $sourceEnv -Encoding ascii
    $installer = Start-WncProcess $arguments
    # The controller approves by consuming the request before exiting.
    if (!$event.WaitOne(60000)) { throw 'Installer did not retry the handoff' }
    # Check the installer output before the activated service can migrate it.
    $imported = [IO.File]::ReadAllText("$dir/.env")
    if ($imported.Contains($shared) -or $imported -notmatch 'NUT_PASSWORD_DPAPI=([^\r\n]+)') { throw 'Installer wrote a plaintext password or dropped the login' }
    Add-Type -AssemblyName System.Security
    $bytes = [Security.Cryptography.ProtectedData]::Unprotect([Convert]::FromBase64String($Matches[1]), $null, 'LocalMachine')
    if ([Text.Encoding]::UTF8.GetString($bytes) -ne $shared) { throw 'Wrong imported password' }
    foreach ($file in $config,"$config.auth.sqlite3","$config.nut-credentials") {
        try {
            [IO.File]::OpenWrite($file).Dispose()
            throw 'Settings still writable during handoff'
        } catch [IO.IOException] {}
    }
    $desktop.Kill()
    $desktop.WaitForExit()
    if (!$installer.WaitForExit(60000) -or $installer.ExitCode -ne 0) { throw 'Service handoff failed' }
} finally {
    if ($shared) { Remove-Item -LiteralPath $sourceEnv -ErrorAction SilentlyContinue }
    $event.Dispose()
    if ($desktop -and !$desktop.HasExited) { $desktop.Kill(); $desktop.WaitForExit() }
}
try {
    $service = Get-CimInstance Win32_Service -Filter "Name='WindowsNUTMonitor'"
    if ($service.State -ne 'Running' -or $service.StartMode -ne 'Auto' -or $service.StartName -ne 'LocalSystem') { throw 'Unexpected service state' }
    if ($service.PathName -match '--port' -or (Get-Content -LiteralPath "$dir/.env") -notcontains "WNC_PORT=$port") { throw 'Port preference was lost or pinned' }
    $duplicate = Start-WncProcess ('--no-window --config "{0}" --port 0' -f $config)
    if (!$duplicate.WaitForExit(5000)) { $duplicate.Kill(); throw 'Desktop started alongside the service' }
    if ($duplicate.ExitCode -ne 1) { throw 'Desktop did not reject a second monitor' }
    & $binary --check --config $config
    if ($LASTEXITCODE) { throw 'Service blocked offline validation' }
    $key = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\WindowsNUTMonitor'
    if (!$key.FailureActionsOnNonCrashFailures) { throw 'No startup failure recovery' }
    # A busy preferred port should fall back for this launch only.
    Stop-Service WindowsNUTMonitor
    $busy = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $port)
    try {
        $busy.Start()
        Start-Service WindowsNUTMonitor
        $instance = Get-CimInstance Win32_Service -Filter "Name='WindowsNUTMonitor'"
        for ($i=0; $i -lt 20; $i++) {
            $fallback = Get-NetTCPConnection -OwningProcess $instance.ProcessId -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
            if ($fallback) { break }
            Start-Sleep -Milliseconds 500
        }
        if (!$fallback -or $fallback.LocalPort -eq $port) { throw 'Service did not select a free port' }
    } finally { $busy.Stop() }
    Restart-Service WindowsNUTMonitor
    $tokenFile = Join-Path $dir 'config.yaml.auth.sqlite3'
    for ($i=0; $i -lt 30 -and !(Test-Path $tokenFile); $i++) { Start-Sleep 1 }
    foreach ($path in $dir,$tokenFile,(Join-Path $dir 'config.yaml.nut-credentials'),(Join-Path $dir 'wnc.exe')) {
        $acl = Get-Acl -LiteralPath $path
        if ($path -eq $dir -and !$acl.AreAccessRulesProtected) { throw 'Inherited installation ACL' }
        foreach ($entry in $acl.GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier])) {
            if ($entry.AccessControlType -eq 'Allow' -and $entry.IdentityReference.Value -notin @('S-1-5-18','S-1-5-32-544')) {
                throw "Unexpected access to $path"
            }
        }
    }
    $base = "http://127.0.0.1:$port"
    Start-Sleep 2
    function New-Session {
        (Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body (@{password=$seed} | ConvertTo-Json) -UseBasicParsing).token
    }
    $admin = New-Session
    $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    $prefs = Invoke-RestMethod "$base/api/config" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
    if ($prefs.desktop -or $prefs.config.nut.ups -ne 'migrated') { throw 'Unexpected controller or lost settings' }
    if (!$prefs.config.nut.credential -or $prefs.missing_credentials.Count) { throw 'Service lost the encrypted UPS password' }
    if ($prefs.config.history_days -ne 0) { throw 'Migration changed unlimited history' }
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
    $builtVersion = $status.updates.current
    $cases = 'normal','missing-marker','locked-rollback','exit','hung','pending','stopping'
    if ($Published) { $cases += 'published-normal','published-missing-marker' }
    foreach ($case in $cases) {
        $scenario = $case -replace '^published-',''
        Stop-Service WindowsNUTMonitor
        $previous = Join-Path $dir 'wnc.previous.exe'
        $exe = Join-Path $dir 'wnc.exe'
        $source = if ($case -like 'published-*') { $Published } else { $exe }
        Copy-Item -LiteralPath $source -Destination $previous -Force
        $staged = Join-Path $dir 'staged.exe'
        if ($scenario -eq 'stopping') {
            Remove-Item (Join-Path $dir 'stay-pending')
            New-Item (Join-Path $dir 'hang-on-stop') -ItemType File | Out-Null
        }
        if ($scenario -eq 'pending') { New-Item (Join-Path $dir 'stay-pending') -ItemType File | Out-Null }
        if ($scenario -in 'hung','pending','stopping') { Copy-Item -LiteralPath $hung -Destination $staged }
        elseif ($scenario -eq 'exit') { Copy-Item -LiteralPath "$env:SystemRoot\System32\whoami.exe" -Destination $staged }
        else { Copy-Item -LiteralPath $binary -Destination $staged }
        $marker = Join-Path $dir 'config.yaml.update'
        $gapStart = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()
        # A real WNC service that cannot account for the gap must reject
        # startup. The helper supplies a fresh marker when it restores WNC.
        $blocked = $scenario -eq 'locked-rollback'
        # Only a blocked rollback leaves the candidate running. Use its
        # embedded version so recovery also survives an ordinary SCM start.
        $env:WNC_CANDIDATE_VERSION = if ($blocked) { $builtVersion } else { '0.9999.1' }
        $priorLines = @(Get-Content -LiteralPath "$dir/monitor.log").Count
        if (!$blocked -and $scenario -ne 'missing-marker') { [IO.File]::WriteAllText($marker, [string]$gapStart) }
        # Deny rename while still allowing Windows to execute the helper.
        $lock = if ($blocked) { [IO.File]::OpenRead($previous) }
        try {
            $helper = Start-Process $previous -ArgumentList ('--finish-update "{0}" --service' -f $staged) -PassThru
            if (!$helper.WaitForExit(120000) -or ([bool]$helper.ExitCode -ne $blocked)) { throw "Unexpected service helper result ($case)" }
        } finally {
            if ($lock) { $lock.Dispose() }
        }
        if ((Test-Path "$dir/config.yaml.rollback") -ne ($scenario -ne 'normal')) { throw "Wrong service rollback decision ($scenario)" }
        for ($i=0; $i -lt 100 -and (Test-Path $marker); $i++) { Start-Sleep -Milliseconds 100 }
        if ((Test-Path $marker) -or (Get-Service WindowsNUTMonitor).Status -ne 'Running') { throw 'Service failed to resume' }
        $admin = New-Session
        $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
        if (!$status.dry_run) { throw 'Update changed shutdown policy' }
        if ([bool]$status.updates.install_paused -ne $blocked) { throw "Unexpected update permissions ($case)" }
        if ($blocked -or $scenario -eq 'missing-marker') {
            $lines = Get-Content -LiteralPath "$dir/monitor.log" | Select-Object -Skip $priorLines
            if (!($lines -match 'Update startup rejected: Missing update gap')) { throw "Missing rejection reason ($case)" }
            if (!($status.history.update -ge $gapStart)) { throw 'Missing rollback gap' }
        } elseif ($status.history.update -notcontains $gapStart) { throw 'Update gap timestamp lost' }
        if ($blocked) {
            Restart-Service WindowsNUTMonitor
            for ($i=0; $i -lt 50; $i++) {
                try { $admin = New-Session; break } catch { Start-Sleep -Milliseconds 200 }
            }
            if ($i -eq 50) { throw 'Cannot sign in after restarting the blocked service' }
            $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $admin"} -UseBasicParsing
            if (!$status.updates.install_paused -or !$status.updates.can_resume) {
                throw 'Service restart lost the rollback decision'
            }
        }
    }
} finally {
    Stop-Service WindowsNUTMonitor
    sc.exe delete WindowsNUTMonitor
}
