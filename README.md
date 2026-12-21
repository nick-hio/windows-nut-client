# windows-nut-client

Monitor a Network UPS Tools (NUT) server from a Linux container and shut down one or more Windows PCs during a power outage. Use the dashboard to edit shutdown rules or manage the same configuration in YAML.

![Dashboard showing UPS charge, runtime, load and three Windows machines](docs/screenshots/overview.png)

Use **Time zone** to change the dates and times shown for **Updated** and **Last seen**. The dashboard defaults to your browser’s local time and remembers your choice in that browser. State files stay in UTC.

| Method | Windows setup | Local power file |
| --- | --- | --- |
| PowerShell | A startup task polls the container every five seconds. Works on the Docker host or a remote PC. | Yes |
| SSH | The container connects to Windows OpenSSH when shutdown is due. | No |

## Start on a Windows Docker host

Use Docker Compose with Linux containers and an existing NUT server. Start with one machine named `desktop`. The sample has **dry run enabled**.

1. From the repository root, run these commands in PowerShell.

   ```powershell
   Copy-Item .env.example .env
   New-Item -ItemType Directory config
   Copy-Item config.example.yaml config\config.yaml
   ```

2. In `.env`, set `WNC_ADMIN_TOKEN` and `WNC_AGENT_DESKTOP` to different random alphanumeric values of at least 32 characters. Use a password manager. Keep this file private. In `config\config.yaml`, set `nut.host` and `nut.ups` to the server address and UPS name as seen from Docker. For a Linux host, give UID 10001 write access to the config directory and read access to its files.
3. Run `docker compose up -d --build`. Open [the dashboard](http://127.0.0.1:8080) and sign in with the admin token. Check the status and battery reading. An unknown state can mean a wrong name, a NUT access restriction, or an unreachable server. Check `docker compose logs client` for startup errors.
4. Review the scripts in [windows](windows) and run the installer from an elevated Windows PowerShell 5.1 session. Enter the **machine token** when prompted.

   ```powershell
   powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\Install.ps1
   ```

5. Verify that **Last seen** updates and [read the state file](#read-the-state-file). Check your rules in dry run. When ready, open **Edit rules**, clear **Dry run**, and save. A live rule can shut down a machine immediately if its condition already applies. Save your work first.

The Windows task runs as SYSTEM at boot and starts immediately after installation. If Docker starts only after sign-in, monitoring on that host begins only once Docker and the container are running. Check restart behavior before relying on this setup. Keep the NUT server and network path powered during outages.

## Custom installation

Choose new local folders under trusted, existing parents. Regular users must not be able to replace the installed scripts or their parent folders. Use NTFS. The defaults are `%ProgramData%\WindowsNUTClient` and its `state` subdirectory.

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File .\windows\Install.ps1 `
  -InstallDirectory 'C:\ProgramData\UPS Agent' `
  -StateDirectory 'C:\ProgramData\UPS State' `
  -Machine desktop -Server http://127.0.0.1:8080
```

The installer creates one task called `WindowsNUTClient`. Only SYSTEM and administrators get access to the scripts and machine token. Local users get read access to the state directory. Use a trusted HTTPS endpoint for a remote agent. The supplied Compose file binds to loopback. For remote access, use a TLS reverse proxy that forwards the Authorization header and restrict access to trusted clients. Only expose the relevant `/api/agent/<name>` routes to remote machines.

To uninstall, run the **installed** `Uninstall.ps1` as administrator. It removes the task, agent and settings. Remove the remaining uninstall script and state files manually after checking the paths. To reinstall, choose fresh directories or remove the old ones first.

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

See the [YAML reference](CONFIGURATION.md) for every property, timing, credentials and a mixed PowerShell and SSH example.

**Configuration** edits the full YAML. **Edit rules** changes one machine and rewrites the YAML with normalized formatting, removing comments. Both validate before saving, keep the previous file in `config/config.yaml.bak` and restart monitoring. Direct file edits require `docker compose restart client`. After environment changes, run `docker compose up -d --force-recreate`.

<img src="docs/screenshots/shutdown-rules.png" width="640" alt="Shutdown rules for a desktop with battery and runtime thresholds, a 30-second delay and dry run enabled">

## Development

Use Python 3.14. Run `python -m pip install -r requirements.txt pytest httpx2`, `python -m pytest -q`, and `pwsh -File tests/agent.ps1`. Windows CI also exercises installation and removal on a disposable runner. Tests never request a real shutdown.

To run the short integration test from PowerShell with Docker in Linux container mode, use a local test image.

```powershell
docker build -t windows-nut-client:test .
.\tests\integration.ps1
```

The test runs two temporary agents against a simulated UPS. It checks separate thresholds, countdown cancellation, low battery, malformed and stalled replies, and recovery after the container stops and starts. It uses a loopback port and replaces the shutdown executable in each test copy with a recorder. No administrator access or live UPS is required.

Compose builds locally. After successful checks on a push to main, the workflow publishes a Linux amd64 image to GitHub Container Registry under the repository path with `latest` and commit SHA tags. Check package visibility before relying on anonymous pulls.
