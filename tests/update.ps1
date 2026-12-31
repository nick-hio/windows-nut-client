# Exercise the real restart helper with isolated executables.
param([Parameter(Mandatory)][string]$Binary, [string]$Previous = $Binary, [switch]$LiveHandoff)
$ErrorActionPreference = 'Stop'
$scenarios = 'no-lock','cancel','normal','exit','hung','write-failure','lost-helper','busy-port','locked-marker','locked-exe'
if ($Previous -ne $Binary) { $scenarios = 'normal','write-failure','exit','hung' }
else { $scenarios += 'unconfirmed','late-acceptance' }
if ($LiveHandoff) {
    if ($env:GITHUB_ACTIONS -ne 'true') { throw 'Only run the live handoff on a disposable CI runner' }
    $scenarios += 'live'
}
function Get-RestartStatus($root, $loginBody, $live, [switch]$WaitForArchive, [switch]$CheckUpdateId) {
    for ($i=0; $i -lt 60; $i++) {
        $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
        if ($log -match 'Dashboard listening on (http://127\.0\.0\.1:\d+)/') { break }
        Start-Sleep -Milliseconds 100
    }
    if ($i -eq 60) { throw 'No listener' }
    $base = $Matches[1]
    $token = (Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body $loginBody).token
    if (!$token) { throw 'Lost dashboard access after restart' }
    for ($i=0; $i -lt 60; $i++) {
        $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $token"}
        $hasUpdate = $status.history.Count -and $status.history[0].update
        if ($hasUpdate -and (!$live -or $status.state.power -eq 'online') -and
            (!$WaitForArchive -or $status.archive_available)) {
            if ($CheckUpdateId) {
                $probe = Invoke-RestMethod "$base/api/login?state" -UseBasicParsing
                if ($status.updates.update_id -notmatch '^[a-f0-9]{64}:[a-f0-9]{64}$' -or $probe.marker -ne $status.updates.update_id) {
                    throw 'Missing or inconsistent dashboard restart marker'
                }
                $updatedTo = if ($scenario -in 'normal','live') { $status.updates.current }
                if ($probe.updated_to -ne $updatedTo) { throw "Incorrect sign-in notice after $scenario" }
            }
            return $status
        }
        Start-Sleep -Milliseconds 100
    }
    throw "Restart timed out (update in history=$hasUpdate, power=$($status.state.power), archive available=$($status.archive_available))"
}

foreach ($scenario in $scenarios) {
    $live = $scenario -eq 'live'
    $loginBody = '{}'
    $root = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $root | Out-Null
    $exe = Join-Path $root 'wnc.exe'
    $helperPath = Join-Path $root 'wnc.previous.exe'
    $helper = $ack = $parent = $markerLock = $fixture = $null
    try {
        Copy-Item -LiteralPath $Previous -Destination $helperPath
        Copy-Item -LiteralPath $Previous -Destination $exe
        $staged = Join-Path $root 'staged.exe'
        if ($scenario -eq 'exit') { Copy-Item -LiteralPath "$env:SystemRoot\System32\whoami.exe" -Destination $staged }
        elseif ($scenario -eq 'hung') {
            'fn main() { std::thread::sleep(std::time::Duration::from_secs(120)); }' | Set-Content "$root/hung.rs" -Encoding ascii
            rustc "$root/hung.rs" -o $staged
            if ($LASTEXITCODE) { throw 'Cannot compile hung candidate fixture' }
        }
        else { Copy-Item -LiteralPath $Binary -Destination $staged }
        @('nut: {host: 127.0.0.1, port: 1, ups: test}', 'poll_seconds: 1', 'shutdown: {dry_run: true}') |
            Set-Content "$root/config.yaml" -Encoding ascii
        if ($live) {
            # The simulated UPS returns only stale data and mains power.
            # Both the first poll and the first secondary login must retry
            # within 15 seconds despite a 60-second polling interval.
            $start = [Diagnostics.ProcessStartInfo]::new('python')
            $start.UseShellExecute = $false
            $start.RedirectStandardOutput = $true
            $start.ArgumentList.Add("$PSScriptRoot/nut_fixture.py")
            $start.ArgumentList.Add('--update')
            $fixture = [Diagnostics.Process]::Start($start)
            $ready = $fixture.StandardOutput.ReadLineAsync()
            if (!$ready.Wait(10000) -or ![uint16]$ready.Result) { throw 'No loopback NUT fixture' }
            @("nut: {host: 127.0.0.1, port: $($ready.Result), ups: test, authenticate: true, secondary: true}",
              'poll_seconds: 60', 'shutdown: {dry_run: false}') | Set-Content "$root/config.yaml" -Encoding ascii
            $credentials = @('WNC_HOST=127.0.0.1','NUT_USERNAME=monitor','NUT_PASSWORD=fixture')
            $password = [guid]::NewGuid().ToString('N')
            $loginBody = @{password=$password} | ConvertTo-Json
            $credentials + "WNC_ADMIN_TOKEN=$password" | Set-Content "$root/.env" -Encoding ascii
        }
        $archive = "$root/config.yaml.sqlite3"
        if ($scenario -eq 'write-failure') {
            # An archive can pass the read-only check but fail the first write.
            @'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.executescript("""
        CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, PRIMARY KEY(source,at)) WITHOUT ROWID;
        CREATE TRIGGER blocked BEFORE INSERT ON samples BEGIN SELECT RAISE(FAIL, 'blocked'); END;
    """)
'@ | python - $archive
            if ($LASTEXITCODE) { throw 'Cannot seed archive' }
            & $staged --check
            if ($LASTEXITCODE) { throw 'Unexpected preflight failure' }
        }
        if ($scenario -ne 'no-lock') { New-Item "$root/config.yaml.lock" -ItemType File | Out-Null }
        $eventName = 'Global\WNC-Ready-' + [guid]::NewGuid().ToString('N')
        if ($scenario -eq 'busy-port') {
            $busy = [Net.Sockets.TcpListener]::new([Net.IPAddress]::Loopback, 0)
            $ack = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::ManualReset, $eventName)
            try {
                $busy.Start()
                $port = $busy.LocalEndpoint.Port
                $launch = "--no-window --port $port --ready-event $eventName"
                $client = Start-Process $exe -ArgumentList $launch -PassThru
                for ($i=0; $i -lt 100; $i++) {
                    $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
                    if ($log -match 'Dashboard unavailable on port') { break }
                    Start-Sleep -Milliseconds 100
                }
                if ($i -eq 100 -or !(Test-Path "$root/config.yaml.rollback")) { throw 'Backup exposed before bind' }
                $client.Kill()
                $client.WaitForExit()
                $client = Start-Process $exe -ArgumentList '--no-window --port 0' -PassThru
                for ($i=0; $i -lt 100; $i++) {
                    $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
                    if ($log -match 'Installs and history cleanup paused') { break }
                    Start-Sleep -Milliseconds 100
                }
                if ($i -eq 100) { throw 'Recovery state lost after interrupted startup' }
                $client.Kill()
                $client.WaitForExit()
                $client = Start-Process $exe -ArgumentList $launch -PassThru
                if (!$client.WaitForExit(15000) -or !$client.ExitCode -or $ack.WaitOne(0)) { throw 'Busy dashboard did not reject startup' }
                if (!(Select-String -Path "$root/monitor.log" -SimpleMatch 'Update startup rejected: Cannot bind dashboard port')) {
                    throw 'Missing busy port diagnostic'
                }
            } finally { $busy.Stop() }
            continue
        }
        if ($scenario -eq 'lost-helper') {
            'invalid: [' | Set-Content "$root/hooks.yaml" -Encoding ascii
            # No process owns the event any more. A healthy candidate is the
            # only monitor left and must keep serving the dashboard.
            [IO.File]::WriteAllText("$root/config.yaml.update", [string]([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - 5000))
            $launch = "--no-window --port 0 --ready-event $eventName"
            foreach ($attempt in 1,2) {
                $client = Start-Process $exe -ArgumentList $launch -PassThru
                for ($i=0; $i -lt 150; $i++) {
                    if ($client.HasExited) { throw 'Monitor exited with the helper' }
                    $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
                    if ($log -match 'Dashboard listening on (http://127\.0\.0\.1:\d+)/') { break }
                    Start-Sleep -Milliseconds 100
                }
                if ($i -eq 150) { throw 'Missing helper recovery failed' }
                $base = $Matches[1]
                $token = (Invoke-RestMethod "$base/api/login" -Method Put -ContentType application/json -Body '{}').token
                if (!$token) { throw 'Lost dashboard access when helper exited' }
                $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $token"}
                if (!$status.updates.install_paused -or [IO.File]::ReadAllText("$root/config.yaml.rollback") -ne $status.updates.current) {
                    throw 'Could overwrite the recovery binary'
                }
                if ($attempt -eq 1) {
                    if (!$log.Contains('Update helper disappeared')) { throw 'Missing helper diagnostic' }
                    $client.Kill()
                    $client.WaitForExit()
                    Remove-Item "$root/monitor.log"
                    $launch = '--no-window --port 0'
                }
            }
            continue
        }
        $ack = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::ManualReset, $eventName)
        if ($scenario -in 'unconfirmed','late-acceptance') {
            # Simulate a helper that is slow or never acknowledges the signal.
            [IO.File]::WriteAllText("$root/config.yaml.update", [string]([DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - 5000))
            $client = Start-Process $staged -ArgumentList "--no-window --port 0 --ready-event $eventName" -PassThru
            try {
                if (!$ack.WaitOne(15000)) { throw 'Missing startup signal' }
                if ($scenario -eq 'late-acceptance') {
                    Start-Sleep -Milliseconds 2500
                    Remove-Item "$root/config.yaml.rollback"
                    $status = Get-RestartStatus $root $loginBody $false
                    if ($status.updates.install_paused) { throw 'Missed a delayed helper acknowledgement' }
                    continue
                }
                for ($i=0; $i -lt 80; $i++) {
                    $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
                    if ($log -match 'Dashboard listening on') { break }
                    Start-Sleep -Milliseconds 100
                }
                if ($i -eq 80 -or !$log.Contains('Update acceptance not confirmed') -or !(Test-Path "$root/config.yaml.rollback")) {
                    throw 'Candidate cleared recovery without helper acceptance'
                }
            } finally {
                if (!$client.HasExited) { $client.Kill(); $client.WaitForExit() }
            }
            continue
        }
        $parent = Start-Process powershell.exe -ArgumentList '-NoProfile -Command "Start-Sleep -Seconds 60"' -PassThru -NoNewWindow
        $info = [Diagnostics.ProcessStartInfo]::new($helperPath)
        $info.UseShellExecute = $false
        $info.RedirectStandardInput = $true
        $info.Arguments = '--finish-update "{0}" --no-window --port 0' -f $staged
        $info.EnvironmentVariables['WNC_HELPER_READY'] = $eventName
        $info.EnvironmentVariables['WNC_HELPER_PARENT'] = [string]$parent.Id
        $info.EnvironmentVariables['WNC_CANDIDATE_VERSION'] = '0.9999.1'
        if ($scenario -eq 'locked-marker') {
            [IO.File]::WriteAllText("$root/config.yaml.rollback", '0.9999.0')
            $markerLock = [IO.File]::OpenRead("$root/config.yaml.rollback")
        }
        if ($scenario -eq 'locked-exe') {
            [IO.File]::WriteAllText("$root/config.yaml.rollback", '0.9999.0')
            $markerLock = [IO.File]::OpenRead($exe)
        }
        $helper = [Diagnostics.Process]::Start($info)
        if ($scenario -in 'no-lock','locked-marker') {
            if (!$helper.WaitForExit(10000) -or !$helper.ExitCode -or $ack.WaitOne(0)) { throw 'Helper acknowledged a failed preflight' }
            if ($scenario -eq 'locked-marker' -and
                ($parent.HasExited -or !(Test-Path $staged) -or [IO.File]::ReadAllText("$root/config.yaml.rollback") -ne '0.9999.0')) {
                throw 'Locked rollback marker did not preserve the old process and recovery state'
            }
            continue
        }
        if (!$ack.WaitOne(10000)) { throw 'Helper did not acknowledge readiness' }
        if ($scenario -eq 'cancel') {
            $helper.StandardInput.Close()
            if (!$helper.WaitForExit(10000) -or !$helper.ExitCode -or !(Test-Path $staged)) { throw 'Cancelled handoff replaced the monitor' }
            if (Test-Path "$root/config.yaml.rollback") { throw 'Cancelled handoff left a rejection' }
            continue
        }
        $gapStart = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - 5000
        [IO.File]::WriteAllText("$root/config.yaml.update", [string]$gapStart)
        $pipe = $helper.StandardInput.BaseStream
        $pipe.Write([BitConverter]::GetBytes([long]$gapStart),0,8)
        $pipe.Flush()
        if ($helper.WaitForExit(200) -or !(Test-Path $staged)) { throw 'Helper did not wait for parent exit' }
        if ($scenario -eq 'normal' -and $Previous -eq $Binary) {
            # Allow reads but block deletion through the first saved poll.
            $markerLock = [IO.File]::OpenRead("$root/config.yaml.rollback")
        }
        $parent.Kill()
        $parent.WaitForExit()
        if ($scenario -eq 'normal' -and $markerLock) {
            for ($i=0; $i -lt 150 -and (Test-Path "$root/config.yaml.update"); $i++) { Start-Sleep -Milliseconds 50 }
            Start-Sleep -Milliseconds 300
            $markerLock.Dispose()
            $markerLock = $null
        }
        if (!$helper.WaitForExit(45000) -or $helper.ExitCode) { throw "Restart helper failed (scenario=$scenario)" }
        if ((Test-Path "$root/config.yaml.rollback") -ne ($scenario -notin 'normal','live')) { throw "Wrong rollback decision ($scenario)" }
        if ($scenario -eq 'locked-exe' -and [IO.File]::ReadAllText("$root/config.yaml.rollback") -ne '0.9999.0') {
            throw 'Blocked replacement incorrectly rejected an untried release'
        }
        if ($scenario -eq 'write-failure') {
            if (!(Test-Path "$root/config.yaml.update")) { throw 'Lost the pending update gap' }
            # The original monitor must resume even if the fault is still present.
            python -c "import sqlite3, sys; sqlite3.connect(sys.argv[1]).execute('DROP TRIGGER blocked')" $archive
            if ($LASTEXITCODE) { throw 'Cannot restore archive writes' }
        }
        for ($i=0; $i -lt 100 -and (Test-Path "$root/config.yaml.update"); $i++) { Start-Sleep -Milliseconds 100 }
        if (Test-Path "$root/config.yaml.update") { throw 'Update gap was not persisted' }
        $expected = if ($scenario -in 'normal','live') { $Binary } else { $Previous }
        if ((Get-FileHash $exe).Hash -ne (Get-FileHash $expected).Hash) { throw 'Wrong binary after restart' }
        $status = Get-RestartStatus $root $loginBody $live -CheckUpdateId:($expected -eq $Binary)
        if ($scenario -eq 'normal' -and $status.updates.install_paused) { throw 'Transient lock prevented acceptance' }
        if ($status.dry_run -eq $live -or $status.history[0].update -ne $gapStart) { throw "Wrong mode or missing gap ($scenario)" }
        if ($live -and ($status.history[0].power -ne 'unknown' -or $status.state.power -ne 'online' -or
            $status.registration -ne 'Registered' -or $status.updates.install_paused -or
            (Get-Content "$root/monitor.log" -Raw) -notmatch '(?s)Secondary: Registered.*Dashboard listening on')) {
            throw 'Live upgrade did not recover telemetry and register before acceptance'
        }
        if ($live -and $Previous -ne $Binary) {
            # Reopen the candidate's files with the published binary, without the seed password.
            Get-Process -Name wnc | Where-Object { $_.Path -eq $exe } |
                ForEach-Object { $_.Kill(); $_.WaitForExit() }
            Remove-Item "$root/monitor.log"
            $credentials | Set-Content "$root/.env" -Encoding ascii
            $client = Start-Process $helperPath -ArgumentList '--no-window --port 0' -PassThru
            try {
                # v0.2.222 exposes history before its first archive write completes.
                $restored = Get-RestartStatus $root $loginBody $live -WaitForArchive
                if ($restored.updates.current -ne '0.2.222' -or $restored.history[0].update -ne $gapStart -or $restored.dry_run) {
                    throw 'Published monitor could not reopen the upgraded data'
                }
                # v0.2.222 validates the staged executable while still running.
                # Losing the credential store must stop the update before handoff.
                $check = '--check --config "{0}" --port 0' -f "$root/config.yaml"
                $db = "$root/config.yaml.auth.sqlite3"
                Move-Item $db "$db.saved"
                $probe = Start-Process $exe -ArgumentList $check -PassThru -Wait -NoNewWindow
                if (!$probe.ExitCode -or (Test-Path $db) -or $client.HasExited) {
                    throw 'Staged check did not protect the published monitor after credential loss'
                }
                Move-Item "$db.saved" $db
                $probe = Start-Process $exe -ArgumentList $check -PassThru -Wait -NoNewWindow
                if ($probe.ExitCode) { throw 'Restoring saved credentials did not unblock validation' }
            } finally {
                if (!$client.HasExited) { $client.Kill(); $client.WaitForExit() }
            }
        }
    } finally {
        if ($markerLock) { $markerLock.Dispose() }
        if ($helper -and !$helper.HasExited) { $helper.Kill(); $helper.WaitForExit() }
        if ($ack) { $ack.Dispose() }
        if ($parent -and !$parent.HasExited) { $parent.Kill(); $parent.WaitForExit() }
        Get-Process -Name wnc -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } |
            ForEach-Object { $_.Kill(); $_.WaitForExit() }
        if ($fixture -and !$fixture.HasExited) { $fixture.Kill(); $fixture.WaitForExit() }
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
