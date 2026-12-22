# Windows NUT Client

Install the Windows x64 executable on each PC you want to protect. Each copy reads a Network UPS Tools (NUT) server and can shut down only the PC running it. Multiple PCs can use the same UPS and choose their own thresholds. Keep the NUT server and network available throughout the outage.

![Dashboard with simulated online UPS readings and dry run enabled](docs/overview.png)

## Run on Windows

Download and extract **windows-nut-client-x64** from a trusted [successful push to main](https://github.com/nick-hio/windows-nut-client/actions/workflows/windows.yml?query=branch%3Amain+event%3Apush), or [build from source](#development). Use a private, writable folder. Anyone who can modify the executable or configuration, or read the admin token, can control shutdown.

Choose **one** way to run the monitor on each PC.

### Start at system startup

For continuous protection, install the scheduled task. From the extracted package, run this command in Windows PowerShell as administrator.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\InstallMonitor.ps1
```

The installer copies the executable to a new `%ProgramFiles%\WindowsNUTClient` folder with fresh settings. It starts `WindowsNUTMonitor` as SYSTEM and checks the power API. Append `-Port 8081` to choose another port.

The task runs before sign-in, can start on battery and keeps running on battery. It has no desktop window or tray icon. Use the browser dashboard to manage it. To turn automatic startup off or back on, run `Disable-ScheduledTask WindowsNUTMonitor` or `Enable-ScheduledTask WindowsNUTMonitor` as administrator. Use `Stop-ScheduledTask` or `Start-ScheduledTask` with the same task name to stop or start it now.

### Run while signed in

Open `target\release\windows-nut-client.exe` and select **Open dashboard**. You can move the executable by itself to a private, writable folder.

- Closing the Windows app window keeps monitoring active by default. Click the lightning bolt in the taskbar notification area to restore the window.
- To stop monitoring, right-click the tray icon and choose **Exit**. The icon may be under **Show hidden icons**.
- To stop monitoring when you close the window, clear **Keep running when the Windows app window closes** in **Preferences**. Closing a browser tab never stops monitoring. Signing out of Windows stops a direct launch.

### Set up the monitor

With no existing settings or environment overrides, the first launch creates `config.yaml` and a random `WNC_ADMIN_TOKEN` in `.env` beside the running executable. Read that file as administrator for the boot installation. Keep the token private.

1. Open [the dashboard](http://127.0.0.1:8080/) and enter the token value.
2. Open **Configuration**, set `nut.host` and `nut.ups`, and save. Verify the UPS status and readings. Keep the server and network path powered throughout outages.
3. Use **Edit rules** to test your thresholds in **Dry run**. For the boot task, verify startup after both a restart and a cold power-on. Check that the account running the monitor can shut down the PC.
4. For unattended operation, review [loss of contact and forced app closure](CONFIGURATION.md#unattended-operation). Both are off by default. Open apps and signed-in users can block shutdown. Forced closure can discard unsaved work.
5. Save your work before clearing **Dry run**. A live rule can shut down Windows immediately if its condition already applies.

<img src="docs/rules.png" width="540" alt="Shutdown rules with battery and runtime thresholds in dry run" />

Use **Time zone** to change the **Updated** timestamp. This preference stays in your browser.

From a terminal, add `--no-window` to keep the monitor attached to the console. Press Ctrl+C to stop it. Without this option the monitor detaches from the console and the shell may wait until you choose **Exit**.

Run `.\windows-nut-client.exe --no-window --config "$env:LOCALAPPDATA\WindowsNUTClient\config.yaml" --port 8081` for a custom path or port. The parent folder must exist. Use `--check` to validate existing settings and credentials without writing files or starting the monitor. The monitor locks a separate `.lock` file to prevent a second instance using the same configuration. Direct file edits require a restart.

If the dashboard port becomes unavailable at boot, UPS monitoring and local shutdown continue. The monitor retries every three seconds. The dashboard and power API are unavailable until the listener starts. Verify the port owner before entering credentials. Check `monitor.log` beside the YAML for startup, UPS and shutdown events. The log rotates at 1 MiB and keeps one previous file. The monitor can skip log entries if the disk stalls. If the dashboard loses contact with the monitor, sign in again to resume any open edits in the same tab. Reloading the page discards unsaved changes.

### Upgrade or remove the boot task

Upgrade while on mains power. Stop `WindowsNUTMonitor` with `Stop-ScheduledTask` as administrator. Wait for it to stop. Back up the installation folder privately. Replace only `windows-nut-client.exe` in `%ProgramFiles%\WindowsNUTClient` with the trusted build. Run `.\windows-nut-client.exe --check` there. After validation, run `Start-ScheduledTask WindowsNUTMonitor` and verify current readings. If startup fails, stop the task and restore the backup.

To remove the boot task, run `Stop-ScheduledTask WindowsNUTMonitor` then `Unregister-ScheduledTask WindowsNUTMonitor` as administrator. Back up your settings before removing the installed folder.

## Read UPS power from another app

In **Preferences**, clear **Enable local power API** to disable `/api/power`. The endpoint then returns HTTP 404. Monitoring and the authenticated dashboard keep working.

By default, any local process can call `GET http://127.0.0.1:8080/api/power` without credentials. The server listens only on IPv4 loopback and accepts HTTP host names `127.0.0.1` and `localhost`. Reads return the cached sample without polling NUT. Keep this route off remote proxies. Dashboard status and configuration still require the admin token.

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

**Configuration** edits the full [YAML file](CONFIGURATION.md). **Edit rules** changes this PC’s shutdown settings. **Preferences** controls the Windows app window and local power API. The last two editors rewrite the YAML and remove comments. Each save validates the settings and appends `.bak` to the original filename for the backup. Changes to the NUT connection, polling interval or shutdown rules restart monitoring and reset timers. Changes to preferences take effect immediately without resetting timers.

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

To test the window and tray on a signed-in Windows desktop with Explorer, run `.\tests\desktop.ps1 .\target\release\windows-nut-client.exe`. It uses an isolated dry-run configuration.

The integration test requires the debug build with `test-recorder`. This build replaces Windows shutdown with a file recorder and requires `--record-shutdown`. Never install it for protection. The test simulates a UPS and checks both dry run and live rules. It covers credentials, configuration saves, port conflicts, power transitions, invalid and stalled replies, and restart recovery. Rust tests use mock commands for live shutdown decisions. Windows CI also tests the scheduled task on a disposable runner and checks runtime linkage. Only pushes to main publish the installation package.
