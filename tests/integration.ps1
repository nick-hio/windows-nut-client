# Exercise a standalone build, two agents and a simulated UPS in a temporary directory.
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
$jobs = @()
$fixture = $client = $null
$admin = [guid]::NewGuid().ToString('N')
$auth = @{Authorization="Bearer $admin"}
$tokens = @{desktop=[guid]::NewGuid().ToString('N'); spare=[guid]::NewGuid().ToString('N')}

function Set-Sample([string]$Mode) {
    [IO.File]::WriteAllText("$root/next", $Mode)
    [IO.File]::Move("$root/next","$root/mode",$true)
}

function Start-Client([switch]$Busy) {
    $script:client = Start-Process -FilePath $exe -ArgumentList "--port $port" -PassThru -NoNewWindow
    if ($Busy) {
        try {
            for ($i=0; $i -lt 100; $i++) {
                if ($client.HasExited) { throw 'Port conflict stopped monitoring' }
                if ((Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue) -match 'UPS Online') { break }
                Start-Sleep -Milliseconds 100
            }
            if ($i -eq 100) { throw 'No monitoring while port occupied' }
        } finally { $listener.Stop() }
    }
    for ($i=0; $i -lt 100; $i++) {
        if ($client.HasExited) { throw "Client exited with $($client.ExitCode)" }
        try { $null = Invoke-RestMethod "$base/api/power" -TimeoutSec 2; return } catch { Start-Sleep -Milliseconds 100 }
    }
    throw 'Client never started'
}

function Expect-Http($Path, $Code, $Headers=@{}, $Body=$null) {
    $params = @{Uri="$base/api/$Path"; Headers=$Headers; SkipHttpErrorCheck=$true}
    if ($Body) {
        $params.Method = 'Put'
        $params.ContentType = 'application/json'
        $params.Body = $Body | ConvertTo-Json -Depth 10
    }
    $reply = Invoke-WebRequest @params
    if ($reply.StatusCode -ne $Code) { throw "$Path returned $($reply.StatusCode), expected $Code" }
}

function Wait-State([string]$Power, [string]$Desktop, [string]$Spare) {
    $deadline = [DateTime]::UtcNow.AddSeconds(30)
    $expected = @{desktop=$Desktop; spare=$Spare}
    do {
        foreach ($job in $jobs) {
            if ($job.State -ne 'Running') {
                Receive-Job -Job $job
                throw 'Agent stopped unexpectedly'
            }
        }
        $matched = $true
        foreach ($name in $tokens.Keys) {
            $file = "$root/$name/state.json"
            try {
                $raw = [IO.File]::ReadAllText($file)
            } catch {
                # A new or replacing state file can be missing or locked until the next poll.
                $cause = $_.Exception.GetBaseException()
                if ($cause -isnot [IO.FileNotFoundException] -and
                    !($cause -is [IO.IOException] -and ($cause.HResult -band 0xffff) -eq 32)) { throw }
                $matched = $false
                continue
            }
            $state = $raw | ConvertFrom-Json
            if (Test-Path -LiteralPath "$root/$name/requests.txt") { throw "Shutdown requested by $name" }
            if ($state.power -ne $Power -or $state.action -ne $expected[$name]) {
                $matched = $false
                continue
            }
            if ($Power -eq 'unknown') {
                if ($null -ne $state.battery_percent -or $state.sampled_at) { throw "Stale data for $name" }
            } elseif ($state.battery_percent -ne 20 -or !$state.sampled_at) {
                throw "Missing telemetry for $name"
            }
        }
        if ($matched) {
            if (!$client.HasExited) {
                $public = Invoke-RestMethod "$base/api/power"
                $status = Invoke-RestMethod "$base/api/status" -Headers $auth
                if ($public.power -ne $Power -or $status.state.power -ne $Power) { throw 'API power mismatch' }
                if ($Power -eq 'unknown') {
                    if ($public.sampled_at -or $null -ne $public.battery_percent) { throw 'Stale API data' }
                } elseif ($public.battery_percent -ne 20 -or !$public.sampled_at) { throw 'Missing API data' }
                if ($public.PSObject.Properties.Name -join ',' -ne 'power,status,sampled_at,battery_percent,runtime_seconds,load_percent') { throw 'Unexpected public fields' }
                if ($Power -eq 'low_battery' -and $status.machines.here.action -ne 'dry_run') { throw 'Missing local dry run' }
            }
            Write-Host "$Power - desktop $Desktop, spare $Spare"
            return
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out awaiting $Power ($Desktop, $Spare)"
}

try {
    # Keep the same loopback port across a client restart.
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $base = "http://127.0.0.1:$port"
    New-Item -ItemType Directory -Path $root | Out-Null
    $exe = Join-Path $root (Split-Path $Binary -Leaf)
    Copy-Item -LiteralPath $Binary -Destination $exe
    Set-Sample OL
    Copy-Item "$PSScriptRoot/nut_fixture.py" $root
    $python = if ($IsWindows) { 'python' } else { 'python3' }
    $fixture = Start-Process $python -ArgumentList 'nut_fixture.py' -WorkingDirectory $root -PassThru -NoNewWindow
    for ($i=0; $i -lt 100 -and !(Test-Path "$root/port"); $i++) { Start-Sleep -Milliseconds 100 }
    $nutPort = Get-Content "$root/port"
    (Get-Content "$PSScriptRoot/integration.yaml" -Raw).Replace('ups: test',"ups: test, port: $nutPort") |
        Set-Content "$root/config.yaml" -Encoding utf8NoBOM -NoNewline
    & $exe --check 2>$null
    if ($LASTEXITCODE -eq 0 -or (Test-Path "$root/.env")) { throw 'Check should fail without credentials and leave no file' }
    "WNC_ADMIN_TOKEN=$admin","WNC_AGENT_DESKTOP=$($tokens.desktop)","WNC_AGENT_SPARE=$($tokens.spare)" |
        Set-Content "$root/.env" -Encoding utf8BOM
    & $exe --check
    if ($LASTEXITCODE) { throw 'Validation failed' }
    Start-Client -Busy
    $second = Start-Process -FilePath $exe -ArgumentList "--port 0" -NoNewWindow -PassThru
    if (!$second.WaitForExit(5000)) { $second.Kill(); throw 'Duplicate monitor started' }
    if (!$second.ExitCode) { throw 'Duplicate monitor returned success' }
    Expect-Http status 401
    Expect-Http config 401 @{Authorization="Bearer $($tokens.desktop)"}
    Expect-Http agent/desktop 401 $auth
    Expect-Http agent/here 404 $auth
    Expect-Http power 405 @{} @{x=1}
    $doc = Invoke-RestMethod "$base/api/config" -Headers $auth
    Expect-Http config 422 $auth @{revision=$doc.revision; yaml=$doc.yaml+"`nextra: true"}
    $doc.config.machines.here.delay_seconds = 22
    $edit = @{revision=$doc.revision; config=$doc.config}
    [IO.File]::AppendAllText("$root/config.yaml", [Environment]::NewLine + '# external change')
    Expect-Http config 409 $auth $edit
    [IO.File]::WriteAllText("$root/config.yaml", $doc.yaml)
    Expect-Http config 200 $auth $edit
    Expect-Http config 409 $auth $edit
    $saved = Invoke-RestMethod "$base/api/config" -Headers $auth
    if (($saved.config.machines.PSObject.Properties.Name -join ',') -ne 'desktop,spare,here') { throw 'Machine order changed' }
    if ($saved.config.machines.here.delay_seconds -ne 22 -or !(Test-Path "$root/config.yaml.bak")) { throw 'Save failed' }
    Expect-Http config 200 $auth @{revision=$saved.revision; yaml=([char]0xfeff + $doc.yaml)}
    foreach ($name in $tokens.Keys) {
        $folder = Join-Path $root $name
        & "$PSScriptRoot/New-TestAgent.ps1" $folder "http://127.0.0.1:$port/api/agent/$name" $tokens[$name]
        $jobs += Start-Job -ScriptBlock { param($path) & $path } -ArgumentList "$folder/Agent.ps1"
    }
    Wait-State online idle idle
    Set-Sample OB
    Wait-State on_battery pending idle
    Set-Sample OL
    Wait-State online idle idle
    Set-Sample OB_LB
    Wait-State low_battery dry_run dry_run
    foreach ($fault in 'malformed','duplicate','stall') {
        Set-Sample $fault
        Wait-State unknown idle idle
        Set-Sample OL
        Wait-State online idle idle
    }
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    Wait-State unknown idle idle
    Start-Client
    Wait-State online idle idle
    # Only the intercepted copy of the desktop agent receives a live decision.
    $doc = Invoke-RestMethod "$base/api/config" -Headers $auth
    $doc.config.machines.desktop.dry_run = $false
    Expect-Http config 200 $auth @{revision=$doc.revision; config=$doc.config}
    Set-Sample FSD
    for ($i=0; $i -lt 100 -and !(Test-Path "$root/desktop/requests.txt"); $i++) { Start-Sleep -Milliseconds 100 }
    if ((Get-Content "$root/desktop/requests.txt" -Raw).Trim() -ne '/s /t 0') { throw 'Missing intercepted shutdown' }
    if (Test-Path "$root/spare/requests.txt") { throw 'Unexpected shutdown of spare' }
} finally {
    $listener.Stop()
    foreach ($job in $jobs) { Remove-Job -Job $job -Force }
    foreach ($p in $client,$fixture) {
        if ($p -and !$p.HasExited) { $p.Kill(); $p.WaitForExit() }
    }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
