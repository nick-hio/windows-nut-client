# Windows NUT Client

Monitor multiple UPS devices through Network UPS Tools (NUT). Each Windows PC can use its own shutdown rules, even when several PCs share one UPS. Each client controls only its own PC.

![Overview with the UPS protecting this PC and three simulated monitors](docs/overview.png)

## Run on Windows

Download **windows-nut-client-x64.zip** from the [latest release](https://github.com/nick-hio/windows-nut-client/releases/latest). For changes still on `dev`, [build that branch from source](#development).

Extract the package to a private, writable folder. Protect the executable, settings and credentials. Anyone with dashboard access can control shutdown.

Choose **one** way to run the monitor on each PC.

### Start at system startup

Use the Windows service to monitor the UPS before sign-in and after sign-out. It can start and keep running on battery. It has no desktop window or tray icon.

To switch from the desktop app, save your changes and connect to mains power. Select **Run unattended** in the Windows controller and approve the administrator prompt. If WNC is checking backups, it waits up to six seconds before requesting elevation. Select **Cancel install** to stop the wait. Live monitoring requires a fresh online UPS reading and no pending power action at the start and end of the switch. WNC starts the service in standby. The service checks settings and live UPS access as SYSTEM before the desktop monitor closes. Polling transfers only after the desktop exits. The service then confirms fresh readings and any required secondary registration. Open the dashboard on the reported port. While the service is installed, WNC blocks a second desktop monitor, even when the service is stopped. If installation fails, check [service status](#windows-service).

WNC copies the saved YAML, encrypted device logins, dashboard password state, dashboard port setting, and NUT credentials and host from your `.env` files. Personal environment variables do not follow you to the service. If you rely on environment credentials, put them in `.env` before switching. The service retries the preferred `WNC_PORT` at each start and selects a free port if it is busy. An explicit `--port` stays fixed. Port `0` asks Windows to pick a free port. Check `monitor.log` for the address. History and hooks stay in the original folder. Review any hooks before installing them as SYSTEM.

For manual migration, exit the desktop app. Run the command below as administrator with `-FromConfig ".\config.yaml"` appended to keep your settings and dashboard access. This preserves `WNC_PORT` from the source `.env` unless you specify `-Port`.

For a fresh installation, open Windows PowerShell as administrator in the extracted folder. Run the command below. WNC takes the initial password from the installer environment or the `.env` beside the source executable. To change the dashboard port, append `-Port 8081`.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\InstallMonitor.ps1
```

The installer copies the executable to a new `%ProgramFiles%\WindowsNUTClient` folder. It starts `WindowsNUTMonitor` as SYSTEM with fresh settings and checks the service listener.

### Run while signed in

Open `wnc.exe` and select **Open dashboard**. You can also move the executable to a private, writable folder before launch.

- The tray battery shows charge and power state. Hover for status and runtime. A dash means the UPS did not report its charge. A cross on a gray battery means readings are unavailable or expired. The icon changes on the first failed poll. A connection alert needs two consecutive failures. Power changes and contact-loss countdowns still alert immediately. After sleep, alerts wait for the next poll. Turn off Windows alerts in **Preferences** under **Tray notifications**. Windows notification settings can suppress alerts.
- Closing the app window keeps monitoring active by default. Click the app icon in the notification area to reopen it.
- To stop monitoring, right-click the icon and choose **Exit**. Check **Show hidden icons** if needed.

Closing a browser tab leaves the monitor running. Signing out of Windows stops a direct launch.

## Connect to your UPS

On first launch, the monitor creates `config.yaml` beside the running executable. The dashboard opens without a password by default. **Any local user can manage the monitor until you set a password.** On a shared PC, set a password in a private desktop installation before switching to the service. Avoid system-wide password variables because other users can read them.

If NUT requires a login, select the UPS in **Configuration**, turn on **Authentication** and enter the username and password. Windows encrypts [saved device passwords](CONFIGURATION.md#device-logins). The dashboard never displays them again. Use the local dashboard or an encrypted tunnel when entering passwords.

For a shared environment login, save the server address and port before adding `NUT_USERNAME` and `NUT_PASSWORD` to `.env`. Restart the monitor. Without a dashboard password, WNC limits environment credentials to that address and port. Setting a password from an open session keeps this restriction, including for credentials added later. To change the destination, edit the local YAML and restart. Alternatively, set a dashboard password if needed, then use [password recovery](#change-or-recover-a-password) to verify local access. Use a trusted network or tunnel. NUT credentials travel in plain text.

1. Open the [local dashboard](http://127.0.0.1:8080/). Use your chosen port if you changed it.
2. If prompted, sign in with your existing password or the initial `WNC_ADMIN_TOKEN` value. To add a password later, select **Preferences → Access → Set password**. Use 12 to 256 characters.
3. Open **Configuration**. Enter the **NUT server** address.
4. Check the port (default `3493`). **Shared settings** contains the poll interval (default 5 seconds). Turn on **Authentication** if required.
5. Select **Discover** and choose a UPS, or type the **UPS name**. Discovery uses the connection fields on screen. It does not scan the network.
6. Select **Test connection**. This reads the UPS once with the proposed settings. It leaves the saved configuration and running monitor unchanged.
7. After **Connection successful**, select **Save changes**. Check the readings on **Overview**.

For a coordinated shutdown, see [secondary registration](CONFIGURATION.md#secondary-registration). **Test connection** checks read access only. Check **Devices** for the actual registration status.

![Configuration showing a successful connection test for a monitor-only UPS](docs/configuration.png)

### Monitor additional UPS devices

The **Protection** panel shows the main UPS and any active backup. The main UPS supplies the shutdown readings, power events, tray icon, diagnostics, Overview chart and public power API.

1. In **Configuration**, select **Add UPS**. Check the server and port. For authentication on a different server, enter a login for this UPS.
2. Discover or enter another UPS name. Select **Test connection**, then **Save changes**.
3. Select **Make main UPS** to change which UPS controls shutdown. The previous main becomes monitor-only. Review NUT secondary registration after switching.
4. For a second power feed, choose **Backup 1** under **Power source**. Add more feeds in priority order. Leave unrelated devices on **Monitor only**. Save your changes.

**Only select backups that actually power this machine.** Any [online backup](CONFIGURATION.md#multiple-ups-devices) cancels a countdown and prevents WNC from starting a power action, even on low battery or forced shutdown. Test with **Dry run** enabled first.

In **Configuration**, select a UPS row to edit its connection or remove a monitor. **Save changes** applies all edits, including those in other rows. Removing a monitor keeps its history. The [poll interval and history retention](CONFIGURATION.md#multiple-ups-devices) apply to every device.

### Inspect the UPS

Open **Devices** and select a UPS to see its identification, electrical readings and status flags. Search by name, host or port. Selecting a monitor does not change which UPS protects this PC. Missing readings show a dash. When measured watts are unavailable, the client can display an estimate using nominal watts and load. Estimates never trigger a power action.

Filter **Variables** by name or value. Select a name to request its description. The list follows the latest valid poll. Driver parameters and common credential fields are omitted. A partial list means the 256 KiB display limit was reached.

![Devices showing identification and live readings for a simulated rack UPS](docs/devices.png)

Open **Diagnostics** to see current errors, NUT server and protocol versions when available, and the latest 250 entries from the last 64 KiB of `monitor.log`. Select **Refresh** to update the log, versions and export snapshot. The log viewer masks whole fields that contain the configured NUT password or setup token. If a matching secret contains whitespace, the viewer hides the entire line. Short secrets can hide unrelated text. Logs and variables may still identify your system. **Export redacted JSON** downloads only version, time, status, numeric readings, counts and monitoring flags. It excludes raw logs, server replies, device names, addresses and credentials.

### Change or recover a password

Sign out and select **Forgot password?**. In PowerShell on the monitor PC, run `.\wnc.exe --reset-password` in its installation directory. Use an elevated terminal for the service. Include the original `--config` path if applicable. Paste the single-use code within ten minutes and create a new password. This revokes all sessions without interrupting polling.

WNC remembers the first startup even if you leave the password unset. Changing, adding or removing `WNC_ADMIN_TOKEN` later has no effect. Once initialized, you can remove the initial value from your environment and `.env`. It cannot be used as a bearer token. Sessions expire after 12 hours or a restart.

Back up `config.yaml.auth.sqlite3` with your settings. WNC encrypts the salted Argon2id verifier with Windows DPAPI on this PC. Restrict file permissions because other users on this PC can decrypt the verifier if they can read the file. The backup only works on the same Windows installation.

Upgrades import an existing `.password` file before considering any old setup token. If you never set a password, the old token in `.env` becomes your initial password. If an older version sets or changes a password after a downgrade, the two records can conflict. WNC locks dashboard access on conflicting or unreadable credentials and keeps monitoring. Use the recovery steps above to set a new password. If the conflict blocks an older version’s updater, stop the monitor, replace `wnc.exe` manually and recover access in the new version.

## Set shutdown rules

Select **Edit rules** under **Protection**. Choose a shutdown reason from the codes Windows reports, or keep the system default. See [power event commands](CONFIGURATION.md#power-event-commands) for local scripts. Leave **Dry run** on while testing. When a rule triggers shutdown, you’ll see **Would shut down**. The PC stays on.

Choose **Shut down**, **Hibernate** or **Sleep** for ordinary battery rules. Windows must support the chosen action. Monitoring pauses while the PC is suspended. Sleep still consumes power and can lose unsaved work if the UPS runs out. Low battery, forced shutdown and configured contact loss request shutdown unless an online backup blocks the action.

During an ordinary countdown, **Add 60 seconds** extends it once. **Run now** skips the remaining delay if the UPS still qualifies on the next check. Restored mains cancels a pending request. Both controls respect dry run.

With the initial settings, either threshold starts a 60-second delay while the UPS runs on battery.

| Rule | Initial threshold |
| --- | --- |
| Battery at or below | 25% |
| Runtime at or below | 5 minutes |
| Time on battery | Off |

Choose minutes or seconds for runtime and time on battery. Select **Save changes** and check the rule summary under **Protection**.

<img src="docs/rules.png" width="540" alt="Edit rules with Dry run on, Shut down selected, a 25% charge threshold, 5 minutes of runtime and a 60-second delay" />

### Before you turn off Dry run

- Keep the NUT server and network powered during outages.
- For the Windows service, verify monitoring after a restart and a cold start.
- Check that the monitor account can shut down Windows. Open apps or signed-in users can block shutdown.
- Review [unattended operation](CONFIGURATION.md#unattended-operation). **Lost contact on battery** bypasses the delay. **Force apps to close** can discard unsaved work. Both are off by default.

**Save your work first.** Turning off **Dry run** and saving can shut down Windows immediately. A rule may already apply.

Low battery while on battery (`OB LB`) and forced shutdown (`FSD`) bypass the normal thresholds and delay. See [urgent requests and retries](CONFIGURATION.md#urgent-requests-and-retries).

## Review power history

On **Overview**, choose **15 min**, **1 hour**, **6 hours**, **12 hours** or **24 hours**. The range applies to both panels.

- **Power history** plots battery charge and UPS load. Amber shows battery operation. Violet marks gaps during updates.
- **Power events** lists the latest status changes, including when power returned. Numbers count events within the last 24 hours.

With multiple UPS devices, **History** opens the **Outage timeline**. Each row shows one device over the same time range. Gaps indicate missing readings. **Current status** always shows live power, even when you browse an earlier date. Filter **Power events** by UPS or event type.

![Outage timeline and power events for four simulated UPS devices](docs/history.png)

Select a UPS name on the timeline or choose a saved source to browse its readings in six-hour windows. Choose **Earlier**, **Later**, **Latest** or jump to the end of a date in your selected time zone. Expand **Readings** for individual polls. The overview condenses steady readings to 30-second intervals.

WNC stores readings in `config.yaml.sqlite3` beside the configuration. New setups keep **90 days** of readings. Upgrades preserve your settings, including unlimited history. If WNC recreates a missing configuration beside an existing history database, it keeps all readings.

In **History** under **Retention**, enter a number of days or leave the field blank to keep all readings. When you set a limit, WNC deletes older readings across all UPS sources on save and then hourly.

A storage warning means WNC could not save readings. It retries on the next poll and buffers up to 256 failed writes in memory. Longer outages can lose readings. The graph marks gaps in recorded data. Only fresh polls can trigger shutdown.

Change the time zone on **Overview**, or preview it in **Preferences** and select **Save changes**. The choice stays in this browser.

## Manage settings

In **Configuration**, select **Power hooks** to register programs for power events or edit `hooks.yaml`. Open the dashboard on the monitor machine via localhost and run `.\wnc.exe --edit-hooks` for a temporary code. See [power event commands](CONFIGURATION.md#power-event-commands) before enabling hooks. Service hooks run as SYSTEM.

In **Configuration**, select **Saved configuration** next to **Add UPS** to view the [YAML settings](CONFIGURATION.md). Use **Copy YAML** to copy them or **Edit YAML** to change the full file.

The monitor validates each configuration save and backs up the previous file as `config.yaml.bak`. Saving connection settings, rules or app preferences through the forms removes YAML comments. Use **Edit YAML** to keep comments.

Changing the NUT connection, secondary registration, poll interval or shutdown rules resets shutdown timers. Changes to update, history, tray notification and power API preferences take effect immediately and preserve timers. Restart the monitor after editing files directly.

## Read UPS power from another app

By default, any local process can read `GET http://127.0.0.1:8080/api/power` without a token. It returns the cached sample without polling NUT. Dashboard status and settings require a session. Without a password, local clients can obtain one automatically.

The default listener is loopback only. Changing [WNC_HOST](CONFIGURATION.md#environment) also exposes this endpoint on the selected interface.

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

| JSON field | Type and meaning |
| --- | --- |
| `power` | Normalized state. See the table below in priority order. |
| `status` | Raw NUT `ups.status` string with space-separated flags, or null |
| `sampled_at` | Time the monitor finished reading NUT in UTC, RFC 3339, or null |
| `battery_percent` | Battery charge, number from 0 to 100, or null |
| `runtime_seconds` | Estimated runtime, number from 0 to 31536000 seconds, or null |
| `load_percent` | UPS load, number from 0 to 1000, or null. Overloads can exceed 100. |

| `power` | Condition |
| --- | --- |
| `forced_shutdown` | `FSD` present, even during calibration |
| `calibrating` | `CAL` present |
| `online` | `OL` without `OB` |
| `low_battery` | `OB LB` without `OL` |
| `on_battery` | `OB` without `OL` or `LB` |
| `unknown` | Missing, stale, ambiguous or invalid status, or a communication error |

Missing, nonnumeric and out-of-range metrics return null independently. A duplicate recognized field invalidates the sample. The public endpoint omits shutdown rules, decisions and credentials.

At startup or after a failed poll, the API returns HTTP 200 with `unknown` and null readings. The same applies to samples older than `poll_seconds + 8` seconds.

Treat connection failures as unknown too. Check the UTC `sampled_at` for a shorter freshness limit.

To disable access, turn off **Power API** in **Preferences** and save. The endpoint returns HTTP 404. Monitoring and the dashboard keep working.

## Manage the monitor

### Command line

Run this example from the executable folder. Create the configuration folder first.

```powershell
.\wnc.exe --no-window --config "$env:LOCALAPPDATA\WindowsNUTClient\config.yaml" --port 8081
```

- `--no-window` skips the desktop window and tray icon. Keep the terminal open. Press Ctrl+C to stop.
- `--check` validates existing settings and credentials without writing files or starting the monitor.
- A separate `.lock` file prevents two monitors from using the same configuration.

### Troubleshooting

- **Dashboard unavailable at startup** — Monitoring and shutdown continue. Without `WNC_PORT`, the monitor retries every three seconds. With `WNC_PORT`, check `monitor.log` for the fallback port. Verify the port owner before entering credentials. The power API also needs this port.
- **Dashboard disconnected** — Select **Reconnect** or sign in again in the same tab to resume edits. Reloading discards unsaved changes.
- **Startup or shutdown errors** — Check `monitor.log` beside the YAML file. At 1 MiB, it rotates to `monitor.log.old`. A stalled disk can cause missed entries.

### Windows service

Run `Stop-Service WindowsNUTMonitor`, `Start-Service WindowsNUTMonitor` or `Restart-Service WindowsNUTMonitor` as administrator. To remove the service, stop it and run `sc.exe delete WindowsNUTMonitor`. Keep the installation directory until you have a private backup.

**Interrupted installation** · Check the service status first. After takeover, the service stays on automatic startup even if the readiness check times out. Check `monitor.log` for the dashboard address and UPS connection errors. If installation left a manual service waiting for approval, stop it and remove it as described above. If no service remains, reopen the desktop app to resume monitoring. Move any incomplete installation folder to a private backup before retrying.

**Migrating a scheduled task** · While on mains power, stop the old task, back up its entire directory privately and unregister it. Move the old directory aside. Run the installer with `-FromConfig "C:\path\to\backup\config.yaml"` to import the saved YAML, NUT credentials and matching `.auth.sqlite3` or legacy `.password` before startup. If neither password file exists, first open the backup with `.\wnc.exe --config "C:\path\to\backup\config.yaml"` and select **Run unattended**. Verify fresh readings. Never run both monitors together.

### In-app updates

Windows x64 builds check GitHub at startup and every six hours. In **Preferences**, select **Check for updates** or **Install now**. Automatic installation defaults to off. Enable it and save a weekday and time in the monitor PC’s local time zone. The monitor must be running during that minute.

Polling continues while WNC downloads the release, checks the GitHub asset SHA-256 digest and validates the configuration with the staged binary. Installation requires fresh mains power, an idle shutdown policy and confirmation that queued readings were saved. If the history database stays unavailable, WNC keeps monitoring and defers installation. A scheduled install waits up to an hour for mains power. If the final checks fail, use **Install now** or wait for the next scheduled install. Editing the configuration or restarting cancels that pending install. Manual installs can be retried on mains power. The service or desktop process restarts with its existing settings. Sign in again. Check **History** for the highlighted monitoring gap.

Use a private, writable directory with one monitor per executable. If startup fails, the helper tries to restore the previous binary. Automatic installation skips that release after rollback. You can retry manually after WNC has saved the previous update gap in SQLite. After updating a terminal launch, use Task Manager to stop the restarted process. If needed, stop the service, restore a trusted `wnc.exe` from backup, run `.\wnc.exe --check` and start it again.

## Development

Use stable Rust with the Windows x64 MSVC toolchain and C++ build tools. Run commands from the repository root so Cargo uses the static runtime and SQLite settings in `.cargo/config.toml`.

Build the executable in PowerShell 7.

```powershell
cargo build --locked --release
```

To try WNC without UPS hardware, run `python dev/simulate.py` from a source checkout with Python 3.10 or later. Open the printed dashboard URL and type `outage` in the terminal. The [developer simulator](https://github.com/nick-hio/windows-nut-client/blob/dev/dev/README.md) starts in dry run. Add `--record` to write power requests to a temporary file. See the guide for scripted tests and README screenshots.

For the full checks, install Node.js for the dashboard tests and Python 3.10 or later for the simulated UPS.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --check client/static/app.js
node --check client/static/history.js
node --test tests/dashboard.mjs
cargo build --locked --features test-recorder
python dev/test_simulate.py
.\tests\integration.ps1 .\target\debug\wnc.exe
```

The integration test uses a simulated UPS. The `test-recorder` build requires `--record-shutdown` and records shutdown requests to a file. **Never install it for protection.**

To test the window and tray, sign in to Windows with Explorer running. Run `.\tests\desktop.ps1 .\target\release\wnc.exe`. It uses an isolated dry-run configuration.

Open pull requests against `dev`. Windows CI checks pull requests and pushes to `dev` and `main`. CI also checks the Windows service, update helper and runtime linkage.

The CI job summary shows the size of the Windows x64 release build of `wnc.exe`. Before the first release, CI reports only the current size. After that, each build compares against the latest published `wnc.exe` in bytes and percent. Growth of 5% or more triggers a warning without failing the build. The warning can repeat until the next release.

A merged promotion PR from `dev` into `main` publishes the tested executable, installation bundle and checksums as `v0.2.<workflow run number>`. Merging into `dev` does not publish a release.
