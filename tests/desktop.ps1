# Run on a signed-in Windows desktop with Explorer. Only use a dry-run fixture.
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference = 'Stop'
if (!(Get-Process -Id $PID).SessionId) { throw 'An interactive desktop is required' }
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class MonitorWindow {
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr window, uint msg, IntPtr w, IntPtr l);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr window);
}
'@
$root = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
$token = [guid]::NewGuid().ToString('N')
$original = $env:WNC_ADMIN_TOKEN
$client = $null
try {
    New-Item -ItemType Directory -Path $root | Out-Null
    $exe = Join-Path $root 'wnc.exe'
    Copy-Item -LiteralPath $Binary -Destination $exe
    $env:WNC_ADMIN_TOKEN = $token
    @('nut: {host: 127.0.0.1, port: 1, ups: test}', 'shutdown: {dry_run: true}') |
        Set-Content "$root/config.yaml" -Encoding ascii
    foreach ($keep in $true, $false) {
        $client = Start-Process $exe -ArgumentList '--port 0' -PassThru
        for ($i=0; $i -lt 100; $i++) {
            Start-Sleep -Milliseconds 100
            $client.Refresh()
            if ($client.HasExited) { throw 'Monitor exited before opening a window' }
            $window = $client.MainWindowHandle
            $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
            if ($window -and $client.MainWindowTitle -eq 'Windows NUT Client' -and
                $log -match 'Dashboard listening on (http://127\.0\.0\.1:\d+)/') { break }
        }
        if ($i -eq 100) { throw 'Window or listener unavailable' }
        $base = $Matches[1]
        $session = Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body (@{password=$token} | ConvertTo-Json) -UseBasicParsing
        $auth = @{Authorization="Bearer $($session.token)"}
        $prefs = Invoke-RestMethod "$base/api/config" -Headers $auth -UseBasicParsing
        if (!$prefs.desktop -or !$prefs.config.shutdown.dry_run -or !$prefs.config.keep_running_on_close) { throw 'Unsafe defaults' }
        if (!$keep) {
            $prefs.config.keep_running_on_close = $false
            $body = @{revision=$prefs.revision; config=$prefs.config} | ConvertTo-Json -Depth 8
            $null = Invoke-RestMethod "$base/api/config" -Method Put -ContentType application/json -Headers $auth -Body $body -UseBasicParsing
        }
        if (![MonitorWindow]::PostMessageW($window, 0x10, 0, 0)) { throw 'Cannot close window' }
        if ($keep) {
            for ($i=0; $i -lt 50 -and [MonitorWindow]::IsWindowVisible($window); $i++) { Start-Sleep -Milliseconds 100 }
            if ($client.HasExited -or [MonitorWindow]::IsWindowVisible($window)) { throw 'Close did not hide to tray' }
            $null = Invoke-RestMethod "$base/api/status" -Headers $auth -UseBasicParsing
            # Simulate Explorer's left-click notification, then the tray Exit command.
            if (![MonitorWindow]::PostMessageW($window, 0x8001, 1, 0x202)) { throw 'Cannot send tray click' }
            for ($i=0; $i -lt 50 -and ![MonitorWindow]::IsWindowVisible($window); $i++) { Start-Sleep -Milliseconds 100 }
            if (![MonitorWindow]::IsWindowVisible($window)) { throw 'Tray click did not restore window' }
            if (![MonitorWindow]::PostMessageW($window, 0x10, 0, 0)) { throw 'Cannot hide restored window' }
            for ($i=0; $i -lt 50 -and [MonitorWindow]::IsWindowVisible($window); $i++) { Start-Sleep -Milliseconds 100 }
            if ([MonitorWindow]::IsWindowVisible($window)) { throw 'Window still visible' }
            if (![MonitorWindow]::PostMessageW($window, 0x111, 101, 0)) { throw 'Cannot send Exit' }
        }
        if (!$client.WaitForExit(5000) -or $client.ExitCode -ne 0) { throw 'Monitor did not exit cleanly' }
        if ((Get-Content "$root/monitor.log" -Raw) -notmatch 'Monitoring stopped') { throw 'Missing exit log' }
        Remove-Item "$root/monitor.log"
        Write-Host "Close behavior passed (keep_running_on_close=$keep)"
    }
} finally {
    $env:WNC_ADMIN_TOKEN = $original
    if ($client -and !$client.HasExited) { $client.Kill(); $client.WaitForExit() }
    # Windows can briefly retain the executable after WaitForExit returns.
    for ($attempt = 0; Test-Path -LiteralPath $root; $attempt++) {
        try {
            Remove-Item -LiteralPath $root -Recurse -Force
            break
        } catch [UnauthorizedAccessException], [IO.IOException] {
            if ($attempt -ge 49) { throw }
            Start-Sleep -Milliseconds 100
        }
    }
}
