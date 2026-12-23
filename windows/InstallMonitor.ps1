#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [string]$Binary,
    [ValidateRange(1, 65535)][int]$Port = 8080
)
$ErrorActionPreference = 'Stop'
if (!$Binary) { $Binary = Join-Path $PSScriptRoot '..\wnc.exe'; if (!(Test-Path -LiteralPath $Binary)) { $Binary = Join-Path $PSScriptRoot '..\target\release\wnc.exe' } }
$name = 'WindowsNUTMonitor'
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
$exe = Join-Path $dir 'wnc.exe'
if ((Get-Service -Name $name -ErrorAction SilentlyContinue) -or (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue)) { throw "$name already exists" }
if (!(Test-Path -LiteralPath $Binary -PathType Leaf)) { throw "Missing executable: $Binary" }

if (!$PSBoundParameters.ContainsKey('Port') -and $env:WNC_PORT) {
    $Port = [int]$env:WNC_PORT
}
$probe = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
try {
    if ($PSBoundParameters.ContainsKey('Port') -or !$env:WNC_PORT) {
        $probe.ExclusiveAddressUse = $true
        $probe.Start()
    }
} catch {
    throw "Cannot bind 127.0.0.1:$Port. Select another -Port."
} finally {
    $probe.Stop()
}

# Use a fresh folder under Program Files. Protect it before the first token is written.
New-Item -ItemType Directory -Path $dir | Out-Null
$service = $null
try {
    & "$env:SystemRoot\System32\icacls.exe" $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F'
    if ($LASTEXITCODE) { throw 'Cannot protect monitor directory' }
    Copy-Item -LiteralPath $Binary -Destination $exe
    if (!$PSBoundParameters.ContainsKey('Port')) {
        $serviceArgs = '--service'
    } else {
        $serviceArgs = "--service --port $Port"
    }
    $service = New-Service -Name $name -BinaryPathName ('"{0}" {1}' -f $exe,$serviceArgs) -StartupType Automatic
    & "$env:SystemRoot\System32\sc.exe" failure $name reset= 86400 actions= restart/5000/restart/15000/restart/60000
    if ($LASTEXITCODE) { throw 'Cannot configure service recovery' }
    & "$env:SystemRoot\System32\sc.exe" failureflag $name 1
    if ($LASTEXITCODE) { throw 'Cannot configure recovery on service errors' }
    Start-Service -Name $name
    # Inspect the service PID. Never send a credential to a port under test.
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 500
        $instance = Get-CimInstance Win32_Service -Filter "Name='$name'"
        if (!$instance.ProcessId) { continue }
        $socket = Get-NetTCPConnection -OwningProcess $instance.ProcessId -State Listen -ErrorAction SilentlyContinue | Select-Object -First 1
        if ($socket) {
            Write-Host "Started $name on $($socket.LocalAddress) port $($socket.LocalPort). Read $dir\.env as administrator unless using a system token."
            return
        }
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Monitor did not start on port $Port. Check monitor.log and system environment variables."
} catch {
    if ($service) {
        Stop-Service -Name $name -ErrorAction Continue
        & "$env:SystemRoot\System32\sc.exe" delete $name
    }
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction Continue
    throw
}
