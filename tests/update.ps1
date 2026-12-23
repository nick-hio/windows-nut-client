# Exercise the real restart helper with two isolated dry-run executables.
param([Parameter(Mandatory)][string]$Binary)
$ErrorActionPreference = 'Stop'
foreach ($scenario in 'normal','exit','hung') {
    $root = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path $root | Out-Null
    $exe = Join-Path $root 'wnc.exe'
    $previous = Join-Path $root 'wnc.previous.exe'
    $helper = $null
    try {
        Copy-Item -LiteralPath $Binary -Destination $previous
        Copy-Item -LiteralPath $Binary -Destination $exe
        $staged = Join-Path $root 'staged.exe'
        if ($scenario -eq 'exit') { Copy-Item -LiteralPath "$env:SystemRoot\System32\whoami.exe" -Destination $staged }
        elseif ($scenario -eq 'hung') {
            'fn main() { std::thread::sleep(std::time::Duration::from_secs(120)); }' | Set-Content "$root/hung.rs" -Encoding ascii
            rustc "$root/hung.rs" -o $staged
            if ($LASTEXITCODE) { throw 'Cannot compile hung candidate fixture' }
        }
        else { Copy-Item -LiteralPath $Binary -Destination $staged }
        @('nut: {host: 127.0.0.1, port: 1, ups: test}', 'shutdown: {dry_run: true}') |
            Set-Content "$root/config.yaml" -Encoding ascii
        New-Item "$root/config.yaml.lock" -ItemType File | Out-Null
        $gapStart = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds() - 5000
        [IO.File]::WriteAllText("$root/config.yaml.update", [string]$gapStart)
        $helper = Start-Process $previous -ArgumentList ('--finish-update "{0}" --no-window --port 0' -f $staged) -PassThru
        if (!$helper.WaitForExit(45000) -or $helper.ExitCode) { throw "Restart helper failed (scenario=$scenario)" }
        for ($i=0; $i -lt 100 -and (Test-Path "$root/config.yaml.update"); $i++) { Start-Sleep -Milliseconds 100 }
        if (Test-Path "$root/config.yaml.update") { throw 'Update gap was not persisted' }
        if ((Get-FileHash $exe).Hash -ne (Get-FileHash $Binary).Hash) { throw 'Wrong binary after restart' }
        for ($i=0; $i -lt 60; $i++) {
            $log = Get-Content "$root/monitor.log" -Raw -ErrorAction SilentlyContinue
            if ($log -match 'Dashboard listening on (http://127\.0\.0\.1:\d+)/') { break }
            Start-Sleep -Milliseconds 100
        }
        if ($i -eq 60) { throw 'No listener' }
        $base = $Matches[1]
        $token = (Get-Content "$root/.env" -Raw).Trim().Split('=')[1]
        for ($i=0; $i -lt 60; $i++) {
            $status = Invoke-RestMethod "$base/api/status" -Headers @{Authorization="Bearer $token"}
            if ($status.history.Count -and $status.history[0].update) { break }
            Start-Sleep -Milliseconds 100
        }
        if (!$status.dry_run -or $status.history[0].update -ne $gapStart) { throw 'Missing update gap in dry run' }
    } finally {
        if ($helper -and !$helper.HasExited) { $helper.Kill(); $helper.WaitForExit() }
        Get-Process -Name wnc -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } |
            ForEach-Object { $_.Kill(); $_.WaitForExit() }
        Remove-Item -LiteralPath $root -Recurse -Force
    }
}
