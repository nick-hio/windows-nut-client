# Windows NUT Client

Install the Windows x64 executable on each PC you want to protect. Each copy reads a Network UPS Tools (NUT) server and can shut down only the PC running it. Multiple PCs can use the same UPS and choose their own thresholds. Keep the NUT server and network available throughout the outage.

## Run on Windows

Download and extract **windows-nut-client-x64** from a trusted [successful push to main](https://github.com/nick-hio/windows-nut-client/actions/workflows/windows.yml?query=branch%3Amain+event%3Apush), or [build from source](#development). Use a private, writable folder. Anyone who can modify the executable or configuration, or read the admin token, can control shutdown.

Choose one way to start the monitor.

- **Run directly** with `.\target\release\windows-nut-client.exe`. You can move the executable by itself. Keep the process running. Closing the console stops monitoring.
- **Run at boot** from a trusted copy of the extracted package. Open Windows PowerShell as administrator and run `powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\InstallMonitor.ps1`. This copies only the executable into a new `%ProgramFiles%\WindowsNUTClient` folder and starts the `WindowsNUTMonitor` task as SYSTEM. It runs before sign-in, can start on battery and continues on battery. The installed copy starts with fresh settings. Append `-Port 8081` to use another port. The installer checks that the installed executable serves the API before reporting success.

With no existing settings or environment overrides, the first launch creates `config.yaml` and a random `WNC_ADMIN_TOKEN` in `.env` beside the running executable. Read that file as administrator for the boot installation. Keep the token private.

1. Open [the dashboard](http://127.0.0.1:8080/) and enter the token value.
2. Open **Configuration**, set `nut.host` and `nut.ups`, and save. Verify the UPS status and readings. Keep the server and network path powered throughout outages.
3. Use **Edit rules** to test your thresholds in **Dry run**. For the boot task, verify startup after both a restart and a cold power-on. Check that the account running the monitor can shut down the PC.
4. For unattended operation, review [loss of contact and forced app closure](CONFIGURATION.md#unattended-operation). Both are off by default. Open apps and signed-in users can block shutdown. Forced closure can discard unsaved work.
5. Save your work before clearing **Dry run**. A live rule can shut down Windows immediately if its condition already applies.

Use **Time zone** to change the **Updated** timestamp. This preference stays in your browser.

Run `.\windows-nut-client.exe --config "$env:LOCALAPPDATA\WindowsNUTClient\config.yaml" --port 8081` for a custom path or port. The parent folder must exist. Use `--check` to validate existing settings and credentials without writing files or starting the monitor. The monitor locks a separate `.lock` file to prevent a second instance using the same configuration. Direct file edits require a restart.

If the dashboard port becomes unavailable at boot, UPS monitoring and local shutdown continue. The monitor retries every three seconds. The dashboard and power API are unavailable until the listener starts. Verify the port owner before entering credentials. Check `monitor.log` beside the YAML for startup, UPS and shutdown events. The log rotates at 1 MiB and keeps one previous file. The monitor can skip log entries if the disk stalls. If the dashboard loses contact with the monitor, sign in again to resume any open edits in the same tab. Reloading the page discards unsaved changes.

### Upgrade or remove the boot task

Upgrade while on mains power. Stop `WindowsNUTMonitor` with `Stop-ScheduledTask` as administrator. Wait for it to stop. Back up the installation folder privately. Replace only `windows-nut-client.exe` in `%ProgramFiles%\WindowsNUTClient` with the trusted build. Run `.\windows-nut-client.exe --check` there. After validation, run `Start-ScheduledTask WindowsNUTMonitor` and verify current readings. If startup fails, stop the task and restore the backup.

To remove the boot task, run `Stop-ScheduledTask WindowsNUTMonitor` then `Unregister-ScheduledTask WindowsNUTMonitor` as administrator. Back up your settings before removing the installed folder.

## Read UPS power from another app

Any local process can call `GET http://127.0.0.1:8080/api/power` without credentials. The server listens only on IPv4 loopback and accepts HTTP host names `127.0.0.1` and `localhost`. Reads return the cached sample without polling NUT. Keep this route off remote proxies. Dashboard status and configuration still require the admin token.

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

`power` is `online`, `on_battery`, `low_battery`, `calibrating`, `forced_shutdown` or `unknown`. Unavailable metrics are null. On startup, failed polls or samples older than `poll_seconds + 8` seconds, the API returns HTTP 200 with `unknown` and null readings. Treat connection failures as unknown too. Check the UTC `sampled_at` if your app needs a shorter freshness limit.

## Configure this PC

**Configuration** edits the full [YAML file](CONFIGURATION.md). **Edit rules** changes this PC’s shutdown settings. It rewrites the YAML and removes comments. Both editors validate the settings, append `.bak` to the original filename for the backup and restart monitoring.

## Migrate from an older installation

Earlier versions used a `machines` section. This version rejects those files. It never converts a remote shutdown rule into a live local one.

1. Back up your existing configuration and credentials. Set up the new monitor in dry run on each PC while mains power is available.
2. Start with [config.example.yaml](config.example.yaml). Copy the connection settings into `nut` and only this PC’s thresholds and delay into `shutdown`. Keep `dry_run: true`. Use `true` and `false` for YAML booleans.
3. Keep the new admin token on each PC. If NUT requires authentication, add its credentials as literal `KEY=value` lines in `.env`. Remove Compose quoting and inline comments. Omit agent tokens, SSH settings and keys.
4. For the boot installation, edit the files in `%ProgramFiles%\WindowsNUTClient` as administrator. Stop `WindowsNUTMonitor` before replacing files. Run `.\windows-nut-client.exe --check` in that folder, restart the task and verify the readings. For a direct installation, follow the same steps beside the executable and restart it.
5. Switch scripts that read the old state file to the [local power API](#read-ups-power-from-another-app). Remove the old PowerShell task with its installed `Uninstall.ps1`. Disable the corresponding rules on the old controller. Once all PCs have migrated, stop the old container and disable automatic restart. Check that only one controller can shut down each PC before you enable live rules.

## Development

Use stable Rust with the Windows x64 MSVC toolchain and C++ build tools. Build from the repository root so Cargo uses the static Visual C++ runtime settings in `.cargo/config.toml`. Run these checks in PowerShell 7. Node checks the dashboard script. Python 3 runs only the simulated UPS.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --check client/static/app.js
node --test tests/dashboard.mjs
cargo build --locked --release
cargo build --locked --features test-recorder
.\tests\integration.ps1 .\target\debug\windows-nut-client.exe
```

The integration test requires the debug build with `test-recorder`. This build replaces Windows shutdown with a file recorder and requires `--record-shutdown`. Never install it for protection. The test simulates a UPS and checks both dry run and live rules. It covers credentials, configuration saves, port conflicts, power transitions, invalid and stalled replies, and restart recovery. Rust tests use mock commands for live shutdown decisions. Windows CI also tests the scheduled task on a disposable runner and checks runtime linkage. Only pushes to main publish the installation package.
