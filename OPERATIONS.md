# Windows NUT Client operations

[Quick start](README.md) · [Configuration reference](CONFIGURATION.md)

- [Windows service installation](#start-at-system-startup) and [desktop monitoring](#run-while-signed-in)
- [Shared NUT login](#shared-nut-login) and [dashboard password recovery](#change-or-recover-a-password)
- [UPS readings and diagnostics](#inspect-the-ups), [power history](#review-power-history) and [settings](#manage-settings)
- [Power API](#read-ups-power-from-another-app)
- [Command line](#command-line), [troubleshooting](#troubleshooting), [service management](#windows-service) and [updates](#in-app-updates)
- [Build, test and release](#development)

## Run on Windows

Download **windows-nut-client-x64.zip** from the [latest release](https://github.com/nick-hio/windows-nut-client/releases/latest). For changes still on `dev`, [build that branch from source](#development).

Extract the package to a private, writable folder. Protect the executable, settings and credentials. Anyone with dashboard access can control shutdown.

Choose **one** way to run the monitor on each PC.

### Start at system startup

Use the Windows service to monitor the UPS before sign-in and after sign-out. It can start and keep running on battery. It has no desktop window or tray icon.

To switch from the desktop app, save your changes and connect to mains power. Select **Run unattended** in the Windows controller and approve the administrator prompt. If WNC is checking backups, it waits up to six seconds before requesting elevation. Select **Cancel install** to stop the wait. Live monitoring requires a fresh online UPS reading and no pending power action at the start and end of the switch. WNC starts the service in standby. The service checks settings and live UPS access as SYSTEM before the desktop monitor closes. Polling transfers only after the desktop exits. The service then confirms fresh readings and any required secondary registration. Open the dashboard on the reported port. While the service is installed, WNC blocks a second desktop monitor, even when the service is stopped. If installation fails, check [service status](#windows-service).

WNC copies the saved YAML, encrypted device logins, dashboard password state, dashboard port setting, and NUT credentials and host from your `.env` files. Personal environment variables do not follow you to the service. Save device passwords in **Devices** before switching. The installer encrypts any shared NUT password before writing the service file. For manual imports, remove plaintext secrets from the original files. The service retries the preferred `WNC_PORT` at each start and selects a free port if it is busy. An explicit `--port` stays fixed. Port `0` asks Windows to pick a free port. Check `monitor.log` for the address. History and hooks stay in the original folder. Review any hooks before installing them as SYSTEM.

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

## Access and monitoring

### Shared NUT login

Prefer a saved password for each device. For a shared login, save the server address and port first. Desktop launches can use `NUT_USERNAME` and `NUT_PASSWORD` from the process environment. The service installer imports the shared login from [encrypted environment settings](CONFIGURATION.md#environment) in the desktop `.env` files. If you use personal environment variables, save the login in **Devices** before switching to the service. Without a dashboard password, WNC limits environment credentials to that address and port. Setting a password from an open session keeps this restriction, including for credentials added later. To change the destination, edit the local YAML and restart. Alternatively, set a dashboard password if needed, then use [password recovery](#change-or-recover-a-password) to verify local access. Use a trusted network or tunnel. NUT credentials travel in plain text.

### Change or recover a password

If the log reports an unsupported dashboard database version, use a compatible WNC release. Password reset cannot replace a newer database.

Sign out and select **Forgot password?**. In PowerShell on the monitor PC, run `.\wnc.exe --reset-password` in its installation directory. Use an elevated terminal for the service. Include the original `--config` path if applicable. Paste the single-use code within ten minutes and create a new password. This revokes all sessions without interrupting polling.

WNC remembers the first startup even if you leave the password unset. Changing, adding or removing `WNC_ADMIN_TOKEN` later has no effect. Once initialized, you can remove the initial value from your environment and `.env`. It cannot be used as a bearer token. Sessions expire after 12 hours or a restart.

Back up `config.yaml.auth.sqlite3` with your settings. WNC encrypts the salted Argon2id verifier with Windows DPAPI on this PC. Restrict file permissions because other users on this PC can decrypt the verifier if they can read the file. The backup only works on the same Windows installation.

Upgrades import an existing `.password` file before considering any old setup token. If you never set a password, the old token in `.env` becomes your initial password. If an older version sets or changes a password after a downgrade, the two records can conflict. WNC locks dashboard access on conflicting or unreadable credentials and keeps monitoring. Use the recovery steps above to set a new password. If the conflict blocks an older version’s updater, stop the monitor, replace `wnc.exe` manually and recover access in the new version.

### Inspect the UPS

Open **Devices** and select a UPS. Expand **UPS information**, **Electrical readings** or **Variables** to see its identification, electrical readings and status flags. Search by name, host or port. Selecting a monitor does not change which UPS protects this PC. Missing readings show a dash. When measured watts are unavailable, the client can display an estimate using nominal watts and load. Estimates never trigger a power action.

Filter **Variables** by name or value. Select a name to request its description. The list follows the latest valid poll. Driver parameters and common credential fields are omitted. A partial list means the 256 KiB display limit was reached.

![Devices showing identification and live readings for a simulated rack UPS](docs/devices.png)

On **Devices**, select **Diagnostics** to check the main UPS connection, current errors and NUT server and protocol versions. Select **Refresh** to update the snapshot. **Export redacted JSON** downloads only version, time, status, numeric readings, counts and monitoring flags. The exported `poll_seconds` is the interval the main UPS and backups use together. The export excludes raw logs, server replies, device names, addresses and credentials.

## Review power history

Open **History** → **Monitor Log** to search up to 250 recent entries from the last 64 KiB of `monitor.log`. Select **Refresh** for new entries. The log viewer masks whole fields that contain the configured NUT password or setup token. If a matching secret contains whitespace, the viewer hides the entire line. Short secrets can hide unrelated text. Logs and variables may still identify your system.

On **Overview**, select a UPS beside **Power History** and choose **15 min**, **1 hour**, **6 hours**, **12 hours** or **24 hours**. Both panels follow the selection. **View history** opens the same UPS and time range.

History for additional devices refreshes about every 30 seconds and when their power state changes. If a refresh fails, the last chart stays visible with a warning. “At least” means the first available reading was already on battery.

- **Power History** plots battery charge and UPS load. Move the pointer over the chart to line up both readings. Amber shows battery operation. Violet marks gaps during updates.
- **Power Events** lists the latest status changes, including when power returned. Event numbers count from the start of the available history window, up to 24 hours.

**History** shows the **Outage Timeline** and **Power History** together, even with one UPS. Each row shows one device and its current role. Hover over or tap a colored interval to see the power state and exact times. Gaps indicate missing readings. **Current status** always shows live power, even when you browse an earlier date. Filter **Power Events** by UPS or event type.

![Time controls, outage timeline and power history chart for four simulated UPS devices](docs/history.png)

Select a UPS name on the timeline or choose a saved source above the chart. Each miniature row in the three-day strip represents one UPS, in the same order as the rows below.

- Drag the selection along the strip to move across days. Drag the enlarged ruler to move in smaller steps.
- Drag either purple edge to change the range from 1 minute to 24 hours. When the ruler is zoomed out, hold an edge to zoom in. With the ruler or an edge focused, use the arrow keys for one-minute steps or **Shift** and an arrow for 15 minutes.
- On the ruler, **Page Up** and **Page Down** move to the next or previous window with readings. **End** returns to the latest readings. On an edge, **Page Up** and **Page Down** move by one hour. **Home** and **End** move to the earliest and latest allowed times.
- Select the date to open the calendar. The marks combine all displayed devices. Scroll the hour and minute columns or type two digits in each column, then choose **Show**. Times use your selected time zone. When a clock change repeats an hour, the calendar chooses the first occurrence. Move the ruler forward to reach the second.
- The arrows beside the date move one day. The other arrows skip to windows with readings for the selected UPS. **Now** returns to the latest readings.

The overview condenses steady readings to 30-second intervals.

Expand **Readings** for individual polls. Choose **Per page** separately for **Power Events** and **Readings**. The browser remembers each choice.

WNC stores readings in `config.yaml.sqlite3` beside the configuration. New setups keep **90 days** of readings. Upgrades preserve your settings, including unlimited history. If WNC recreates a missing configuration beside an existing history database, it keeps all readings.

In **History → Settings** under **Retention (days)**, enter a number of days or leave the field blank to keep all readings. When you set a limit, WNC deletes older readings across all UPS sources on save and then hourly.

A storage warning means WNC could not save readings. It retries on the next poll and buffers up to 256 failed writes in memory. Longer outages can lose readings. The graph marks gaps in recorded data. Only fresh polls can trigger shutdown.

Change the time zone on **Overview**, or preview it in **Preferences** and select **Save changes**. The choice stays in this browser.

## Manage settings

Select **Preferences → Language**, choose English (US), Deutsch, Español or Français, then select **Save changes**. This changes dashboard text, dates and numbers for the current browser and dashboard address. English (US) is the default. If browser storage is blocked, the choice lasts until reload.

Windows controls and notifications, shutdown reasons supplied by Windows, device data, logs and configuration files keep their original text. Unrecognized server errors appear as received.

In **Devices**, select **Power Hooks** to register programs for power events or edit `hooks.yaml`. For remote editing, use an encrypted tunnel. Run `.\wnc.exe --edit-hooks` on the monitor PC for a temporary code. See [power event commands](CONFIGURATION.md#power-event-commands) before enabling hooks. Service hooks run as SYSTEM.

In **Devices**, select **YAML Configuration** to view the [YAML settings](CONFIGURATION.md). Use **Copy YAML** to copy them or **Edit YAML** to change the full file.

The monitor validates each configuration save and backs up the previous file as `config.yaml.bak`. Saving connection settings, rules or app preferences through the forms writes indented YAML and removes comments. Use **Edit YAML** to keep comments.

Changing the main UPS connection, secondary registration, main poll interval or shutdown rules resets shutdown timers. Changes to update, history, tray notification and power API preferences take effect immediately and preserve timers. Restart the monitor after editing files directly.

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

At startup or after a failed poll, the API returns HTTP 200 with `unknown` and null readings. The same applies to samples older than the main UPS poll interval plus 8 seconds.

Treat connection failures as unknown too. Check the UTC `sampled_at` for a shorter freshness limit.

To disable access, turn off **Power API** in **Preferences** and save. The endpoint returns HTTP 404 even when you send an Authorization header. Monitoring and the dashboard keep working.

## Manage the monitor

### Command line

Run this example from the executable folder. Create the configuration folder first.

```powershell
.\wnc.exe --no-window --config "$env:LOCALAPPDATA\WindowsNUTClient\config.yaml" --port 8081
```

- `--no-window` skips the desktop window and tray icon. Keep the terminal open. Press Ctrl+C to stop.
- `--check` checks settings, credentials and the history schema without starting the monitor or changing stored data.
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

WNC selects the highest published stable `0.y.z` version on GitHub. Each release includes a complete executable, so one install skips all intermediate versions. Manual and scheduled installs both check again before downloading. If the newest release cannot be verified, WNC keeps the current version.

Changing GitHub’s **Latest** label does not withdraw a release. To stop new installs, mark the affected release as a prerelease. Publish the fix with a higher version so clients that already installed it can upgrade.

Windows x64 builds check GitHub at startup and every six hours. In **Preferences**, select **Check for updates** or **Install now**. Automatic installation defaults to off. Enable it and save a weekday and time in the monitor PC’s local time zone. The monitor supplies the time zone and current UTC offset shown with the schedule. Changing the dashboard time zone only changes the displayed timestamps. The monitor must be running during that minute.

If an older desktop build reports “The handle is invalid” during installation, update manually once. On mains power, exit the desktop monitor, replace `wnc.exe` with the verified release, then reopen it and check UPS readings. The running version launches the installer, so it can fail before the new code runs.

If an update check reports that it cannot decrypt `WNC_ADMIN_TOKEN_DPAPI`, verify that your saved dashboard password works. Remove the obsolete setup token from the affected `.env` and retry. Never remove the dashboard database to resolve a setup token error.

Polling continues while WNC downloads the release, checks its GitHub SHA-256 digest and runs `--check` with the new binary. The check rejects unreadable credentials, unsupported database versions and incompatible history layouts. Service installation also checks the destination archive. If it is damaged, stop WNC and move the archive and its SQLite sidecar files together to a private backup before retrying.

Installation requires fresh mains power, idle shutdown rules, any required secondary registration and confirmation that queued readings were saved. If history storage stays unavailable, WNC keeps monitoring and defers installation. A scheduled install waits up to an hour for power, idle rules and registration. Editing settings or restarting cancels that wait. If the final checks fail, use **Install now** on mains power or wait for the next scheduled install.

The service or desktop process restarts with its existing settings. The new monitor must bind the dashboard port, load credentials and save a main UPS poll and the update gap. Outside dry run it also needs a fresh power reading and any required secondary registration. WNC retries failed live polls early and delays history cleanup until acceptance. The dashboard reconnects and reloads after an update on the same port. If you use port `0` or Windows selects a different port, open the dashboard from the desktop controller or use the new address in `monitor.log`. Sign in again if prompted. For 90 seconds after a confirmed update, the public login probe reports the installed version so reconnecting tabs can show it on the sign-in page. If you have unsaved settings, you can cancel the reload and reconnect to finish editing. If the monitor takes longer than 90 seconds, check the PC and select **Reconnect**. Tabs opened on older versions may need a manual refresh. Check **Preferences** for the running version and **History** for the monitoring gap.

**If startup fails**

Check `monitor.log`. The helper tries to restore the previous binary. The restored monitor can resume polling while history storage is unavailable. If Windows blocks rollback, the new helper tries to restart the installed monitor with cleanup suspended. Check the running version and verify that monitoring resumed.

When v0.2.222 runs the new executable’s preflight check, the running monitor holds the configuration lock. If both the dashboard database and the legacy password file are missing, the check stops the update. Restore the saved credentials before retrying. Do not move these files during an update. If they disappear after this check, v0.2.222 cannot detect the loss and a restart can use the original setup token or open a passwordless dashboard on loopback.

When upgrading from v0.2.222, the new monitor records its version as soon as it locks the configuration. If Windows blocks rollback, service recovery can restart a monitor that reported a startup error. A service stopped by the old helper after a timeout can stay stopped. Desktop installs have no automatic fallback. Check the service or desktop process and start WNC manually if needed.

Later updates record the incoming version in `config.yaml.rollback` before handoff. WNC keeps the original monitor running if it cannot save this marker or if the saved dashboard credentials are missing or differ from the running monitor. The v0.2.222 monitor cannot make these checks. Cancellation or a blocked swap restores the previous marker. The helper clears it on acceptance. If the marker remains after a five-second wait, the monitor keeps polling with installs and cleanup paused. If the helper exits after the old monitor stops but before starting another one, start WNC manually.

After rollback or an interruption before the swap, automatic installs may skip that version. After verifying monitoring and storage, use **Install now** to retry once the previous update gap is saved.

**If installs and history cleanup are paused**

WNC protects `wnc.previous.exe` when the marker names the running version or cannot be read or validated. You can still check for releases. The pause survives restarts. If WNC could not save the marker after losing its helper, back up the previous executable before restarting.

To keep the running version, verify its live readings and saved history. On mains power, sign in and select **Preferences → Keep this version**. Review the warning before confirming. WNC checks the saved settings, dashboard credentials, UPS status and history before clearing a marker that names this version. The saved cleanup policy takes effect immediately. Automatic installs resume if enabled. The next install can replace the previous executable.

**Manual recovery**

Use these steps if you cannot confirm recovery in Preferences or want to restore a different version. **Keep this version** is available only if the rollback marker identified the running version at startup. If the helper removed it late, you can still confirm recovery. A changed or unreadable marker blocks confirmation. If you use `--config`, use the same path for validation and restart. The marker and database names follow that configuration filename.

1. Check the running version, dashboard access, live readings and saved history.
2. Stop WNC. After a terminal launch, use Task Manager to stop the restarted process. Back up the entire private directory, including SQLite sidecar files.
3. To keep a verified version, move the rollback marker to the backup. Otherwise restore a trusted copy of `wnc.exe`, usually `wnc.previous.exe`. Check file permissions if the marker was unreadable.
4. Run `.\wnc.exe --check` and start WNC. Verify live readings and history again.

If `config.yaml.update` persists, check `monitor.log` and restore access to the history database so WNC can save the gap. If the marker itself is corrupt and the gap cannot be recovered, stop WNC and move that marker to the backup. Restart WNC and verify new readings. The missing gap may remain unmarked.

Use a private, writable directory with one monitor per executable. Rollback replaces only the executable. It does not undo database changes. If WNC reports an incompatible database, keep the files together and use a compatible version.

## Development

Use stable Rust with the Windows x64 MSVC toolchain and C++ build tools. Run commands from the repository root so Cargo uses the static runtime and SQLite settings in `.cargo/config.toml`.

Build the executable in PowerShell 7.

```powershell
cargo build --locked --release
```

To try WNC without UPS hardware, run `python dev/simulate.py` from a source checkout with Python 3.10 or later. Open the printed dashboard URL and type `outage` in the terminal. The [developer simulator](https://github.com/nick-hio/windows-nut-client/blob/dev/dev/README.md) starts in dry run. Add `--record` to write power requests to a temporary file. See the guide for scripted tests and documentation screenshots.

The dashboard bundles [i18next](https://github.com/i18next/i18next) 27.2.17 from the npm package (`dist/umd/i18next.min.js` and `LICENSE`). It needs no CDN or JavaScript build step. See the [translation guide](https://github.com/nick-hio/windows-nut-client/blob/dev/dev/README.md#translate-the-dashboard) to add a locale.

For the full checks, install Node.js for the dashboard tests and Python 3.10 or later for the simulated UPS.

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node --check client/static/i18n.js
node --check client/static/controls.js
node --check client/static/app.js
node --check client/static/history.js
node --check client/static/traversal.js
node --test tests/dashboard.mjs
cargo build --locked --features test-recorder
python dev/test_simulate.py
.\tests\integration.ps1 .\target\debug\wnc.exe
```

The integration test uses a simulated UPS. The `test-recorder` build requires `--record-shutdown` and records shutdown requests to a file. **Never install it for protection.**

To test the window and tray, sign in to Windows with Explorer running. Run `.\tests\desktop.ps1 .\target\release\wnc.exe`. It uses an isolated dry-run configuration.

Keep in-app updates compatible with the previous executable. Both SQLite files currently use `user_version = 0`. Test changes against existing data and a failed restart. For an incompatible migration, build and verify a separate copy, keep the original usable for rollback and publish the new format only after acceptance. Never copy an active SQLite file without its pending transactions.

Keep the readiness event names in `src/ready.rs` compatible with shipped helpers. Candidates have 15 seconds on desktop and 30 seconds as a service. A blocked restore must keep polling with installs and cleanup paused.

Open pull requests against `dev`. Windows CI checks pull requests and pushes to `dev` and `main`. CI also checks the Windows service, update helper and runtime linkage.

The CI job summary shows the size of the Windows x64 release build of `wnc.exe`. Before the first release, CI reports only the current size. After that, each build compares against the latest published `wnc.exe` in bytes and percent. Growth of 5% or more triggers a warning without failing the build. The warning can repeat until the next release.

PR builds have read-only repository access. They can restore the Cargo cache but do not save it or upload release files. A push to `main` builds and tests from scratch. A separate job verifies that the commit came from a merged promotion PR from this repository's `dev` branch into `main`. Only then does it publish that run's executable, installation bundle and checksums as `v0.2.<workflow run number>`. Merging into `dev` does not publish a release.
