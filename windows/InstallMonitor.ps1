#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [string]$Binary,
    [ValidateRange(0, 65535)][int]$Port = 8080,
    [ValidateRange(0, 65535)][int]$PreferredPort,
    [string]$FromConfig,
    [string]$ConfigHash,
    [int]$DesktopProcess,
    [string]$ReadyEvent,
    [switch]$ShowResult
)
$ErrorActionPreference = 'Stop'
trap {
    if ($ShowResult) {
        Add-Type -AssemblyName System.Windows.Forms
        $advice = if ($started) {
            'The service is still installed. Check WindowsNUTMonitor and monitor.log before retrying.'
        } elseif ($desktop -and $desktop.HasExited) {
            'Desktop monitoring has stopped. Verify the service was removed, then reopen WNC.'
        } else {
            'Check that desktop monitoring is running.'
        }
        [void][Windows.Forms.MessageBox]::Show("Installation failed. $advice`n`n$($_.Exception.Message)", 'Windows NUT Client')
    }
    break
}
if (!$Binary) { $Binary = Join-Path $PSScriptRoot '..\wnc.exe'; if (!(Test-Path -LiteralPath $Binary)) { $Binary = Join-Path $PSScriptRoot '..\target\release\wnc.exe' } }
$name = 'WindowsNUTMonitor'
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
$exe = Join-Path $dir 'wnc.exe'
if ((Get-Service -Name $name -ErrorAction SilentlyContinue) -or (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue)) { throw "$name already exists" }
if (!(Test-Path -LiteralPath $Binary -PathType Leaf)) { throw "Missing executable: $Binary" }

$Binary = (Resolve-Path -LiteralPath $Binary).ProviderPath
if ($FromConfig) { $FromConfig = (Resolve-Path -LiteralPath $FromConfig).ProviderPath }

$fixedPort = $PSBoundParameters.ContainsKey('Port')
$lines = @()
if ($FromConfig) {
    Add-Type -AssemblyName System.Security
    $folders = @((Split-Path -Parent $Binary), (Split-Path -Parent $FromConfig)) | Select-Object -Unique
    $lines = @(foreach ($folder in $folders) {
        $file = Join-Path $folder '.env'
        if (Test-Path -LiteralPath $file) {
            foreach ($line in [IO.File]::ReadAllLines($file)) {
                if ($line -match '^\s*NUT_PASSWORD\s*=(.+)$') {
                    # A manual import can precede the first desktop migration.
                    $bytes = [Text.Encoding]::UTF8.GetBytes($Matches[1])
                    $sealed = [Security.Cryptography.ProtectedData]::Protect($bytes, $null, 'LocalMachine')
                    'NUT_PASSWORD_DPAPI=' + [Convert]::ToBase64String($sealed)
                } elseif ($line -match '^\s*(WNC_HOST|WNC_PORT|NUT_USERNAME|NUT_PASSWORD_DPAPI)\s*=' -or $line -match '^\s*NUT_PASSWORD\s*=$') {
                    $line
                }
            }
        }
    })
    # Desktop passes its original preference, even if it had to fall back.
    # Manual migration uses the source .env unless -Port pins an override.
    if ($ReadyEvent -or $fixedPort) {
        $lines = @($lines | Where-Object { $_ -notmatch '^\s*WNC_PORT\s*=' })
    }
    if ($PSBoundParameters.ContainsKey('PreferredPort')) {
        $lines += "WNC_PORT=$PreferredPort"
    }
}

function Copy-MonitorSettings {
    # Never install desktop hooks as SYSTEM, or carry over the password seed.
    $yaml = Join-Path $dir 'config.yaml'
    Copy-Item -LiteralPath $FromConfig -Destination $yaml -Force
    if ($ReadyEvent -and (Get-FileHash -LiteralPath $yaml -Algorithm SHA256).Hash -ne $ConfigHash) {
        throw 'Settings changed during installation. Verify the configuration and try again.'
    }
    $suffix = if (!$ReadyEvent -and !(Test-Path -LiteralPath "$FromConfig.auth.sqlite3")) { 'password' } else { 'auth.sqlite3' }
    if ($suffix -eq 'auth.sqlite3' -and (Test-Path -LiteralPath "$FromConfig.password")) {
        throw 'Both password files exist. Run WNC --check on the source. If valid, move the duplicate .password file to a private backup. For a conflict, complete password recovery.'
    }
    if (!(Test-Path -LiteralPath "$FromConfig.$suffix" -PathType Leaf)) {
        throw 'Dashboard access has not been initialized. Open the source configuration in the desktop app first, then select Run unattended.'
    }
    if (Test-Path -LiteralPath "$FromConfig.nut-credentials" -PathType Leaf) {
        Copy-Item -LiteralPath "$FromConfig.nut-credentials" -Destination "$yaml.nut-credentials" -Force
    }
    Copy-Item -LiteralPath "$FromConfig.$suffix" -Destination (Join-Path $dir "config.yaml.$suffix") -Force
    [IO.File]::WriteAllLines((Join-Path $dir '.env'), [string[]]@($lines))
}
if ($ReadyEvent) {
    $desktop = Get-Process -Id $DesktopProcess
    if ($desktop.Path -ne $Binary -or !$FromConfig) { throw 'Desktop monitor changed. Try again.' }
    $ready = [Threading.EventWaitHandle]::OpenExisting($ReadyEvent, [Security.AccessControl.EventWaitHandleRights]'Modify, Synchronize')
}
# Use a fresh folder under Program Files. Protect it before writing any monitor files.
New-Item -ItemType Directory -Path $dir | Out-Null
$service = $null
$registered = $false
$started = $false
try {
    & "$env:SystemRoot\System32\icacls.exe" $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F'
    if ($LASTEXITCODE) { throw 'Cannot protect monitor directory' }
    Copy-Item -LiteralPath $Binary -Destination $exe
    if ($ReadyEvent) {
        # Hold the approved files read-only through desktop exit. WNC saves
        # them by atomic replacement, which these handles prevent on Windows.
        $yamlLock = [IO.File]::OpenRead($FromConfig)
        if (!(Test-Path -LiteralPath "$FromConfig.auth.sqlite3" -PathType Leaf)) {
            throw 'Password migration is incomplete. Check folder permissions and restart the desktop monitor before switching.'
        }
        $authLock = [IO.File]::OpenRead("$FromConfig.auth.sqlite3")
        if (Test-Path -LiteralPath "$FromConfig.nut-credentials" -PathType Leaf) {
            $nutLock = [IO.File]::OpenRead("$FromConfig.nut-credentials")
        }
        Copy-MonitorSettings
    } elseif ($FromConfig) {
        # Refuse a manual migration while the desktop still owns this YAML.
        $lock = [IO.File]::Open("$FromConfig.lock", 'OpenOrCreate', 'ReadWrite', 'None')
        try { Copy-MonitorSettings } finally { $lock.Dispose() }
    } else {
        # Seed from the installer environment or the original executable's
        # .env without copying a plaintext password into Program Files.
        & $exe --seed-service (Split-Path -Parent $Binary)
        if ($LASTEXITCODE) { throw 'Cannot initialize dashboard access' }
    }
    if (!$fixedPort) {
        $serviceArgs = '--service'
    } else {
        $serviceArgs = "--service --port $Port"
    }
    # A reboot mid-handoff must never activate the preliminary snapshot.
    New-Service -Name $name -BinaryPathName ('"{0}" {1}' -f $exe,$serviceArgs) -StartupType Manual | Out-Null
    $registered = $true
    # Windows PowerShell 5.1 disposes the controller returned by New-Service.
    $service = [System.ServiceProcess.ServiceController]::new($name)
    # Prove SCM can start the service before requesting desktop exit. On
    # this launch the service waits for activation before it starts polling.
    $kind = if ($ReadyEvent) { 'Desktop-' } else { '' }
    $signal = 'Global\WNC-Ready-Install-' + $kind + [guid]::NewGuid().ToString('N')
    # The first signal confirms preflight under SYSTEM. The second confirms
    # monitoring after activation. Each wait consumes exactly one signal.
    $monitor = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::AutoReset, $signal)
    $activation = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::ManualReset, "$signal-Activate")
    $service.Start([string[]]@($signal))
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while (!$monitor.WaitOne(250)) {
        $service.Refresh()
        if ($service.Status -notin 'StartPending','Running' -or [DateTime]::UtcNow -ge $deadline) {
            $reason = Join-Path $dir 'preflight.error'
            if (Test-Path -LiteralPath $reason) { throw (Get-Content -LiteralPath $reason -Raw) }
            throw 'SYSTEM could not validate service settings. Check Windows Services and UPS connectivity.'
        }
    }
    if ($ReadyEvent) {
        if (!$ready.Set()) { throw 'Cannot request desktop approval.' }
        $exited = $desktop.WaitForExit(60000)
        # The installer and desktop compete for one auto-reset signal. A
        # successful wait here cancels the switch and prevents a late exit.
        if ($ready.WaitOne(0)) {
            if ($exited) { throw 'Desktop exited without approving the service switch.' }
            throw 'Desktop monitor stayed open. Check UPS power and saved settings, then try again.'
        }
        # Approval won the race. Never cancel an exit already in progress.
        if (!$exited) { $desktop.WaitForExit() }
    }
    if (!$activation.Set()) { throw 'Cannot activate the service.' }
    $started = $true
    # Only enable automatic restarts after takeover. An unapproved snapshot
    # must never begin monitoring on a crash or reboot.
    try {
        Set-Service -Name $name -StartupType Automatic
    } catch {
        throw "Service started but automatic startup failed. Set $name to Automatic in Windows Services."
    }
    & "$env:SystemRoot\System32\sc.exe" failure $name reset= 86400 actions= restart/5000/restart/15000/restart/60000
    if ($LASTEXITCODE) { throw 'Cannot configure service recovery' }
    & "$env:SystemRoot\System32\sc.exe" failureflag $name 1
    if ($LASTEXITCODE) { throw 'Cannot configure recovery on service errors' }
    # Standby can expire as approval arrives. Observe the transition through
    # StopPending and retry transient start failures after approval.
    $attempts = 0
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    while (!$monitor.WaitOne(250)) {
        $service.Refresh()
        if ($service.Status -eq 'Stopped') {
            if (++$attempts -gt 3) { throw "Monitoring stopped. Start $name in Windows Services now." }
            try { $service.Start([string[]]@($signal)) }
            catch { Start-Sleep -Milliseconds 500 }
        }
        if ([DateTime]::UtcNow -ge $deadline) {
            throw 'Service readiness unconfirmed. Check monitor.log, UPS readings, secondary registration and the service environment.'
        }
    }
    # Inspect the service PID. Never send a credential to a port under test.
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 500
        $instance = Get-CimInstance Win32_Service -Filter "Name='$name'"
        if (!$instance.ProcessId) { continue }
        $socket = Get-NetTCPConnection -OwningProcess $instance.ProcessId -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($socket) {
            $message = "Started $name on $($socket.LocalAddress) port $($socket.LocalPort)."
            Write-Host $message
            if ($ShowResult) {
                Add-Type -AssemblyName System.Windows.Forms
                [void][Windows.Forms.MessageBox]::Show("$message`nOpen the dashboard on the port shown above.", 'Windows NUT Client')
            }
            return
        }
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Dashboard unavailable. Check monitor.log and system environment variables."
} catch {
    # A port conflict must not tear down the only running UPS monitor.
    if ($started) { throw }
    if ($registered) {
        Stop-Service -Name $name -ErrorAction Continue
        & "$env:SystemRoot\System32\sc.exe" delete $name
    }
    # Windows can hold the executable briefly after SCM reports Stopped.
    for ($attempt = 0; $attempt -lt 10; $attempt++) {
        Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction SilentlyContinue
        if (!(Test-Path -LiteralPath $dir)) { break }
        Start-Sleep -Milliseconds 200
    }
    if (Test-Path -LiteralPath $dir) { Write-Warning "Could not remove incomplete installation: $dir" }
    throw
} finally {
    if ($service) { $service.Dispose() }
    if ($nutLock) { $nutLock.Dispose() }
    if ($authLock) { $authLock.Dispose() }
    if ($yamlLock) { $yamlLock.Dispose() }
    if ($ready) { $ready.Dispose() }
    if ($activation) { $activation.Dispose() }
    if ($monitor) { $monitor.Dispose() }
}
