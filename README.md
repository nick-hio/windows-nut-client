# Windows NUT Client

Run one Windows x64 executable to monitor a Network UPS Tools (NUT) server, show UPS readings and shut down this PC during an outage. Docker, Python and a separate local agent are unnecessary. The dashboard and read-only power API share the same UPS sample.

![Dashboard showing UPS charge, runtime, load and three Windows machines](docs/screenshots/overview.png)

## Run on Windows

Download and extract **windows-nut-client-x64** from a trusted [successful push to main](https://github.com/nick-hio/windows-nut-client/actions/workflows/windows.yml?query=branch%3Amain+event%3Apush), or [build from source](#development). Use a private, writable folder. Anyone who can modify the executable or configuration, or read the admin token, can control shutdown.

Choose one way to start the monitor.

- **Run directly** with `.\target\release\windows-nut-client.exe`. You can move the executable by itself. Keep the process running. Closing the console stops monitoring.
- **Run at boot** from a trusted copy of the extracted package. Open Windows PowerShell as administrator and run `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\InstallMonitor.ps1`. This copies only the executable into a new `%ProgramFiles%\WindowsNUTClient` folder and starts the `WindowsNUTMonitor` task as SYSTEM. It runs before sign-in, can start on battery and continues on battery. The installed copy starts with fresh settings. Append `-Port 8081` to use another port. The installer checks that the installed executable serves the API before reporting success.

With no existing settings or environment overrides, the first launch creates `config.yaml` and a random `WNC_ADMIN_TOKEN` in `.env` beside the running executable. Read that file as administrator for the boot installation. Keep the token private.

1. Open [the dashboard](http://127.0.0.1:8080/) and enter the token value.
2. Open **Configuration**, set `nut.host` and `nut.ups`, and save. Verify the UPS status and readings. Keep the server and network path powered throughout outages.
3. Use **Edit rules** to test your thresholds in **Dry run**. Confirm startup after reboot if using the task. Check that the account running the monitor can shut down the PC.
4. Save your work before clearing **Dry run**. A live rule can shut down Windows immediately if its condition already applies.

Use **Time zone** to change the dates and times shown for **Updated** and **Last seen**. This preference stays in your browser.

Run `.\windows-nut-client.exe --config "$env:LOCALAPPDATA\WindowsNUTClient\config.yaml" --port 8081` for a custom path or port. The parent folder must exist. Use `--check` to validate existing settings and credentials without writing files or starting the monitor. The monitor locks a separate `.lock` file to prevent a second instance using the same configuration. Direct file edits require a restart.

If the dashboard port becomes unavailable at boot, local monitoring and SSH continue. The monitor retries every three seconds. PowerShell agents and the dashboard cannot connect until the listener starts. Verify the port owner before entering credentials. Check `monitor.log` beside the YAML for startup, UPS and shutdown events. The log rotates at 1 MiB and keeps one previous file.

### Upgrade or remove the boot task

Upgrade while on mains power. Stop `WindowsNUTMonitor` with `Stop-ScheduledTask` as administrator. Wait for it to stop. Back up the installation folder privately. Replace only `windows-nut-client.exe` in `%ProgramFiles%\WindowsNUTClient` with the trusted build. Run `.\windows-nut-client.exe --check` there. After validation, run `Start-ScheduledTask WindowsNUTMonitor` and verify current readings. If startup fails, stop the task and restore the backup.

To remove the boot task, run `Stop-ScheduledTask WindowsNUTMonitor` then `Unregister-ScheduledTask WindowsNUTMonitor` as administrator. Back up your settings before removing the installed folder.

## Read UPS power from another app

Any local process can call `GET http://127.0.0.1:8080/api/power` without credentials. The server listens only on IPv4 loopback. Reads never poll NUT or mark an agent as seen. Keep this route off remote proxies. Dashboard status and configuration still require the admin token.

```powershell
try {
    $ups = Invoke-RestMethod http://127.0.0.1:8080/api/power -TimeoutSec 2 -ErrorAction Stop
    $ups.power
} catch { 'unknown' }
```

```json
{
  "power": "on_battery",
  "status": "OB DISCHRG",
  "sampled_at": "2026-10-12T19:35:10Z",
  "battery_percent": 72,
  "runtime_seconds": 900,
  "load_percent": 31
}
```

`power` is `online`, `on_battery`, `low_battery`, `forced_shutdown` or `unknown`. Unavailable metrics are null. On startup, failed polls or samples older than `poll_seconds + 8` seconds, the API returns HTTP 200 with `unknown` and null readings. Treat connection failures as unknown too. Check the UTC `sampled_at` if your app needs a shorter freshness limit.

## Migrate from Docker

1. Back up your YAML, credentials and SSH keys. Stop the old container and disable automatic restart before switching.
2. Set every machine to dry run. Convert YAML booleans such as `yes` and `no` to `true` and `false`. Use literal `KEY=value` lines in `.env`. Remove Compose quoting and inline comments, and replace variable substitutions with the intended values.
3. For a direct run, copy the settings and `keys` beside the executable. For boot startup, install first, stop `WindowsNUTMonitor`, then copy `config.yaml`, `.env` and `keys` into `%ProgramFiles%\WindowsNUTClient` as administrator. Keep the directory private. The copied admin token replaces the generated one.
4. Check the NUT address from Windows and validate with `--check`. Start the executable or run `Start-ScheduledTask WindowsNUTMonitor`. Verify readings and agent connectivity before enabling live rules. Remote agents need a proxy on the monitor PC.

Existing `powershell` and `ssh` entries still work. For direct shutdown of the PC running the executable, change its method to `local` and retire the old local PowerShell task using its installed `Uninstall.ps1`. Update any scripts that read its state file to use the API first. Only PowerShell agents write a state file.

## Optional PowerShell agents

For another Windows PC, configure a `powershell` machine and matching token. Forward only its `/api/agent/<name>` endpoint through a trusted HTTPS reverse proxy that preserves Authorization. Run the agent installer on that PC from elevated Windows PowerShell and enter its machine token.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\Install.ps1 `
  -Machine office_pc -Server https://monitor.example.com
```

The agent polls every five seconds. The `WindowsNUTClient` task runs as SYSTEM at boot. The default install and state paths are `%ProgramData%\WindowsNUTClient` and its `state` subfolder. Use `-InstallDirectory` and `-StateDirectory` for fresh NTFS directories under trusted parents. Local users can read the state. Run the installed `Uninstall.ps1` as administrator to remove the agent task and credentials.

## Read the state file

The agent replaces `state.json` on each poll. Scripts need no network access or tokens. Read the file by path each time. Treat missing, unreadable, unknown or stale data as unavailable.

```powershell
$file = "$env:ProgramData\WindowsNUTClient\state\state.json"
$power = 'unknown'
try {
    $state = Get-Content -LiteralPath $file -Raw -ErrorAction Stop | ConvertFrom-Json -ErrorAction Stop
    $age = [DateTimeOffset]::UtcNow - [DateTimeOffset]$state.updated_at
    if ($age.TotalSeconds -ge 0 -and $age.TotalSeconds -lt 20) { $power = $state.power }
} catch { $power = 'unknown' }
$power
```

During replacement, Windows can briefly report a missing file or sharing violation (error 32). This can affect both PowerShell `Get-Content` and .NET `File.ReadAllText`. Treat the state as unknown until the next successful read.

| Field | Meaning |
| --- | --- |
| `power` | `online`, `on_battery`, `low_battery`, `forced_shutdown` or `unknown` |
| `updated_at` | UTC timestamp of the Windows write |
| `sampled_at`, `status` | UTC sample time and NUT status flags when available |
| `battery_percent`, `runtime_seconds`, `load_percent` | UPS readings, null or absent when unavailable |
| `action`, `remaining_seconds` | `idle`, `pending`, `dry_run` or `shutdown`, plus the latest countdown when available |

Loss of the API or UPS connection produces `unknown` and no shutdown request. A stopped task leaves its last file in place. Check `sampled_at` too if the age of the UPS reading matters.

## Configuration and multiple machines

**Set the monitor PC to shut down last.** It can only coordinate remote rules that trigger while it is running. See the [YAML reference](CONFIGURATION.md) for every property, timing, credentials and a mixed local, PowerShell and SSH example.

**Configuration** edits the full YAML. **Edit rules** changes one machine and rewrites the YAML with normalized formatting, removing comments. Both validate before saving, keep the previous file in `config.yaml.bak` and restart monitoring.

<img src="docs/screenshots/shutdown-rules.png" width="640" alt="Shutdown rules for a desktop with battery and runtime thresholds, a 30-second delay and dry run enabled">

## Development

Use stable Rust with the Windows x64 MSVC toolchain and C++ build tools. Build from the repository root so Cargo uses the static Visual C++ runtime settings in `.cargo/config.toml`. From the repository root, run the checks below in PowerShell 7. Node checks the dashboard script. Python 3 runs only the simulated UPS.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --check client/static/app.js
cargo build --locked --release
.\tests\agent.ps1
.\tests\integration.ps1 .\target\release\windows-nut-client.exe
```

The integration test starts a temporary monitor, two test agents and a simulated UPS. It checks authentication, config saves, power transitions, invalid and stalled replies, and restart recovery. Local rules stay in dry run and test agents record shutdown requests. Windows CI also tests the scheduled tasks on a disposable runner and checks the runtime linkage. Only pushes to main publish the installation package.
