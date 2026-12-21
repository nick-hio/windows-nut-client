# YAML reference

Keep the YAML file, `.env` and optional `keys` folder together in a private, writable directory. The default is the executable’s directory. A missing YAML file is initialized from [config.example.yaml](config.example.yaml) on startup. The limit is 64 KiB. Duplicate keys, aliases and unknown settings are rejected.

Use UTF-8 and one literal `KEY=value` per line in `.env`. Do not add shell quotes or spaces around values. Lines starting with `#` are comments. Process environment variables take priority. The scheduled task runs under SYSTEM and cannot use your personal environment. Restart after changing credentials.

## Server

| Property | Default | Meaning |
| --- | --- | --- |
| `nut` | Required | One NUT server and UPS per monitor |
| `nut.host` | Required | Hostname or IP reachable from Windows |
| `nut.port` | `3493` | TCP port, 1–65535 |
| `nut.ups` | Required | UPS identifier on the server, 1–100 letters, digits, dots, underscores or hyphens |
| `nut.authenticate` | `false` | Send `NUT_USERNAME` and `NUT_PASSWORD` before reading variables |
| `poll_seconds` | `5` | Seconds from a completed NUT read to the next poll, 1–60 |
| `machines` | Required | Map of 1–64 machine IDs to rule sets |

The client reads [NUT variables](https://networkupstools.org/docs/developer-guide.chunked/net-protocol.html) over plain TCP. Restrict this traffic to a trusted network or tunnel. Authentication does not encrypt it. Use a read-only account where needed. Protect dashboard access like access to the configuration files. An administrator can redirect the server connection and enable shutdown.

## Machine properties

Each key under `machines` must start with a lowercase ASCII letter. Use up to 48 lowercase letters, digits or underscores. Quote IDs such as `"on"` that YAML can interpret as booleans.

| Property under `machines.<id>` | Default | Meaning |
| --- | --- | --- |
| `method` | `powershell` | `local` (this PC, at most once), `powershell` or `ssh` |
| `dry_run` | `true` | Report the shutdown decision without sending a shutdown command |
| `battery_below` | `null` | Trigger at or below this percentage, 0–100 |
| `runtime_below_seconds` | `null` | Trigger at or below this remaining battery runtime |
| `on_battery_seconds` | `null` | Trigger after this much continuous time on battery |
| `delay_seconds` | `60` | Wait after any normal trigger before shutdown |
| `ssh` | SSH only | Required connection settings for SSH |
| `ssh.host` | Required for SSH | Windows hostname or IP |
| `ssh.port` | `22` | SSH port, 1–65535 |
| `ssh.user` | Required for SSH | Windows account with permission to shut down |

Machine time settings are integer seconds from 0 to 604800. A null threshold disables that trigger. The sample explicitly sets 25% and 300 seconds.

- Normal triggers apply on battery (`OB`). Any active trigger starts the delay. Missing readings do not satisfy a threshold.
- Power restoration (`OL`), loss of all active triggers, or unavailable data cancels the countdown. A save or restart resets timers. Only a new sample can advance a countdown. A gap longer than `poll_seconds + 8` seconds resets both the time on battery and the delay. Duplicate status, charge, runtime or load readings invalidate the sample.
- Low battery on battery (`OB LB`) and forced shutdown (`FSD`) bypass thresholds and delay. Dry run still applies.
- Allow for NUT sampling, network delays, the agent's five-second polling interval and Windows shutdown time when choosing values. A dispatched [Windows shutdown](https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/shutdown) uses `shutdown.exe /s /t 0`. Power restoration cannot recall it. Applications can block shutdown.
- A successful local or SSH request is latched until online power returns or monitoring restarts. Failed requests retry after at least 30 seconds while the rule remains active. A PowerShell agent suppresses duplicate successful requests until it sees online power or restarts.

## Coordinating shutdown

**Set the monitor PC to shut down last.** Use earlier thresholds or shorter delays on remote PCs. A local rule cannot protect a remote PC whose own rule has yet to trigger. Allow enough battery runtime for both delivery and Windows shutdown.

The monitor publishes triggered PowerShell decisions and starts SSH attempts before local shutdown. It allows six seconds from publication for agents to poll and waits for SSH attempts in parallel. The total wait is capped at seven seconds from the local trigger, including for low battery or forced shutdown. Local-only rules have no coordination delay. Polling continues during the wait. Power recovery or unavailable data cancels a pending local request.

This window gives agents a chance to poll. It cannot guarantee delivery to a slow or disconnected machine. An SSH retry needs at least 30 seconds, so schedule remote rules earlier if retries matter. A save restarts monitoring and cancels in-flight attempts. It cannot undo commands already received.

## Mixed example

```yaml
nut:
  host: ups.example.com
  ups: ups
poll_seconds: 5
machines:
  desktop:
    method: local
    dry_run: true
    on_battery_seconds: 180
    delay_seconds: 30
  office_pc:
    method: powershell
    dry_run: true
    on_battery_seconds: 120
  workstation:
    method: ssh
    dry_run: true
    on_battery_seconds: 90
    runtime_below_seconds: 600
    ssh:
      host: workstation.example.com
      port: 22
      user: upsoperator
```

Set a separate `WNC_AGENT_<UPPERCASE_ID>` token for every PowerShell machine. This example needs `WNC_AGENT_OFFICE_PC` and `WNC_ADMIN_TOKEN`. Use unique random alphanumeric strings of at least 32 characters. Restart the monitor after adding tokens, then save the new machines. Install each agent with its matching `-Machine` and `-Server`.

For SSH, enable OpenSSH Server on the Windows target and authorize a dedicated key. Restrict that account and key to shutdown where possible. Install the Windows OpenSSH client on the monitor PC. Place a passphrase-free private key at `keys/<id>` and independently verified host keys in `keys/known_hosts`. For a nonstandard port use `[host]:port` in that file. Grant the monitoring account read access to both files. Restrict private keys to that account. Dry run skips SSH entirely. Verify key access separately before going live.
