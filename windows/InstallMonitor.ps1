#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [string]$Binary,
    [ValidateRange(1, 65535)][int]$Port = 8080
)
$ErrorActionPreference = 'Stop'
if (!$Binary) { $Binary = Join-Path $PSScriptRoot '..\target\release\windows-nut-client.exe' }
$name = 'WindowsNUTMonitor'
$dir = Join-Path $env:ProgramFiles 'WindowsNUTClient'
$exe = Join-Path $dir 'windows-nut-client.exe'
if (Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue) { throw "$name already exists" }
if (!(Test-Path -LiteralPath $Binary -PathType Leaf)) { throw "Missing executable: $Binary" }

$probe = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, $Port)
try {
    $probe.ExclusiveAddressUse = $true
    $probe.Start()
} catch {
    throw "Cannot bind 127.0.0.1:$Port. Select another -Port."
} finally {
    $probe.Stop()
}

# Use a fresh folder under Program Files. Protect it before the first token is written.
New-Item -ItemType Directory -Path $dir | Out-Null
$task = $null
try {
    & "$env:SystemRoot\System32\icacls.exe" $dir /inheritance:r /grant:r '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F'
    if ($LASTEXITCODE) { throw 'Cannot protect monitor directory' }
    Copy-Item -LiteralPath $Binary -Destination $exe
    $action = New-ScheduledTaskAction -Execute $exe -Argument "--port $Port" -WorkingDirectory $dir
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 255 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
    $task = Register-ScheduledTask -TaskName $name -User SYSTEM -RunLevel Highest -Action $action -Trigger (New-ScheduledTaskTrigger -AtStartup) -Settings $settings
    Start-ScheduledTask -TaskName $name
    # Verify the listener belongs to our executable. Never send a token to a port under test.
    $base = "http://127.0.0.1:$Port"
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    do {
        Start-Sleep -Milliseconds 500
        $socket = Get-NetTCPConnection -LocalAddress 127.0.0.1 -LocalPort $Port -State Listen -ErrorAction SilentlyContinue
        if (!$socket) { continue }
        $owner = Get-Process -Id $socket.OwningProcess -ErrorAction SilentlyContinue
        if ($owner.Path -ne $exe) { throw "Another process owns port $Port" }
        try {
            $sample = Invoke-RestMethod "$base/api/power" -UseBasicParsing -MaximumRedirection 0 -TimeoutSec 2
            if ($sample.power) {
                Write-Host "Started $name at $base/. Read $dir\.env as administrator unless using a system token."
                return
            }
        } catch { continue }
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Monitor did not start on port $Port. Check task history and system environment variables."
} catch {
    if ($task) {
        $task | Stop-ScheduledTask -ErrorAction Continue
        $task | Unregister-ScheduledTask -Confirm:$false -ErrorAction Continue
        # Task Scheduler can return before the executable has released its files.
        Get-Process -Name 'windows-nut-client' -ErrorAction SilentlyContinue |
            Where-Object { $_.Path -eq $exe } |
            Wait-Process -Timeout 10 -ErrorAction Continue
    }
    Remove-Item -LiteralPath $dir -Recurse -Force -ErrorAction Continue
    throw
}
