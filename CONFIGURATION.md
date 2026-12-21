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
| `shutdown` | Required | Rules for the PC running this monitor |

The client reads [NUT variables](https://networkupstools.org/docs/developer-guide.chunked/net-protocol.html) over plain TCP. Restrict this traffic to a trusted network or tunnel. Authentication does not encrypt it. Use a read-only account where needed. Protect dashboard access like access to the configuration files. An administrator can redirect the server connection and enable shutdown.

## Local shutdown

Set these properties under `shutdown`. Use [config.example.yaml](config.example.yaml) as a starting point. Older `machines` sections and target-specific settings are rejected.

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

- On battery (`OB`), any active trigger starts the delay. Only fresh readings can satisfy a threshold. Allow for polling, network delays and the time Windows needs to shut down.
- Online power (`OL`) or explicit recovery of all active triggers cancels the ordinary countdown. A failed poll reports `unknown`. It cannot trigger an ordinary shutdown. Intermittent failures preserve ordinary timers for up to 60 seconds or `3 × (poll_seconds + 8)` seconds since the last confirmed battery reading, whichever is longer. The next valid reading must confirm the trigger before shutdown. Longer interruptions restart the ordinary timers. Repeated gaps beyond this limit can prevent ordinary shutdown. A gap between completed poll attempts longer than the same limit clears all outage history and writes a log entry. These intervals use a monotonic clock. Cached readings and shutdown requests must pass both wall-clock and monotonic age checks. Duplicate status, charge, runtime or load readings invalidate the sample.
- If a low charge or runtime reading disappears while `OB` continues, the dashboard shows **Awaiting UPS reading**. The monitor retains that countdown for the same interval measured from the last qualifying reading. The missing metric must confirm the threshold again before it can trigger shutdown. A reading above its threshold clears that trigger. If a different trigger first qualifies while waiting, it starts a new delay. A valid `OB` still confirms contact. For UPS devices with unreliable metrics, consider a time-on-battery rule.
- Low battery on battery (`OB LB`) and forced shutdown (`FSD`) bypass thresholds and delay. Calibration (`CAL`) suppresses all triggers except `FSD`. An unambiguous `OL CAL` also counts as restored power. Dry run still applies. A live rule can act immediately after startup or a save.
- The only command is [Windows shutdown](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) with `shutdown.exe /s /t 0`. It targets this PC. Power restoration cannot recall a command already sent.
- After Windows accepts a request, the monitor suppresses duplicates for two minutes. If the PC stays on, it can request shutdown again when a rule still qualifies. With `force` off, a worsening condition can prompt an earlier request at low battery and another at `FSD`. The monitor never enables `force` automatically.
- The monitor continues polling during a shutdown attempt. After a failed or timed-out command, attempts at the same or a lower urgency wait at least 30 seconds. A higher urgency bypasses that wait. If an emergency arrives during a command, the monitor checks it again at completion. A fresh emergency can prompt another attempt after failure or an unforced success. A newer valid reading supersedes it. An urgent reading also starts or preserves the ordinary countdown if its trigger is active. If a command fails and NUT disappears, even after `OB LB` or `FSD`, the monitor needs a new qualifying reading to retry unless you enabled contact-loss shutdown. Saving changes restarts monitoring and resets timers.

## Unattended operation

Open applications or signed-in users can prevent an ordinary shutdown, including when the task runs as SYSTEM. Dry run cannot check whether Windows will allow shutdown. Test your intended sign-in and lock states on a disposable PC before relying on unattended operation. Check the dashboard and `monitor.log` for command errors. Enable `force: true` to add [`/f`](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) to the initial request. **This can discard unsaved work.** A “Sent” status confirms only that Windows accepted the request.

If the server or switch may shut down before the PC, consider `contact_loss_seconds: 30` with the default five-second polling interval. This is an independent [loss-of-contact policy](https://networkupstools.org/docs/man/upsmon.conf.html). Allow several polls and network timeouts while leaving enough battery runtime for Windows to shut down. At least two consecutive failed polls are required, even if the first timeout exceeds the limit. Test it in dry run first.

- After confirmed battery power, low battery or forced shutdown, a failed poll checks the time since that last confirmation. Once the limit is reached and at least two consecutive polls have failed, the PC requests shutdown without another delay. Failed polls include missing, stale and invalid replies. The power API continues to report `unknown`.
- Startup, restored mains power, calibration, a gap between completed poll attempts longer than the continuity limit above, and a save or restart clear the outage history. A lost connection alone after an online reading cannot cause shutdown. A valid battery reading starts the loss interval over.
- A network failure can mask restored mains power. With this option enabled the PC may still shut down. This client polls NUT without registering as a secondary. The primary does not wait for it. A short `FSD` signal may fall between polls. Allow time for polling and shutdown before the primary cuts power. Use a stable server address and keep the network powered. If the PC never observes the outage it cannot infer one.
