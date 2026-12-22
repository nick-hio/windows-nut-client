# YAML reference

Keep the YAML file and `.env` together in a private, writable directory. The default is the executable’s directory. A missing YAML file is initialized from [config.example.yaml](config.example.yaml) on startup. The limit is 64 KiB. Duplicate keys, aliases and unknown settings are rejected.

Use UTF-8 and one literal `KEY=value` per line in `.env`. Do not add shell quotes or spaces around values. Lines starting with `#` are comments. Use a unique random `WNC_ADMIN_TOKEN` of at least 32 alphanumeric characters on each PC. The first normal startup generates one if both the file and the environment token are absent. Process environment variables take priority. The scheduled task runs under SYSTEM and cannot use your personal environment. Restart after changing credentials.

## Server

| Property | Default | Meaning |
| --- | --- | --- |
| `nut` | Required | One NUT server and UPS per monitor |
| `nut.host` | Required | Hostname or IP reachable from Windows |
| `nut.port` | `3493` | TCP port, 1–65535 |
| `nut.ups` | Required | UPS identifier on the server, 1–100 letters, digits, dots, underscores or hyphens |
| `nut.authenticate` | `false` | Send `NUT_USERNAME` and `NUT_PASSWORD` before reading variables |
| `poll_seconds` | `5` | Seconds between a completed NUT read and the next poll, 1–60 |
| `keep_running_on_close` | `true` | Hide the Windows app window in the taskbar tray on close. Set to `false` to stop the monitor on close. Applies only to direct desktop launches. |
| `power_api_enabled` | `true` | Allow local apps to read `/api/power` without a token. When disabled, reads return HTTP 404. |
| `shutdown` | Required | Rules for the PC running this monitor |

The five-second poll timeout includes DNS, connection attempts and reading the response. If DNS is unreliable during outages or returns unreachable addresses, use a stable server IP.

The client reads [NUT variables](https://networkupstools.org/docs/developer-guide.chunked/net-protocol.html) over plain TCP. Restrict this traffic to a trusted network or tunnel. Authentication does not encrypt it. Use a read-only account where needed. Protect dashboard access like access to the configuration files. An administrator can redirect the server connection and enable shutdown.

## Local shutdown

Set these properties under `shutdown`. Use [config.example.yaml](config.example.yaml) as a starting point.

| Property | Default | Meaning |
| --- | --- | --- |
| `dry_run` | `true` | Report the shutdown decision without sending a shutdown command |
| `force` | `false` | Force applications to close during shutdown. Unsaved work can be lost. |
| `contact_loss_seconds` | `null` | Shut down after losing UPS data during an outage. Set at least twice `poll_seconds`, up to 604800 seconds, or leave disabled. |
| `battery_below` | `null` | Trigger at or below this percentage, 0–100 |
| `runtime_below_seconds` | `null` | Trigger at or below this remaining battery runtime |
| `on_battery_seconds` | `null` | Trigger after this much continuous time on battery |
| `delay_seconds` | `60` | Wait after any normal trigger before shutdown |

The ordinary thresholds and delay accept integer seconds from 0 to 604800. A null threshold disables that trigger. The example explicitly sets 25% and 300 seconds.

### Ordinary countdowns

- On battery (`OB`), the first active trigger starts the delay. As long as every poll confirms at least one trigger, the countdown continues even when the trigger changes. Shutdown requires a fresh qualifying reading. Allow for polling, network delays and the time Windows needs to shut down.
- The monitor remembers low charge and low runtime independently. Each expires after 60 seconds or `3 × (poll_seconds + 8)` seconds since its last confirmation, whichever is longer. A reading above its threshold clears that trigger immediately. Restored mains clears both.
- If no trigger can be confirmed because a reading is missing, the dashboard shows **Awaiting UPS reading** while the timer is retained. A gap ends the shared countdown. Each returning trigger resumes from its own first qualifying reading. A new trigger starts its own delay even when it appears alongside a returning one. A valid `OB` still confirms contact. For unreliable metrics, consider a time-on-battery rule.
- A failed poll reports `unknown`. It cannot trigger ordinary shutdown. Duplicate status, charge, runtime or load fields invalidate the sample. An extended gap without battery confirmation restarts the ordinary timers. Repeated gaps longer than the interval above can prevent ordinary shutdown.
- The monitor logs and clears outage history if the gap between completed polls exceeds the same interval. These intervals use a monotonic clock. Cached readings and shutdown requests must pass both wall-clock and monotonic age checks.

### Urgent requests and retries

- Low battery on battery (`OB LB`) and forced shutdown (`FSD`) bypass thresholds and delay. Calibration (`CAL`) suppresses all triggers except `FSD`. An unambiguous `OL CAL` also counts as restored power. Dry run still applies. A live rule can act immediately after startup or a save.
- The only command is [Windows shutdown](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) with `shutdown.exe /s /t 0`. It targets this PC. Power restoration cannot recall a command already sent.
- After Windows accepts a request, the monitor suppresses duplicates for two minutes. If the PC stays on, it can request shutdown again when a rule still qualifies. With `force` off, a worsening condition can prompt an earlier request at low battery and another at `FSD`. The monitor never enables `force` automatically.
- The monitor continues polling during a shutdown attempt. After a failed or timed-out command, attempts at the same or a lower urgency wait at least 30 seconds. A higher urgency bypasses that wait. If an emergency arrives during a command, the monitor checks it again at completion. A fresh emergency can prompt another attempt after failure or an unforced success. A newer valid reading supersedes it. An urgent reading also starts or preserves the ordinary countdown if its trigger is active. If a command fails and NUT disappears, even after `OB LB` or `FSD`, the monitor needs a new qualifying reading to retry unless you enabled contact-loss shutdown. Changing the NUT connection, polling interval or shutdown rules restarts monitoring and resets timers. Saving only desktop or API preferences preserves the timers.

## Unattended operation

Open applications or signed-in users can prevent an ordinary shutdown, including when the task runs as SYSTEM. Dry run cannot check whether Windows will allow shutdown. Test your intended sign-in and lock states on a disposable PC before relying on unattended operation. Check the dashboard and `monitor.log` for command errors. Enable `force: true` to add [`/f`](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) to the initial request. **This can discard unsaved work.** A “Sent” status confirms only that Windows accepted the request.

If the server or switch may shut down before the PC, consider `contact_loss_seconds: 30` with the default five-second polling interval. This is an independent [loss-of-contact policy](https://networkupstools.org/docs/man/upsmon.conf.html). Allow several polls and network timeouts while leaving enough battery runtime for Windows to shut down. At least two consecutive failed polls are required, even if the first timeout exceeds the limit. Test it in dry run first.

- After confirmed battery power, low battery or forced shutdown, a failed poll checks the time since that last confirmation. The dashboard labels this countdown **Contact loss**. When both requirements are met, the PC requests shutdown without another delay. Failed polls include missing, stale and invalid replies. When enabled, the power API continues to report `unknown`.
- Startup, restored mains power, calibration, a gap between completed poll attempts longer than the continuity limit above, and a monitoring restart clear the outage history. A lost connection alone after an online reading cannot cause shutdown. A valid battery reading starts the loss interval over.
- A network failure can mask restored mains power. With this option enabled the PC may still shut down. This client polls NUT without registering as a secondary. The primary does not wait for it. A short `FSD` signal may fall between polls. Allow time for polling and shutdown before the primary cuts power. Use a stable server address and keep the network powered. If the PC never observes the outage it cannot infer one.
