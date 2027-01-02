# Simulate WNC

Use a source checkout with [Rust and the build tools](../OPERATIONS.md#development) and Python 3.10 or later. On Linux, use `python3` in place of `python`.

```powershell
python dev/simulate.py
```

Open the printed **Dashboard** URL. In the same terminal, type `outage` and press Enter. Watch the charge fall, the countdown start, low battery bypass the delay and mains return. After 50 seconds the UPS is fully charged. Type `online` to restore power early.

**Background runs and agents** need an open input stream. If stdin closes without a command, the script exits with an error. To hold the dashboard open for ten minutes without an interactive terminal, pipe a timed command. The run cleans up automatically when the wait ends.

```powershell
'wait 600' | python dev/simulate.py --state battery
```

```sh
printf 'wait 600\n' | python3 dev/simulate.py --state battery
```

The launcher builds WNC with `test-recorder` and starts a loopback NUT server. Each run gets free ports, a passwordless dashboard, a temporary configuration and three days of simulated history. Each UPS has a daily outage. The last hour has a reading every 30 seconds. Earlier readings are ten minutes apart. The real monitor polls every second. The launcher isolates the copy from your WNC and NUT environment settings, credentials and hooks. Type `quit` or close stdin to stop both processes and delete the temporary files.

**Never point a production monitor at the simulator.** It emits real NUT low battery and forced shutdown flags. Only the recorder build replaces Windows shutdown, sleep and hibernate with file writes. The simulator excludes the desktop window, tray, service installation and updates.

## Change a reading

Commands without a prefix affect `office`, the initial main UPS. Prefix a command with `rack`, `network` or `studio` to change another device. Changing the main UPS in the dashboard does not change the command prefix. The dashboard refreshes after WNC polls the server.

| Command | Result |
| --- | --- |
| `battery 65 900 40` | On battery at 65% charge, 900 seconds remaining and 40% load |
| `countdown` | Start the default 60-second delay. Try **Add 60 seconds** or **Run now** |
| `missing` | Omit charge and runtime during a battery outage |
| `online`, `charging` | Restore mains at full or partial charge |
| `low`, `fsd` | Trigger an urgent request |
| `rack fsd` | Show forced shutdown on a monitor without triggering a PC action |
| `calibration`, `unknown` | Report calibration or conflicting status flags |
| `stale`, `disconnected`, `denied` | Return a NUT stale data, disconnected driver or access error |
| `outage` | Run the automatic discharge and recharge sequence |
| `status` | Print the latest WNC status and recorded requests as one JSON line |

To test backup power, set `network` to **Backup 1** in **Devices** and save. Send `low`. The sidebar should show the online backup and stay idle. Send `network battery` to let the original low battery trigger a dry run. Send `office online` and `network online` to restore both feeds.

Fixed readings accept optional integer charge, runtime and load values in that order. Each command starts from its preset. Use `--state countdown` to start in a specific state.

The dashboard starts in **Dry run**. Use `--record` or turn off **Dry run** in the simulator’s dashboard to exercise power requests. Check `status` or `requests.txt` in the printed folder before quitting. Try **Discover**, **Test connection**, variable descriptions and **Diagnostics**. To test secondary registration, enable **Authentication** and **Register as secondary** for `office` with dry run off. The launcher supplies dummy credentials.

To test **Shut down on UPS contact loss**, set the rule to 5 seconds. Type `battery`, wait for the dashboard to show battery power, then type `stale`. Check `status` after 7 seconds. Use `online` to restore contact.

## Script a run

Keep stdin open for the duration of the run. Send one command per line and allow time for polling between changes. An invalid command or unexpected recorder exit fails the script. Use `quit` or close stdin for cleanup. Force-killing the launcher can leave the recorder and its temporary folder behind.

During `wait`, the launcher detects a recorder exit immediately. While idle at the terminal, it checks on the next command or end of input.

For example, in PowerShell:

```powershell
'countdown', 'wait 2', 'status', 'online', 'wait 2', 'status' | python dev/simulate.py
```

Read lines starting with `{` for JSON. If you set a dashboard password, `status` returns an `error` and the recorded `requests`. The simulator keeps running. Use the dashboard to inspect readings.

For assertions, wait for the expected state as in [the integration test](test_simulate.py). Run it with `python dev/test_simulate.py`.

## Capture documentation screenshots

Screenshot capture and the optional History interaction tests use Playwright and its Chromium headless shell.

```powershell
python -m pip install playwright
python -m playwright install chromium --only-shell
python dev/test_traversal.py
python dev/simulate.py --screenshots target/screenshots
python dev/simulate.py --live --state countdown --action hibernate --delay 180 --endpoint office=192.168.10.20:3493 --endpoint rack=192.168.10.21:3494 --endpoint network=192.168.10.22:3493 --endpoint studio=192.168.10.23:3493 --screenshots target/countdown
```

Repeat `--endpoint UPS=IP:PORT` for each address you want to show. IPv6 works too, for example `--endpoint "rack=[2001:db8::20]:3493"`. Devices without an override show the real loopback address and temporary port. The dashboard, YAML and history use the displayed addresses. All NUT traffic, including **Test connection**, goes to the private simulator on loopback.

These options also work without `--screenshots`. The sidebar and rules reflect the monitor's actual state. Even in **Live** mode (`--live` or `--record`), the recorder only writes power requests to a file.

| Options | Sidebar |
| --- | --- |
| `--live --state countdown --action hibernate --delay 180` | Live, Pending with a three-minute hibernate countdown |
| `--state countdown --action sleep --delay 0` | Dry run, Would sleep |
| `--live --state low` | Live, Sent once the recorder accepts the shutdown |

The delay is in seconds (0–604800, default 60). Allow enough time for all captures. Low battery and forced shutdown bypass the delay and always request shutdown.

Capture opens the dashboard in a clean browser. In the default online state it assigns `network` as **Backup 1** in **Edit Rules**. It tests the rack connection and opens **Add UPS** without saving. It writes or replaces `overview.png`, `rack-history.png`, `shared-settings.png`, `yaml.png`, `rules.png`, `devices.png`, `history.png`, `connection.png` and `add-ups.png` in the selected folder, then exits. Review them before copying them into `docs`. Times use UTC.

## Translate the dashboard

1. Copy a JSON file in `client/static/locales` and name it with the new locale tag. Keep the English keys and translate the values. Preserve each `{{placeholder}}`, command and command-line option. The dashboard keeps inline commands in their original code elements. Use plain text without HTML, ampersands or straight double quotes because charts and themes embed some labels in markup.
2. Include the file in `I18N` in `src/main.rs`. Add the language’s own name to the `language` select in `client/static/index.html`. Use the same tag for the catalog, `lang` and `value`.
3. Run `node --test tests/dashboard.mjs`. Use the simulator to check Preferences, live updates, the calendar, narrow screens and shutdown warnings. Keep sleep, hibernation and shutdown distinct. Check the status column with several UPS states at once. The calendar starts on Monday, the percent sign follows the number, and durations use min and h. Check these conventions and text direction before adding a locale.

English UI text doubles as the fallback. Check the existing context before reusing a key. For example, “Settings” opens the History retention dialog. The dashboard reads static labels from the initial HTML, including dialog templates. For generated text, call `tr("Updated {{time}}", {time})` with a literal English key. Keep raw values such as UPS names, YAML and protocol identifiers out of translation keys. Update all catalogs when a key changes.
