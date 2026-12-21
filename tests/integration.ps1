# Run against a locally built Linux image. No production configuration or UPS.
param([string]$Image = 'windows-nut-client:test')
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
$jobs = @()
$container = $null
$tokens = @{desktop=[guid]::NewGuid().ToString('N'); spare=[guid]::NewGuid().ToString('N')}

function Invoke-Docker {
    & docker @args
    if ($LASTEXITCODE) { throw "Docker $($args[0]) failed" }
}

function Set-Sample([string]$Mode) {
    Invoke-Docker exec $container sh -c "echo $Mode > /tmp/next && mv /tmp/next /tmp/mode"
}

function Start-Fixture {
    Invoke-Docker start $container | Out-Null
    Set-Sample OL
    Invoke-Docker exec -d $container python /tmp/nut_fixture.py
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
            Write-Host "$Power - desktop $Desktop, spare $Spare"
            return
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out awaiting $Power ($Desktop, $Spare)"
}

try {
    # Keep the same loopback port across a container stop/start.
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $listener.Stop()
    $container = Invoke-Docker create -p "127.0.0.1:${port}:8080" `
        -e "WNC_ADMIN_TOKEN=$([guid]::NewGuid().ToString('N'))" `
        -e "WNC_AGENT_DESKTOP=$($tokens.desktop)" -e "WNC_AGENT_SPARE=$($tokens.spare)" $Image
    Invoke-Docker cp "$PSScriptRoot/integration.yaml" "${container}:/config/config.yaml"
    Invoke-Docker cp "$PSScriptRoot/nut_fixture.py" "${container}:/tmp/nut_fixture.py"
    Start-Fixture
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
    foreach ($fault in 'malformed','stall') {
        Set-Sample $fault
        Wait-State unknown idle idle
        Set-Sample OL
        Wait-State online idle idle
    }
    Invoke-Docker stop $container | Out-Null
    Wait-State unknown idle idle
    Start-Fixture
    Wait-State online idle idle
} finally {
    foreach ($job in $jobs) { Remove-Job -Job $job -Force }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
    if ($container) { Invoke-Docker rm -f $container | Out-Null }
}
