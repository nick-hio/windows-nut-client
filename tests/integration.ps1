# Exercise the local monitor and a simulated UPS in a temporary directory.
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference = 'Stop'
$root = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
$fixture = $client = $null
$admin = [guid]::NewGuid().ToString('N')
function Sign-In([string]$Password) {
    $session = Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body (@{password=$Password} | ConvertTo-Json)
    return @{Authorization="Bearer $($session.token)"}
}
function Set-Sample([string]$Mode) {
    [IO.File]::WriteAllText("$root/next", $Mode)
    # The Python fixture briefly opens mode without Windows delete sharing.
    # Keep each update atomic and fail if contention persists.
    for ($attempt = 0; ; $attempt++) {
        try {
            [IO.File]::Move("$root/next", "$root/mode", $true)
            return
        } catch [UnauthorizedAccessException], [IO.IOException] {
            if ($attempt -ge 40) { throw }
            Start-Sleep -Milliseconds 50
        }
    }
}

function Start-Client([switch]$Busy) {
    $script:client = Start-Process -FilePath $exe -ArgumentList "--record-shutdown --port $port" -PassThru -NoNewWindow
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

function Wait-State([string]$Power, [string]$Action, [switch]$Live, [switch]$RejectPending) {
    $deadline = [DateTime]::UtcNow.AddSeconds(20)
    do {
        if ($client.HasExited) { throw 'Monitor stopped unexpectedly' }
        $status = Invoke-RestMethod "$base/api/status" -Headers $auth -TimeoutSec 2
        $public = Invoke-RestMethod "$base/api/power" -TimeoutSec 2
        if ($RejectPending -and $status.state.power -eq $Power -and $status.action -eq 'pending') {
            throw 'Ordinary countdown restarted'
        }
        if ($status.state.power -eq $Power -and $status.action -eq $Action -and $public.power -eq $Power) {
            if ($status.dry_run -eq $Live.IsPresent -or $status.machines) { throw 'Unexpected shutdown mode' }
            if ($public.PSObject.Properties.Name -join ',' -ne 'power,status,sampled_at,battery_percent,runtime_seconds,load_percent') {
                throw 'Unexpected public fields'
            }
            if ($Power -eq 'unknown') {
                if (!$status.nut_error) { throw 'Missing diagnostic' }
                foreach ($sample in $public,$status.state) {
                    if ($sample.sampled_at -or $null -ne $sample.battery_percent) { throw 'Stale sample' }
                }
            } elseif ($public.battery_percent -ne 20 -or !$public.sampled_at -or $status.nut_error) {
                throw 'Missing telemetry'
            }
            Write-Host "$Power - $Action"
            return
        }
        Start-Sleep -Milliseconds 100
    } while ([DateTime]::UtcNow -lt $deadline)
    throw "Timed out awaiting $Power ($Action)"
}

$inheritedToken = $env:WNC_ADMIN_TOKEN
try {
    Remove-Item Env:WNC_ADMIN_TOKEN -ErrorAction SilentlyContinue
    # Keep the same loopback port across a client restart.
    $listener = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
    $listener.Start()
    $port = $listener.LocalEndpoint.Port
    $base = "http://127.0.0.1:$port"
    New-Item -ItemType Directory -Path $root | Out-Null
    $exe = Join-Path $root (Split-Path $Binary -Leaf)
    Copy-Item -LiteralPath $Binary -Destination $exe
    Set-Sample OL
    $python = if ($IsWindows) { 'python' } else { 'python3' }
    $start = [Diagnostics.ProcessStartInfo]::new($python)
    $start.UseShellExecute = $false
    $start.WorkingDirectory = $root
    $start.ArgumentList.Add("$PSScriptRoot/nut_fixture.py")
    # The fixture prints its port once it is listening. Leave stderr visible in CI.
    $start.RedirectStandardOutput = $true
    $fixture = [Diagnostics.Process]::Start($start)
    $ready = $fixture.StandardOutput.ReadLineAsync()
    if (!$ready.Wait(30000)) { throw 'Timed out waiting for the NUT fixture to listen' }
    if ($null -eq $ready.Result) { throw 'NUT fixture exited before reporting its port' }
    [uint16]$nutPort = 0
    if (![uint16]::TryParse($ready.Result, [ref]$nutPort) -or !$nutPort) {
        throw "Invalid NUT fixture port: $($ready.Result)"
    }
    # A live handoff must prove access with the service's settings. A
    # normal offline validation cannot distinguish stale NUT credentials.
    @("nut: {host: 127.0.0.1, port: $nutPort, ups: test, authenticate: true, secondary: true}",'shutdown: {dry_run: false}') |
        Set-Content "$root/config.yaml" -Encoding ascii
    @('NUT_USERNAME=monitor','NUT_PASSWORD=stale') | Set-Content "$root/.env" -Encoding ascii
    & $exe --record-shutdown --check --check-service 2>$null
    if (!$LASTEXITCODE) { throw 'Stale service credentials accepted' }
    @('NUT_USERNAME=monitor','NUT_PASSWORD=fixture') | Set-Content "$root/.env" -Encoding ascii
    & $exe --record-shutdown --check --check-service
    if ($LASTEXITCODE) { throw 'Live service preflight failed' }
    Set-Sample OB
    & $exe --record-shutdown --check --check-service 2>$null
    if (!$LASTEXITCODE) { throw 'Service switch accepted battery power' }
    Set-Sample OL
    Remove-Item -Force "$root/.env"
    (Get-Content "$PSScriptRoot/integration.yaml" -Raw).Replace('ups: test',"ups: test, port: $nutPort") |
        Set-Content "$root/config.yaml" -Encoding utf8NoBOM -NoNewline
    & $exe --record-shutdown --check 2>$null
    if ($LASTEXITCODE -or (Test-Path "$root/.env") -or (Test-Path "$root/config.yaml.auth.sqlite3")) { throw 'Check initialized credentials' }
    "WNC_ADMIN_TOKEN=$admin" |
        Set-Content "$root/.env" -Encoding utf8BOM
    & $exe --record-shutdown --check
    if ($LASTEXITCODE) { throw 'Validation failed' }
    Start-Client -Busy
    if ($IsWindows) {
        $protected = [IO.File]::ReadAllText("$root/.env")
        if ($protected.Contains($admin) -or !$protected.StartsWith('WNC_ADMIN_TOKEN_DPAPI=')) { throw 'Unprotected setup password' }
    }
    $probe = Invoke-RestMethod "$base/api/login?state"
    if ($probe.passwordless -ne $false -or $probe.marker -notmatch '^[a-f0-9]{64}$') { throw 'Invalid dashboard login state' }
    foreach ($query in 'state=', 'x=1&state', 'state&_=1') {
        $normalized = Invoke-RestMethod "$base/api/login?$query"
        if ($normalized.marker -ne $probe.marker) { throw 'Login state lost through proxy query normalization' }
    }
    if (Invoke-RestMethod "$base/api/login") { throw 'Legacy login probe did not require a password' }
    Expect-Http status 401 @{Authorization="Bearer $admin"}
    $auth = Sign-In $admin
    Expect-Http password 409 $auth @{password='unauthorized-replacement'}
    $second = Start-Process -FilePath $exe -ArgumentList "--record-shutdown --port 0" -NoNewWindow -PassThru
    if (!$second.WaitForExit(5000)) { $second.Kill(); throw 'Duplicate monitor started' }
    if (!$second.ExitCode) { throw 'Duplicate monitor returned success' }
    Expect-Http power 400 @{Host="unrelated.invalid"}
    Expect-Http power 200 @{Host="localhost:$port"}
    Expect-Http status 401
    Expect-Http config 401
    Expect-Http agent/desktop 404 $auth
    Expect-Http power 405 @{} @{x=1}
    $doc = Invoke-RestMethod "$base/api/config" -Headers $auth
    # The API normalizes line endings, so compare the file itself before and after.
    $configHash = (Get-FileHash "$root/config.yaml").Hash
    $probe = @{revision=$doc.revision; config=$doc.config}
    Expect-Http diagnostics 401
    Expect-Http discover 401 @{} $probe
    Expect-Http discover 200 $auth $probe
    Wait-State online idle
    Expect-Http 'status?variables=true' 401
    $overview = Invoke-RestMethod "$base/api/status" -Headers $auth
    $details = Invoke-RestMethod "$base/api/status?variables=true" -Headers $auth
    if ($overview.variables -or $overview.variable_count -ne @($details.variables.PSObject.Properties).Count) { throw 'Incorrect variable summary' }
    if ($details.variables.'input.voltage' -ne '121.4' -or $details.variables.'ups.serial' -ne 'private-serial') { throw 'Missing UPS details' }
    $diag = Invoke-RestMethod "$base/api/diagnostics" -Headers $auth
    if ($diag.versions[1] -ne '1.3' -or !$diag.lines.Count) { throw 'Diagnostics unavailable' }
    if (($diag.report | ConvertTo-Json -Depth 8) -match "private-serial|127\.0\.0\.1|$admin") { throw 'Unredacted support data' }
    Expect-Http test-connection 401 @{} $probe
    Expect-Http test-connection 200 $auth $probe
    $probe.config.nut.ups = 'other'
    Expect-Http test-connection 502 $auth $probe
    $probe.config.nut.ups = 'test'
    Expect-Http test-connection 422 $auth @{revision=$doc.revision; yaml='invalid'}
    if ((Test-Path "$root/config.yaml.bak") -or (Get-FileHash "$root/config.yaml").Hash -ne $configHash) {
        throw 'Testing a connection wrote configuration'
    }
    foreach ($invalid in 'extra: true', 'machines: {pc: {method: powershell}}', '  method: ssh') {
        Expect-Http config 422 $auth @{revision=$doc.revision; yaml=$doc.yaml.TrimEnd()+[Environment]::NewLine+$invalid}
    }
    $doc.config.shutdown.delay_seconds = 22
    $edit = @{revision=$doc.revision; config=$doc.config}
    [IO.File]::AppendAllText("$root/config.yaml", [Environment]::NewLine + '# external change')
    Expect-Http config 409 $auth $edit
    [IO.File]::WriteAllText("$root/config.yaml", $doc.yaml)
    Expect-Http config 200 $auth $edit
    Expect-Http config 409 $auth $edit
    $saved = Invoke-RestMethod "$base/api/config" -Headers $auth
    if ($saved.config.shutdown.delay_seconds -ne 22 -or !(Test-Path "$root/config.yaml.bak")) { throw 'Save failed' }
    Expect-Http config 200 $auth @{revision=$saved.revision; yaml=([char]0xfeff + $doc.yaml)}
    Wait-State online idle
    Set-Sample OB
    Wait-State on_battery pending
    # Changing preferences must not clear the active shutdown timer.
    $prefs = Invoke-RestMethod "$base/api/config" -Headers $auth
    $prefs.config.power_api_enabled = $false
    $prefs.config.keep_running_on_close = $false
    $prefs.config | Add-Member -NotePropertyName additional -NotePropertyValue @(@{host='127.0.0.1'; port=[int]$nutPort; ups='rack'})
    Start-Sleep -Milliseconds 1300
    $before = Invoke-RestMethod "$base/api/status" -Headers $auth
    Expect-Http test-connection 200 $auth $probe
    if ($before.history.power -notcontains 'on_battery' -or $before.history.power -notcontains 'online') {
        throw 'Missing power transition'
    }
    Expect-Http config 401 @{} @{revision=$prefs.revision; config=$prefs.config}
    $body = @{revision=$prefs.revision; config=$prefs.config} | ConvertTo-Json -Depth 10
    $saved = Invoke-RestMethod "$base/api/config" -Method Put -ContentType application/json -Headers $auth -Body $body
    if ($saved.status.action -ne 'pending') { throw 'Save response lost pending countdown' }
    Expect-Http power 404
    Expect-Http power 404 $auth
    $after = Invoke-RestMethod "$base/api/status" -Headers $auth
    if ($after.action -ne 'pending' -or $after.remaining_seconds -gt $before.remaining_seconds) {
        throw 'Changing preferences interrupted monitoring'
    }
    $prefs = Invoke-RestMethod "$base/api/config" -Headers $auth
    if ($prefs.config.power_api_enabled -or $prefs.config.keep_running_on_close) { throw 'Preferences lost' }
    if ($prefs.config.additional[0].ups -ne 'rack') { throw 'Monitor not saved' }
    # Swap the two roles in dry run. Only the new PC source should drive the decision.
    $prefs.config.nut.ups = 'rack'
    $prefs.config.additional[0].ups = 'test'
    Expect-Http config 200 $auth @{revision=$prefs.revision; config=$prefs.config}
    for ($i=0; $i -lt 100; $i++) {
        $swapped = Invoke-RestMethod "$base/api/status" -Headers $auth
        if ($swapped.state.power -eq 'forced_shutdown' -and $swapped.additional[0].state.power -eq 'on_battery') { break }
        Start-Sleep -Milliseconds 100
    }
    if ($i -eq 100 -or $swapped.action -ne 'dry_run') { throw 'UPS role swap failed' }
    $prefs = Invoke-RestMethod "$base/api/config" -Headers $auth
    Expect-Http config 200 $auth @{revision=$prefs.revision; yaml=$doc.yaml}
    Expect-Http power 200
    Set-Sample OL
    Wait-State online idle
    Set-Sample OB_LB_CAL
    Wait-State calibrating idle
    Set-Sample OB_LB
    Wait-State low_battery dry_run
    Set-Sample FSD
    Wait-State forced_shutdown dry_run
    Set-Sample OL
    Wait-State online idle
    foreach ($fault in 'malformed','duplicate','stall') {
        Set-Sample $fault
        Wait-State unknown idle
        Set-Sample OL
        Wait-State online idle
    }
    if (Test-Path "$root/requests.txt") { throw 'Dry run invoked shutdown' }
    $doc = Invoke-RestMethod "$base/api/config" -Headers $auth
    $doc.config.shutdown.dry_run = $false
    $doc.config.shutdown.force = $true
    $doc.config.shutdown.contact_loss_seconds = 3
    $doc.config | Add-Member -NotePropertyName additional -NotePropertyValue @(
        @{host='127.0.0.1'; port=[int]$nutPort; ups='rack'},
        @{host='127.0.0.1'; port=[int]$nutPort; ups='missing'}
    )
    Expect-Http config 200 $auth @{revision=$doc.revision; config=$doc.config}
    Wait-State online idle -Live
    $source = [uri]::EscapeDataString("rack @ 127.0.0.1:$nutPort")
    for ($i=0; $i -lt 100; $i++) {
        $status = Invoke-RestMethod "$base/api/status?variables=true&source=$source" -Headers $auth
        if ($status.additional[0].state.power -eq 'forced_shutdown' -and $status.additional[1].nut_error) { break }
        Start-Sleep -Milliseconds 100
    }
    if ($i -eq 100 -or $status.variables -or $status.additional[0].variables.'ups.serial' -ne 'rack-42') {
        throw 'Expected isolated status and variables for each UPS'
    }
    $description = Invoke-RestMethod "$base/api/description?source=$source" -Headers $auth -Method Put -ContentType application/json -Body '"ups.serial"'
    if ($description -ne 'Rack serial number') { throw 'Wrong description source' }
    Wait-State online idle -Live
    if (Test-Path "$root/requests.txt") { throw 'Monitor-only FSD invoked shutdown' }
    $archive = Invoke-RestMethod "$base/api/history?source=$source" -Headers $auth
    if ($archive.history.power -notcontains 'forced_shutdown' -or $archive.history.power -contains 'online') { throw 'Mixed UPS history' }
    Set-Sample OB
    Wait-State on_battery pending -Live
    Set-Sample stale
    Wait-State unknown sent -Live
    if ((Get-Content "$root/requests.txt" -Raw).Trim() -ne '/s /t 0 /f') { throw 'Wrong recorded request' }
    Set-Sample OL
    Wait-State online idle -Live
    $saved = Invoke-RestMethod "$base/api/config" -Headers $auth
    # A brief missing sample must not restart the normal delay. Later
    # escalation may repeat an accepted, unforced request once per level.
    $saved.config.additional = @()
    $saved.config.shutdown.force = $false
    $saved.config.shutdown.contact_loss_seconds = $null
    $saved.config.shutdown.delay_seconds = 3
    Expect-Http config 200 $auth @{revision=$saved.revision; config=$saved.config}
    Expect-Http "description?source=$source" 409 $auth 'ups.serial'
    Set-Sample OB
    Wait-State on_battery pending -Live
    Set-Sample stale
    Wait-State unknown awaiting_metric -Live
    Start-Sleep -Milliseconds 2200
    Set-Sample OB
    # The next valid sample must confirm the elapsed countdown. A restarted
    # delay would report Pending on that sample, even on a slow runner.
    Wait-State on_battery sent -Live -RejectPending
    Set-Sample OB_LB
    Wait-State low_battery sent -Live
    Start-Sleep -Milliseconds 2200
    $recorded = (Get-Content "$root/requests.txt") -join ','
    if ($recorded -ne '/s /t 0 /f,/s /t 0,/s /t 0') { throw "Unexpected command sequence $recorded" }
    Set-Sample OL_CAL
    Wait-State calibrating idle -Live
    Set-Sample OB_LB
    Wait-State low_battery sent -Live
    if (@(Get-Content "$root/requests.txt").Count -ne 4) { throw 'Mains recovery during calibration ignored' }
    foreach ($action in 'sleep','hibernate') {
        Set-Sample OL
        Wait-State online idle -Live
        $saved = Invoke-RestMethod "$base/api/config" -Headers $auth
        $saved.config.shutdown.action = $action
        $saved.config.shutdown.delay_seconds = 120
        Expect-Http config 200 $auth @{revision=$saved.revision; config=$saved.config}
        Set-Sample OB
        Wait-State on_battery pending -Live
        $id = (Invoke-RestMethod "$base/api/status" -Headers $auth).controls.id
        Expect-Http countdown 401 @{} @{id=$id; choice='extend'}
        Expect-Http countdown 200 $auth @{id=$id; choice='extend'}
        Expect-Http countdown 409 $auth @{id=$id; choice='extend'}
        Expect-Http countdown 200 $auth @{id=$id; choice='now'}
        Wait-State on_battery sent -Live
        if ((Get-Content "$root/requests.txt")[-1] -ne $action) { throw "Expected $action" }
        Set-Sample FSD
        Wait-State forced_shutdown sent -Live
        if ((Get-Content "$root/requests.txt")[-1] -ne '/s /t 0') { throw 'Emergency did not escalate to shutdown' }
        Expect-Http countdown 409 $auth @{id=$id; choice='now'}
    }
    Set-Sample OL
    $saved = Invoke-RestMethod "$base/api/config" -Headers $auth
    Expect-Http config 200 $auth @{revision=$saved.revision; yaml=$doc.yaml}
    $version = (Invoke-RestMethod "$base/api/status" -Headers $auth).updates.current
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    $env:WNC_ADMIN_TOKEN = 'changed'
    $rollback = "$root/config.yaml.rollback"
    [IO.File]::WriteAllText($rollback, $version)
    Start-Client
    Expect-Http status 401 $auth
    $auth = Sign-In $admin
    Wait-State online idle
    $history = Invoke-RestMethod "$base/api/history" -Headers $auth
    if ($history.history.power -notcontains 'low_battery') { throw 'Lost SQLite history on restart' }
    Expect-Http history 401
    $resume = @{version=$version; revision=(Invoke-RestMethod "$base/api/config" -Headers $auth).revision}
    Expect-Http update/resume 401 @{} $resume
    Expect-Http update/resume 409 $auth @{version=$version; revision='stale'}
    [IO.File]::WriteAllText($rollback, '0.9999.1')
    Expect-Http update/resume 409 $auth $resume
    if ([IO.File]::ReadAllText($rollback) -ne '0.9999.1') { throw 'Cleared a different rollback' }
    [IO.File]::WriteAllText($rollback, $version)
    [IO.File]::WriteAllText("$root/config.yaml.update", 'invalid')
    Expect-Http update/resume 409 $auth $resume
    Remove-Item "$root/config.yaml.update"
    # Neither action from the first
    # countdown in the old process may control the new first countdown.
    Set-Sample OB
    Wait-State on_battery pending
    $currentId = (Invoke-RestMethod "$base/api/status" -Headers $auth).controls.id
    Expect-Http update/resume 409 $auth $resume
    if (!(Test-Path $rollback)) { throw 'Resumed recovery on battery' }
    Expect-Http countdown 409 $auth @{id=$before.controls.id; choice='extend'}
    Expect-Http countdown 409 $auth @{id=$before.controls.id; choice='now'}
    Expect-Http countdown 200 $auth @{id=$currentId; choice='extend'}
    Set-Sample OL
    Wait-State online idle
    Expect-Http update/resume 200 $auth $resume
    if ((Test-Path $rollback) -or (Invoke-RestMethod "$base/api/status" -Headers $auth).updates.install_paused) {
        throw 'Verified recovery did not resume updates'
    }
    Expect-Http update/resume 409 $auth $resume
    Expect-Http login 401 @{} @{password='integration-first-password';code=$admin}
    Start-Sleep -Milliseconds 1100
    $signedIn = Sign-In $admin
    $reset = & $exe --record-shutdown --reset-password
    $credentials = @{password='integration-replacement-password';code=$reset}
    Expect-Http login 200 @{} $credentials
    Expect-Http status 401 $signedIn
    Expect-Http login 401 @{} $credentials
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    # A slow helper can remove the matching marker after the dashboard
    # has already shown the pause. Still require explicit confirmation.
    [IO.File]::WriteAllText($rollback, $version)
    Start-Client
    $auth = Sign-In $credentials.password
    Wait-State online idle
    Remove-Item $rollback
    if (!(Invoke-RestMethod "$base/api/status" -Headers $auth).updates.install_paused) {
        throw 'Lost recovery protection without confirmation'
    }
    $resume.revision = (Invoke-RestMethod "$base/api/config" -Headers $auth).revision
    Expect-Http update/resume 200 $auth $resume
    Expect-Http update/resume 409 $auth $resume
    Expect-Http login 401 @{} @{password=$admin}

    # A new configuration without credentials should open immediately and
    # remain passwordless even if a token appears before the next launch.
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    $openDir = Join-Path $root 'passwordless'
    New-Item -ItemType Directory -Path $openDir | Out-Null
    Copy-Item -LiteralPath $exe -Destination $openDir
    $exe = Join-Path $openDir (Split-Path $exe -Leaf)
    Remove-Item Env:WNC_ADMIN_TOKEN
    Start-Client
    if (!(Invoke-RestMethod "$base/api/login") -or (Test-Path "$openDir/.env")) { throw 'Expected passwordless startup' }
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    $env:WNC_ADMIN_TOKEN = 'late-seed'
    @('NUT_USERNAME=monitor','NUT_PASSWORD=fixture') | Set-Content "$openDir/.env" -Encoding ascii
    Start-Client
    if ($IsWindows) {
        $protected = [IO.File]::ReadAllText("$openDir/.env")
        if ($protected.Contains('fixture') -or !$protected.Contains('NUT_PASSWORD_DPAPI=')) { throw 'Unprotected shared password' }
    }
    $open = Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body '{}'
    $guest = @{Authorization="Bearer $($open.token)"}
    Expect-Http status 200 $guest
    $settings = Invoke-RestMethod "$base/api/config" -Headers $guest
    # Hostname case does not change the destination of stored credentials.
    $settings.config.nut.host = $settings.config.nut.host.ToUpperInvariant()
    Expect-Http config 200 $guest @{revision=$settings.revision;config=$settings.config}
    $settings = Invoke-RestMethod "$base/api/config" -Headers $guest
    $proposal = @{revision=$settings.revision;config=$settings.config}
    $proposal.config.nut.host = '127.0.0.1'
    $proposal.config.nut.port = [int]$nutPort
    $proposal.config.nut.authenticate = $true
    Expect-Http discover 403 $guest $proposal
    Expect-Http test-connection 403 $guest $proposal
    Expect-Http config 403 $guest $proposal
    $proposal.config.nut.authenticate = $false
    Expect-Http discover 403 $guest $proposal
    Expect-Http test-connection 403 $guest $proposal
    $proposal.monitor_only = $true
    Expect-Http discover 200 $guest $proposal
    Expect-Http config 403 $guest $proposal
    $proposal.config.nut.authenticate = $true
    Expect-Http discover 403 $guest $proposal
    $proposal.config.nut.authenticate = $false
    $proposal.Remove('monitor_only')
    # Credentials added after a password was set by an open session must
    # also stay on the trusted endpoint.
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    Remove-Item -Force "$openDir/.env"
    Start-Client
    $open = Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body '{}'
    $guest = @{Authorization="Bearer $($open.token)"}
    $setup = @{password='chosen-in-preferences'}
    Expect-Http password 401 @{} $setup
    Expect-Http password 200 $guest $setup
    Expect-Http status 401 $guest
    Expect-Http login 401 @{} @{}
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    @('NUT_USERNAME=monitor','NUT_PASSWORD=fixture') | Set-Content "$openDir/.env" -Encoding ascii
    Start-Client
    $owner = Sign-In $setup.password
    Expect-Http config 403 $owner $proposal

    # An unreadable credential store must not stop polling or open access.
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    [IO.File]::WriteAllText("$openDir/config.yaml.auth.sqlite3", 'damaged')
    Start-Client
    Expect-Http power 200
    Expect-Http login 401 @{} @{}
    Expect-Http status 401
    # Simulate a legacy file that the monitor cannot delete on either OS.
    $legacy = "$openDir/config.yaml.password"
    New-Item -ItemType Directory -Path $legacy | Out-Null
    $code = & $exe --record-shutdown --reset-password
    Expect-Http login 500 @{} @{code=$code;password='cannot-complete-reset'}
    Expect-Http login 401 @{} @{password='cannot-complete-reset'}
    Remove-Item -LiteralPath $legacy -Force
    $code = & $exe --record-shutdown --reset-password
    Expect-Http login 200 @{} @{code=$code;password='recovered-password'}
    Stop-Process -InputObject $client -Force
    $client.WaitForExit()
    Start-Client
    $owner = Sign-In 'recovered-password'
    Expect-Http config 200 $owner $proposal
} finally {
    $env:WNC_ADMIN_TOKEN = $inheritedToken
    $listener.Stop()
    foreach ($p in $client,$fixture) {
        if ($p -and !$p.HasExited) { $p.Kill(); $p.WaitForExit() }
    }
    if (Test-Path -LiteralPath $root) { Remove-Item -LiteralPath $root -Recurse -Force }
}
