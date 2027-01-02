# YAML reference

Keep the YAML file and `.env` together in a private, writable directory. The default is the executable’s directory. A missing YAML file is initialized from [config.example.yaml](../config.example.yaml) on startup. The limit is 64 KiB. Duplicate keys, aliases and unknown settings are rejected. Back up the YAML before upgrading. For a downgrade, restore that backup or remove settings the older version does not recognize, such as `backup_priority`, `nut.username`, `nut.credential`, `additional`, `shutdown.action`, `nut.secondary` and `notifications`.

## Environment

Use UTF-8 and one literal `KEY=value` per line in `.env`. Omit quotes and surrounding spaces. WNC leaves comments starting with `#` unchanged. Remove any passwords from comments and old backups. WNC reads the file beside the executable, then the file beside the YAML. The process environment takes priority. Restart after changes. A direct launch inherits user and system variables. The SYSTEM service has its own environment and cannot read your personal variables. Windows may require a reboot before the service sees new system variables. To apply them sooner, edit the protected service `.env` file and restart the service.

| Variable | Behavior |
| --- | --- |
| `WNC_HOST` | IP address, default `127.0.0.1`. Use `0.0.0.0` for all IPv4 interfaces. Without a password, WNC restricts the listener (including the power API) to loopback. Restart after setting a password to apply a network address. |
| `WNC_PORT` | TCP port, default `8080`. If explicitly configured and busy, WNC chooses an available port and logs it. An explicit `--port` overrides the variable and pins the port. Without the variable WNC retries the requested port. Use `0` for OS selection. |
| `WNC_ADMIN_TOKEN` | Optional initial dashboard password. Use a strong, unique value. WNC ignores an empty inherited value. Only the first monitor startup reads it for login. A passwordless start also records initialization. Later changes require [password recovery](OPERATIONS.md#change-or-recover-a-password). |
| `NUT_USERNAME`, `NUT_PASSWORD` | Optional shared login for devices on the main NUT server without a saved device login. |

Use **Devices → Connection** for new UPS passwords and **Preferences → Access** for a dashboard password. Password fields stay masked. Saved passwords are never sent back to the form. To replace a UPS password, enter the new value and save.

On Windows, WNC replaces nonempty legacy `NUT_PASSWORD` and `WNC_ADMIN_TOKEN` entries in both startup files with machine-encrypted `_DPAPI` entries. Windows manages the key. Keep each folder private and writable. An offline `--check` leaves the files intact. During an upgrade, conversion waits for acceptance or **Keep this version** so the previous monitor can still start if rollback is needed.

If migration fails, WNC logs a warning and keeps monitoring. Remove remaining plaintext passwords from the source and backups. Restore file permissions and restart, or enter the login in **Devices**. Other PCs and older releases cannot read protected entries. On a new PC, start in dry run on loopback with a fresh dashboard password. Remove the old `_DPAPI` entries from the destination files. If the YAML requires a shared login, temporarily disable authentication and secondary registration for those devices. Set new passwords in **Devices** and verify readings before enabling live rules. For downgrades, supply credentials that the old release can read. Do not put credentials in YAML comments or hook arguments.

**HTTP is unencrypted.** Keep the loopback default unless you have a trusted network or encrypted tunnel. Restrict inbound access with the firewall. Use a literal IP in the URL. The public power API shares the same listener.

## Server

| Property | Default | Meaning |
| --- | --- | --- |
| `nut` | Required | UPS that protects this PC |
| `additional` | `[]` | Up to 15 [backup or monitor-only devices](#multiple-ups-devices) |
| `additional[].backup_priority` | Omitted | Choose a unique priority from 1 to 15. Omit for monitoring only. |
| `nut.host` | Required | Hostname or IP reachable from Windows |
| `nut.port` | `3493` | TCP port, 1–65535 |
| `nut.ups` | Required | UPS identifier on the server, 1–100 letters, digits, dots, underscores or hyphens |
| `nut.authenticate` | `false` | Send the device login or shared environment credentials before reading variables |
| `nut.username` | Omitted | Username for a saved device login |
| `nut.credential` | Omitted | WNC-generated reference to an encrypted password |
| `nut.secondary` | `false` | Register with NUT in live mode. Requires authentication. |
| `notifications` | `true` | Request Windows tray notifications for power changes, connection loss, recovery and pending actions in desktop mode. |
| `poll_seconds` | `5` | Default seconds between a completed NUT read and the next poll, 1–60 |
| `nut.poll_seconds`, `additional[].poll_seconds` | Omitted | Override the shared interval for one UPS, 1–60 seconds. |
| `keep_running_on_close` | `true` | Hide the Windows app window in the taskbar tray on close. Set to `false` to stop the monitor on close. Applies only to direct desktop launches. |
| `power_api_enabled` | `true` | Allow reachable clients to read `/api/power` without a token. When disabled, reads return HTTP 404. |
| `history_days` | `90` for new setups | Keep 1–36500 days of readings. Set to `0` or omit the key to keep all history. |
| `updates.enabled` | `false` | Install the latest stable GitHub release automatically. |
| `updates.day` | `0` | Sunday (0) through Saturday (6). |
| `updates.time` | `"03:00"` | Monitor local time in 24-hour HH:MM format. |
| `shutdown` | Required | Rules for the PC running this monitor |

The five-second poll timeout includes DNS, connection attempts and reading the response. If DNS is unreliable during outages or returns unreachable addresses, use a stable server IP.

The client reads [NUT variables](https://networkupstools.org/docs/developer-guide.chunked/net-protocol.html) over plain TCP. Restrict this traffic to a trusted network or tunnel. Authentication does not encrypt it. Use a read-only account where needed. Protect dashboard access like access to the configuration files. An administrator can redirect the server connection and enable shutdown.

### Device logins

Under **Devices**, select a UPS, open **Connection** and turn on **Authentication**. Enter its username and password. Select **Test connection**, then save. A blank password field with **Saved** keeps the password. Enter a replacement to change it. Clearing both fields uses the shared environment credentials, which only work on the main server. Switching authentication off stops sending credentials. To remove a saved login, clear the username before turning authentication off. Save a main server change before testing a shared login on another UPS at that server.

If shared environment credentials lock the main server, follow the [local recovery instructions](OPERATIONS.md#change-or-recover-a-password) before moving it, even when using a device login.

Each new UPS starts with authentication off. Enable it separately for each `additional` device that requires a login. Use the form to set passwords. WNC rejects a `password` property in YAML. A saved password is tied to the host, port and UPS name. Enter it again if any of these change.

Windows encrypts the password file (`config.yaml.nut-credentials` by default) with [machine-scope DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata). Keep the folder private. Other users on the same computer with access to the file can decrypt it. Back up this file with your YAML. It covers the current configuration and the previous saved revision. Restore them together on the same machine. If a password is unavailable, that login fails and other devices keep polling. If WNC could not load any passwords, check file access and restart before replacing them. On replacement, WNC preserves the unreadable file as `config.yaml.nut-credentials.bak` when present. WNC keeps the first backup across retries. After recovery, move it to private storage so a later recovery can create a new one. Re-enter missing passwords in **Devices**. Updates and service installation require all saved logins.

### Multiple UPS devices

In **Devices**, select **Shared Settings** to change the default poll interval. In **Add UPS** or **Connection**, leave the interval blank to inherit that default. Clear a number to resume inheritance.

Monitor-only devices poll independently. WNC checks the main UPS and all backups together at the shortest interval among them. For example, a 10-second main UPS and a 4-second backup both poll every 4 seconds. Contact-loss limits and reading expiry use the main UPS interval so they stay valid if a backup is removed.

Keep the main UPS under `nut`. Add other devices under `additional`. Each combination of UPS name, host and port must be unique. The same UPS name can appear on different servers.

```yaml
nut:
  host: office.local
  ups: workstation
additional:
  - host: office.local
    ups: rack
    backup_priority: 1
  - host: storage.local
    port: 3494
    ups: rack
shutdown:
  dry_run: true
```

Only choose backups that can power this machine independently. WNC cannot detect the wiring. It reads the main UPS and all selected backups in parallel before deciding whether to act. This can add up to one five-second timeout to a poll. If a shutdown hook finishes during that poll, WNC waits for the updated decision before sending a command. Monitor-only devices poll separately and never affect power actions.

When the main UPS loses mains power or stops responding, the sidebar shows the first online backup in priority order. Priority 1 comes first. A fresh `OL` reading qualifies. WNC requires confirmation on every poll. A single failed or stale backup reading can allow an immediate shutdown if the main UPS reports low battery or `FSD` and no other backup is online. Battery operation, forced shutdown, [output off](https://networkupstools.org/docs/release-notes.chunked/NUT_Release_Notes.html), conflicting flags and missing or stale data do not qualify.

An online backup cancels countdowns. It blocks sleep, hibernation and shutdown, including low battery, contact loss and `FSD`. A command already accepted by Windows cannot be recalled. When no backup qualifies, normal rules apply to the main UPS again. If the main UPS confirmed an outage and then stopped responding, the full contact-loss interval starts when the last online backup drops. This requires `contact_loss_seconds` to be enabled. Losing contact alone cannot confirm an outage. Power transition hooks still report the main UPS. A custom hook can run its own commands, so review them before using backups.

Only devices on the same host and port as `nut` can use the shared environment login. Leave `secondary` off for additional devices. NUT secondary registration is independent of backup priority. If a backup prevents shutdown during `FSD`, the primary may wait for its full synchronization timeout. Editing backup membership or connections triggers a fresh check without losing a confirmed outage. Reordering devices and changing priorities preserve countdowns. Changing the main UPS, shutdown rules or main poll interval restarts protection.

The archive stores each device separately. Disk use grows with the number of devices. Retention also applies to devices you remove.

All devices share a 256-entry history queue and a 256-entry retry buffer. More devices fill these buffers sooner during storage outages. The dashboard reports storage trouble for the entire archive. Missing readings can leave gaps in any device’s history. Polling and power decisions continue.

### Secondary registration

Leave `nut.secondary` off for read-only monitoring. To join coordinated shutdowns, give the account `upsmon secondary` permission on the NUT server. Set `nut.authenticate` and `nut.secondary` to `true`. Turning off **Authentication** in the dashboard also clears **Register as secondary**. Changing either setting restarts monitoring and resets active countdowns. Verify the installation before enabling live actions. Dry run, discovery and connection tests never register.

In live mode WNC opens a separate [NUT LOGIN session](https://networkupstools.org/docs/developer-guide.chunked/net-protocol.html#_login). It checks the connection every 15 seconds and retries after five seconds on failure. If the server accepts the login but restricts or does not recognize the login count query, WNC keeps the session open. Check **Devices** → **Diagnostics** for registration errors. Polling continues independently. Without registration, the primary may cut power before this PC stops.

A failed command keeps the login. Sleep and hibernation leave the login open. If the connection drops, WNC can reconnect on wake. A primary may wait its full HOSTSYNC interval for a sleeping PC. After Windows accepts a shutdown request, WNC releases the login and retries registration on mains recovery or when duplicate suppression expires. A normal exit or configuration restart also closes the connection. The primary can time out. A disconnect does not prove Windows finished shutting down. Allow time for polling, hooks and Windows shutdown when setting `HOSTSYNC`. If the main UPS reports `FSD` just after WNC reads it, an unreachable backup can delay both the current poll and the next one. Allow up to ten extra seconds beyond the group poll interval for those two timeouts. Prefer shutdown for coordinated installations because a suspended PC cannot process a later FSD.

## Local shutdown

Set these properties under `shutdown`. Use [config.example.yaml](../config.example.yaml) as a starting point.

| Property | Default | Meaning |
| --- | --- | --- |
| `action` | `shutdown` | Ordinary battery action. Choose `shutdown`, `hibernate` or `sleep`. |
| `dry_run` | `true` | Report the shutdown decision without sending a shutdown command |
| `reason` | `null` | Optional quoted `shutdown.exe /d` code from this machine’s `shutdown.exe /?` list. For example, `"6:12"` for a power environment failure if available. |
| `force` | `false` | Under **Apps at shutdown**, choose **Close normally** (false) or **Force close** (true). Forced closure can discard unsaved work. |
| `contact_loss_seconds` | `null` | Shut down after losing UPS data during an outage. Set at least twice the main UPS poll interval, up to 604800 seconds, or leave disabled. |
| `battery_below` | `null` | Trigger at or below this percentage, 0–100 |
| `runtime_below_seconds` | `null` | Trigger at or below this remaining battery runtime |
| `on_battery_seconds` | `null` | Trigger after this much continuous time on battery |
| `delay_seconds` | `60` | Wait after any normal trigger before shutdown |

The ordinary thresholds and delay accept integer seconds from 0 to 604800. A null threshold disables that trigger. The example explicitly sets 25% and 300 seconds.

The monitor uses [SetSuspendState](https://learn.microsoft.com/en-us/windows/win32/api/powrprof/nf-powrprof-setsuspendstate) for sleep and hibernation. It needs shutdown rights and Windows support for that power state. Check available states with `powercfg /a`. Windows decides whether it can enter sleep, including on [Modern Standby](https://learn.microsoft.com/en-us/windows/win32/power/system-power-states) hardware. If you select hibernation and Windows reports it is unavailable, WNC warns in `monitor.log` at startup and on the console during `--check`, including in dry run. The warning does not stop monitoring or change your action. The dashboard blocks enabling live hibernation in this case. WNC logs a failed suspend and retries the selected action after 30 seconds if the rule still applies. It does not substitute shutdown for a failed suspend. Wake events stay enabled. Monitoring pauses during suspension. Sleep draws power and can lose work if power fails. Shutdown reasons and forced app closure apply only to shutdown. Emergency and contact-loss requests interrupt a pending suspend and still use shutdown.

### Ordinary countdowns

- On battery (`OB`), the first active trigger starts the delay. As long as every poll confirms at least one trigger, the countdown continues even when the trigger changes. Shutdown requires a fresh qualifying reading. Allow for polling, network delays and the time Windows needs to shut down.
- The monitor remembers low charge and low runtime independently. Each expires after 60 seconds or `3 × (main poll interval + 8)` seconds since its last confirmation, whichever is longer. A reading above its threshold clears that trigger immediately. Restored mains clears both.
- If no trigger can be confirmed because a reading is missing, the dashboard shows **Awaiting UPS reading** while the timer is retained. A gap ends the shared countdown. Each returning trigger resumes from its own first qualifying reading. A new trigger starts its own delay even when it appears alongside a returning one. After a gap, only triggers that contributed to the countdown when you extended it retain that extension. Later triggers can share the extended deadline while the countdown is continuous. A valid `OB` still confirms contact. For unreliable metrics, consider a time-on-battery rule.
- A failed poll reports `unknown`. It cannot trigger ordinary shutdown. Duplicate status, charge, runtime or load fields invalidate the sample. An extended gap without battery confirmation restarts the ordinary timers. Repeated gaps longer than the interval above can prevent ordinary shutdown.
- The monitor logs and clears outage history if the gap between completed polls exceeds the same interval, except when resuming from a suspension the monitor requested. These intervals use a monotonic clock. Cached readings and shutdown requests must pass both wall-clock and monotonic age checks.
- Signed-in users can extend a current ordinary countdown once by 60 seconds or request an immediate poll to skip the remaining delay. A returning metric cannot shorten the extended deadline. A poll that starts after **Run now** must confirm the ordinary countdown still qualifies. An earlier reply can cancel the countdown or report an emergency. An accepted request consumes **Run now**. A failed attempt uses the 30-second retry interval while the same countdown still qualifies. If an emergency shutdown also fails during that countdown, the retry interval starts from the latest failure. Missing readings revoke the shortcut, including during a before-shutdown hook. A stale countdown, missing data or a contact-loss timer cannot authorize either control.
- After a successful suspend, the next ordinary delay starts from fresh readings after the two-minute duplicate suppression window. An intervening emergency shutdown request cannot shorten this window. A change in the [Windows wake timestamp](https://learn.microsoft.com/en-us/windows/win32/api/powerbase/nf-powerbase-callntpowerinformation) confirms resume even if the helper times out. Without a successful helper result or a changed wake timestamp, a pause follows the normal polling gap rules. The monitor stops checking for a wake when the helper fails or reaches its 30-second time limit. If the PC only starts sleeping after that point, an extended gap clears the outage history. Contact-loss protection then needs another confirmed outage reading.

### Urgent requests and retries

- Low battery on battery (`OB LB`) and forced shutdown (`FSD`) bypass thresholds and delay. Calibration (`CAL`) suppresses all triggers except `FSD`. An unambiguous `OL CAL` also counts as restored power. Dry run still applies. A live rule can act immediately after startup or a save.
- The built-in shutdown command uses [Windows shutdown](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) with `shutdown.exe /s /t 0`. It targets this PC. Power restoration cannot recall a command already sent.
- If Windows rejects a command with a shutdown reason, WNC tries once without the reason. The request must still be fresh and qualify for shutdown. Calibration or a newer reading that clears the trigger cancels this retry.
- After Windows accepts a request, the monitor suppresses duplicates for two minutes. If the PC stays on, it can request shutdown again when a rule still qualifies. With `force` off, a worsening condition can prompt an earlier request at low battery and another at `FSD`. The monitor never enables `force` automatically.
- The monitor continues polling during a shutdown attempt. After a failed or timed-out command, attempts at the same or a lower urgency wait at least 30 seconds. A higher urgency bypasses that wait. If an emergency arrives during a command, the monitor checks it again at completion. A fresh emergency can prompt another attempt after failure or an unforced success. A newer valid reading supersedes it. An urgent reading also starts or preserves the ordinary countdown if its trigger is active, except during the two minutes after a successful suspend. If the whole attempt fails and NUT disappears, even after `OB LB` or `FSD`, the monitor needs a new qualifying reading to retry unless you enabled contact-loss shutdown. Changing the NUT connection, polling interval or shutdown rules restarts monitoring and resets timers. Saving only desktop or API preferences preserves the timers.

## Unattended operation

Open applications or signed-in users can prevent an ordinary shutdown, including when the service runs as SYSTEM. Dry run cannot check whether Windows will allow shutdown. Test your intended sign-in and lock states on a disposable PC before relying on unattended operation. Check the dashboard and `monitor.log` for command errors. Enable `force: true` to add [`/f`](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) to the initial request. **This can discard unsaved work.** A “Sent” status confirms only that Windows accepted the request.

If the server or switch may shut down before the PC, consider `contact_loss_seconds: 30` with the default five-second polling interval. This is an independent [loss-of-contact policy](https://networkupstools.org/docs/man/upsmon.conf.html). Allow several polls and network timeouts while leaving enough battery runtime for Windows to shut down. At least two consecutive failed polls are required, even if the first timeout exceeds the limit. Test it in dry run first.

- After confirmed battery power, low battery or forced shutdown, a failed poll checks the time since that last confirmation. The dashboard labels this countdown **Contact loss**. When both requirements are met, the PC requests shutdown without another delay. Failed polls include missing, stale and invalid replies. When enabled, the power API continues to report `unknown`.
- Startup, restored mains power, calibration, an unexplained gap longer than the continuity limit above, and a monitoring restart clear the outage history. A lost connection alone after an online reading cannot cause shutdown. A valid battery reading starts the loss interval over. When WNC suspends the PC during a confirmed outage, a full loss interval starts on resume even after a long sleep. Two failed polls are still required. If the network stays down, the PC can shut down even if mains returned during sleep.
- A network failure can mask restored mains power. With this option enabled the PC may still shut down. By default, the primary does not wait for WNC. See [secondary registration](#secondary-registration). A short `FSD` signal may fall between polls. Allow time for polling and shutdown before the primary cuts power. Use a stable server address and keep the network powered. If the PC never observes the outage it cannot infer one.

## Power event commands

Open **Devices → Power Hooks** locally or from another PC. Set a dashboard password before remote access. WNC serves plain HTTP, so use an encrypted tunnel. For port forwarding, keep [`WNC_HOST`](#environment) at its default and forward to `127.0.0.1` on the monitor PC. If you bind directly to a network address, restart WNC after setting the password and restrict access to trusted clients.

On the monitor PC, run `.\wnc.exe --edit-hooks` in the installation directory. Use the monitor’s `--config` path if set. Run as administrator for the service. Verify the monitor address and the latest dashboard port in `monitor.log` before entering the code. Keep it private. Anyone with a dashboard session and this code can read and change commands that may run as SYSTEM. The code lasts ten minutes or until you save. A new code replaces the previous one.

Choose **Add hook** to set the event, full program path, arguments and delay. Choose **Add argument** for each argument. Paste paths directly, including spaces and backslashes. An empty field passes an empty string. **Edit hooks.yaml** opens the current draft. Form edits replace YAML comments. **Save hooks** applies the file to future events immediately. Jobs already running or waiting for their delay still run.

You can also edit `hooks.yaml` beside the configuration. Protect the folder and scripts with the same permissions as the executable. For an elevated monitor, restrict file creation in that folder to administrators and SYSTEM. Dashboard saves replace the file and inherit folder permissions. Run `.\wnc.exe --check` before restarting to apply external edits. Invalid hooks are logged and skipped at startup. A service runs them as SYSTEM.

```yaml
- event: on_battery
  program: 'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe'
  args:
    - '-NoProfile'
    - '-File'
    - 'C:\UPS\notify.ps1'
- event: online
  after_seconds: 15
  program: 'C:\UPS\report.exe'
  args:
    - 'restored'
- event: before_shutdown
  program: 'C:\UPS\flush.exe'
```

Use an absolute executable path and separate arguments. Repeat an event for multiple commands. Configure up to 64 entries. WNC allows 64 running or delayed commands in total. It logs and skips excess commands without blocking monitoring. No shell expansion is applied. Set `after_seconds` from 0 to 3600 to delay a command after detection. Delayed commands run even if the state changes again. Restarting cancels pending work.

- The six [power states](OPERATIONS.md#read-ups-power-from-another-app) fire on the first sample and on transitions. `pending` fires when a countdown starts. **These hooks run even in dry run.**
- Live power actions, including sleep and hibernation, use the existing hooks at `before_shutdown`, `shutdown` (dispatch) and `after_shutdown` (Windows accepted the request). For sleep and hibernation, Windows may report success only after wake, so `after_shutdown` can run on resume. Before hooks cannot have a delay. They share a two-second budget while polling continues. Other commands have 30 seconds. A shutdown may terminate them earlier.
- Each retry runs the before and dispatch hooks again. Use commands that are safe to repeat. Hook failures are logged. They cannot veto a shutdown. Only run trusted programs. Test with harmless scripts first.
