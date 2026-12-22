# Windows NUT Client

Monitor a UPS through a Network UPS Tools (NUT) server. Each Windows PC can use its own shutdown rules, even when several PCs share one UPS. The client can shut down only the PC running it.

![Overview with simulated UPS readings, a 12-minute outage and power restored](docs/overview.png)

## Run on Windows

Download **windows-nut-client-x64** from a [successful push to main](https://github.com/nick-hio/windows-nut-client/actions/workflows/windows.yml?query=branch%3Amain+event%3Apush). For changes still on `dev`, [build that branch from source](#development).

Extract the package to a private, writable folder. Protect the executable, settings and admin token. Anyone who can change the files or read the token can control shutdown.

Choose **one** way to run the monitor on each PC.

### Start at system startup

Use the scheduled task to monitor the UPS before sign-in and after sign-out. It can start and keep running on battery. It has no desktop window or tray icon.

Open Windows PowerShell as administrator in the extracted folder. Run the installer below. To change the dashboard port, append `-Port 8081`.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\InstallMonitor.ps1
```

The installer copies the executable to a new `%ProgramFiles%\WindowsNUTClient` folder. It starts `WindowsNUTMonitor` as SYSTEM with fresh settings and checks the local power API.

### Run while signed in

Open `target\release\windows-nut-client.exe` and select **Open dashboard**. You can also move the executable to a private, writable folder before launch.

- Closing the app window keeps monitoring active by default. Click the lightning bolt in the notification area to reopen it.
- To stop monitoring, right-click the icon and choose **Exit**. Check **Show hidden icons** if needed.
- To stop on window close, open **Preferences**. Turn off **Keep monitoring when the window closes** and select **Save changes**.

Closing a browser tab leaves the monitor running. Signing out of Windows stops a direct launch.

## Connect to your UPS

On first launch, the monitor creates `config.yaml` beside the running executable. It generates a random admin token in `.env` unless you already supplied the file or token. For the scheduled task, open `%ProgramFiles%\WindowsNUTClient\.env` as administrator.

If NUT requires a login, add `NUT_USERNAME` and `NUT_PASSWORD` to `.env` and restart the monitor. Use a trusted network or tunnel. NUT credentials travel in plain text.

1. Open the [local dashboard](http://127.0.0.1:8080/). Use your chosen port if you changed it.
2. Paste the value after `WNC_ADMIN_TOKEN=` into **Admin token**. Select **Open dashboard**.
3. Open **Configuration**. Enter the **NUT server** address and **UPS name**.
4. Check the port (default `3493`) and poll interval (default 5 seconds). Turn on **Authentication** if required.
5. Select **Test connection**. This reads the UPS once with the proposed settings. It leaves the saved configuration and running monitor unchanged.
6. After **Connection successful**, select **Save changes**. Check the readings on **Overview**.

![Configuration showing a successful connection test and the saved YAML for a simulated UPS](docs/configuration.png)

## Set shutdown rules

Select **Edit rules** under **This PC**. Leave **Dry run** on while testing. When a rule triggers shutdown, you’ll see **Would shut down**. The PC stays on.

With the initial settings, either threshold starts a 60-second delay while the UPS runs on battery.

| Rule | Initial threshold |
| --- | --- |
| Battery at or below | 25% |
| Runtime at or below | 5 minutes |
| Time on battery | Off |

Choose minutes or seconds for runtime and time on battery. Select **Save changes** and check the rule summary under **This PC**.

<img src="docs/rules.png" width="540" alt="Edit rules with Dry run on, a 25% charge threshold, 5 minutes of runtime and a 60-second delay" />

### Before you turn off Dry run

- Keep the NUT server and network powered during outages.
- For the scheduled task, verify monitoring after a restart and a cold start.
- Check that the monitor account can shut down Windows. Open apps or signed-in users can block shutdown.
- Review [unattended operation](CONFIGURATION.md#unattended-operation). **Lost contact on battery** bypasses the delay. **Force apps to close** can discard unsaved work. Both are off by default.

**Save your work first.** Turning off **Dry run** and saving can shut down Windows immediately. A rule may already apply.

Low battery while on battery (`OB LB`) and forced shutdown (`FSD`) bypass the normal thresholds and delay. See [urgent requests and retries](CONFIGURATION.md#urgent-requests-and-retries).

## Review power history

On **Overview**, choose **15 min**, **1 hour**, **6 hours** or **24 hours**. The range applies to both panels.

- **Power history** plots battery charge and UPS load. Shaded areas show time on battery.
- **Power events** lists the latest status changes, including when power returned.

The monitor keeps up to 24 hours of readings in memory. Restarting the app or changing the NUT connection clears history. Changing rules or the poll interval preserves it. History never drives shutdown decisions.

Change the time zone on **Overview**, or preview it in **Preferences** and select **Save changes**. The choice stays in this browser.

## Manage settings

**Configuration** shows the saved [YAML settings](CONFIGURATION.md). Use **Copy YAML** to copy them or **Edit YAML** to change the full file.

The monitor validates each configuration save and backs up the previous file as `config.yaml.bak`. Saving connection settings, rules or app preferences through the forms removes YAML comments. Use **Edit YAML** to keep comments.

Changing the NUT connection, poll interval or shutdown rules resets shutdown timers. Changes to the Windows app and local power API preferences take effect immediately and preserve timers. Restart the monitor after editing files directly.

## Read UPS power from another app

By default, any local process can read `GET http://127.0.0.1:8080/api/power` without a token. It returns the cached sample without polling NUT. Dashboard status and settings still require the admin token.

The server listens on IPv4 loopback and accepts the host names `127.0.0.1` and `localhost`. Keep this route off remote proxies.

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

`power` is `online`, `on_battery`, `low_battery`, `calibrating`, `forced_shutdown` or `unknown`. Missing metrics are null.

At startup or after a failed poll, the API returns HTTP 200 with `unknown` and null readings. The same applies to samples older than `poll_seconds + 8` seconds.

Treat connection failures as unknown too. Check the UTC `sampled_at` for a shorter freshness limit.

To disable access, turn off **Local power API** in **Preferences** and save. The endpoint returns HTTP 404. Monitoring and the dashboard keep working.

## Manage the monitor

### Command line

Run this example from the executable folder. Create the configuration folder first.

```powershell
.\windows-nut-client.exe --no-window --config "$env:LOCALAPPDATA\WindowsNUTClient\config.yaml" --port 8081
```

- `--no-window` skips the desktop window and tray icon. Keep the terminal open. Press Ctrl+C to stop.
- `--check` validates existing settings and credentials without writing files or starting the monitor.
- A separate `.lock` file prevents two monitors from using the same configuration.

### Troubleshooting

- **Dashboard unavailable at startup** — Monitoring and shutdown continue. The monitor retries the port every three seconds. Verify the port owner before entering the token. The power API also needs this port.
- **Dashboard disconnected** — Sign in again in the same tab to resume edits. Reloading discards unsaved changes.
- **Startup or shutdown errors** — Check `monitor.log` beside the YAML file. At 1 MiB, it rotates to `monitor.log.old`. A stalled disk can cause missed entries.

### Scheduled task

Run these commands as administrator.

| Action | PowerShell command |
| --- | --- |
| Stop now | `Stop-ScheduledTask WindowsNUTMonitor` |
| Start now | `Start-ScheduledTask WindowsNUTMonitor` |
| Disable automatic startup | `Disable-ScheduledTask WindowsNUTMonitor` |
| Enable automatic startup | `Enable-ScheduledTask WindowsNUTMonitor` |

Upgrade while the PC is on mains power.

1. Stop the task and wait for it to exit.
2. Back up `%ProgramFiles%\WindowsNUTClient` privately.
3. Replace only `windows-nut-client.exe` with a trusted build.
4. Run `.\windows-nut-client.exe --check` in the installation folder.
5. After validation, start the task and verify current readings. If startup fails, stop the task and restore the backup.

To remove the task, stop it and run `Unregister-ScheduledTask WindowsNUTMonitor`. Back up your settings before deleting the installation folder.

## Development

Use stable Rust with the Windows x64 MSVC toolchain and C++ build tools. Run commands from the repository root so Cargo uses the static runtime settings in `.cargo/config.toml`.

Build the executable in PowerShell 7.

```powershell
cargo build --locked --release
```

For the full checks, install Node.js for the dashboard tests and Python 3 for the simulated UPS.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --check client/static/app.js
node --check client/static/history.js
node --test tests/dashboard.mjs
cargo build --locked --features test-recorder
.\tests\integration.ps1 .\target\debug\windows-nut-client.exe
```

The integration test uses a simulated UPS. The `test-recorder` build requires `--record-shutdown` and records shutdown requests to a file. **Never install it for protection.**

To test the window and tray, sign in to Windows with Explorer running. Run `.\tests\desktop.ps1 .\target\release\windows-nut-client.exe`. It uses an isolated dry-run configuration.

Open pull requests against `dev`. Windows CI checks pull requests and pushes to `dev` and `main`. It also tests the scheduled task and runtime linkage. Only pushes to `main` publish the installation package.
