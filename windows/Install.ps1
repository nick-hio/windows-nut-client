#Requires -RunAsAdministrator
[CmdletBinding()]
param(
    [string]$InstallDirectory = "$env:ProgramData\WindowsNUTClient",
    [string]$StateDirectory,
    [ValidatePattern('^[a-z][a-z0-9_]{0,47}$')][string]$Machine = 'desktop',
    [uri]$Server = 'http://127.0.0.1:8080',
    [SecureString]$Token = (Read-Host 'Machine token' -AsSecureString)
)
$ErrorActionPreference = 'Stop'
$taskName = 'WindowsNUTClient'
if ($Server.Scheme -ne 'https' -and !($Server.Scheme -eq 'http' -and $Server.IsLoopback)) {
    throw 'Use HTTPS for remote servers.'
}
if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
    throw 'Uninstall the existing task first.'
}

# Only create new directories under trusted, administrator-controlled parents.
function New-ProtectedDirectory([string]$Path, [switch]$Readable) {
    if ($Path -notmatch '^[a-zA-Z]:\\' -or $Path -match '[\[\]*?"]') { throw 'Use an absolute local directory.' }
    $full = [IO.Path]::GetFullPath($Path).TrimEnd('\')
    if (Test-Path -LiteralPath $full) { throw "Choose a new directory. Already exists: $full" }
    $parent = Split-Path -LiteralPath $full
    if (!(Test-Path -LiteralPath $parent -PathType Container)) { throw "Missing parent: $parent" }
    $acl = New-Object System.Security.AccessControl.DirectorySecurity
    $acl.SetAccessRuleProtection($true, $false)
    foreach ($sid in @('S-1-5-18','S-1-5-32-544','S-1-5-32-545')) {
        $rights = 'FullControl'
        if ($sid -eq 'S-1-5-32-545') {
            if (!$Readable) { continue }
            $rights = 'ReadAndExecute'
        }
        $principal = New-Object System.Security.Principal.SecurityIdentifier($sid)
        $acl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new(
            $principal, $rights, 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
    }
    $folder = New-Item -ItemType Directory -Path $full
    $created.Push($folder.FullName)
    Set-Acl -LiteralPath $full -AclObject $acl
    return $folder.FullName
}

$secret = [System.Net.NetworkCredential]::new('', $Token).Password
if ($secret -notmatch '^[a-zA-Z0-9]{32,}$') { throw 'Invalid machine token format.' }
$endpoint = "$($Server.AbsoluteUri.TrimEnd('/'))/api/agent/$Machine"
$null = Invoke-RestMethod -Uri $endpoint -Headers @{Authorization="Bearer $secret"} -TimeoutSec 10 -MaximumRedirection 0 -UseBasicParsing
$created = [System.Collections.Generic.Stack[string]]::new()
$registered = $null
try {
    $InstallDirectory = New-ProtectedDirectory $InstallDirectory
    if (!$StateDirectory) { $StateDirectory = Join-Path $InstallDirectory 'state' }
    $StateDirectory = New-ProtectedDirectory $StateDirectory -Readable
    foreach ($file in @('Agent.ps1','Uninstall.ps1')) {
        Copy-Item -LiteralPath (Join-Path $PSScriptRoot $file) -Destination $InstallDirectory
    }
    @{ Token=$secret; Endpoint=$endpoint; StateDirectory=$StateDirectory } | ConvertTo-Json |
        Set-Content -LiteralPath (Join-Path $InstallDirectory 'settings.json') -Encoding UTF8
    $agent = Join-Path $InstallDirectory 'Agent.ps1'
    $action = New-ScheduledTaskAction -Execute "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Argument "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File `"$agent`""
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -ExecutionTimeLimit ([TimeSpan]::Zero) -RestartCount 255 -RestartInterval (New-TimeSpan -Minutes 1) -MultipleInstances IgnoreNew
    $registered = Register-ScheduledTask -TaskName $taskName -User SYSTEM -RunLevel Highest -Action $action -Trigger (New-ScheduledTaskTrigger -AtStartup) -Settings $settings
    Start-ScheduledTask -TaskName $taskName
    Write-Host "Monitoring $Machine. State file: $StateDirectory\state.json"
} catch {
    if ($registered) {
        $registered | Stop-ScheduledTask -ErrorAction Continue
        $registered | Unregister-ScheduledTask -Confirm:$false -ErrorAction Continue
    }
    while ($created.Count) {
        Remove-Item -LiteralPath $created.Pop() -Force -Recurse -ErrorAction Continue
    }
    throw
}
