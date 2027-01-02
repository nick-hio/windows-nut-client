<h1 align="center">
  <img src="docs/wnc.png" alt="" width="88" height="88"><br>
  Windows NUT Client
</h1>

Monitor multiple UPS devices through Network UPS Tools (NUT). Each Windows PC can use its own shutdown rules, even when several PCs share one UPS. Each client controls only its own PC.

![Overview with a main UPS, a backup and two monitor-only devices](docs/overview.png)

## Run on Windows

Download **windows-nut-client-x64.zip** from the [latest release](https://github.com/nick-hio/windows-nut-client/releases/latest). For changes still on `dev`, [build that branch from source](OPERATIONS.md#development).

Extract the package to a private, writable folder. Protect the executable, settings and credentials. Anyone with dashboard access can control shutdown.

Choose **one** way to run the monitor on each PC.

- **While signed in**, open `wnc.exe` and select **Open dashboard**. Closing the window keeps monitoring in the tray by default. Choose **Exit** from the tray to stop. Signing out stops monitoring.
- To monitor **before sign-in and after sign-out**, [install the Windows service](OPERATIONS.md#start-at-system-startup). To switch from the desktop app, save UPS passwords in **Devices**, connect to mains and select **Run unattended**. The service runs as SYSTEM. History and hooks stay in the original folder.

The dashboard starts in English (US). To use German, Spanish or French, open **Preferences → Language** and select **Save changes**. The choice stays in this browser.

## Connect to your UPS

On first launch, the monitor creates `config.yaml` beside the running executable. The dashboard opens without a password by default. **Any local user can manage the monitor until you set a password.** On a shared PC, set a password in a private desktop installation before switching to the service. Avoid system-wide password variables because other users can read them.

If NUT requires a login, select the UPS in **Devices**, open **Connection**, turn on **Authentication** and enter the username and password. Windows encrypts [saved device passwords](CONFIGURATION.md#device-logins). The dashboard never displays them again. Use the local dashboard or an encrypted tunnel when entering passwords.

NUT sends credentials in plain text. Use a trusted network or tunnel. For a [shared login](OPERATIONS.md#shared-nut-login), save the server and port before adding environment credentials.

1. Open the [local dashboard](http://127.0.0.1:8080/). Use your chosen port if you changed it.
2. If prompted, sign in with your existing password or the initial `WNC_ADMIN_TOKEN` value. To add a password later, select **Preferences → Access → Set password**. Use 12 to 256 characters.
3. Open **Devices** and select **Connection** beside **History**. Enter the **NUT server** address.
4. Check the port (default `3493`). Leave the poll interval blank to use **Shared Settings** (5 seconds by default). Turn on **Authentication** if required.
5. Select **Discover** and choose a UPS, or type the **UPS name**. Discovery uses the connection fields on screen. It does not scan the network.
6. Select **Test connection**. This reads the UPS once with the proposed settings. It leaves the saved configuration and running monitor unchanged.
7. After **Connection successful**, select **Save changes**. Check the readings on **Overview**.

For a coordinated shutdown, see [secondary registration](CONFIGURATION.md#secondary-registration). **Test connection** checks read access only. Check **Devices** for the actual registration status.

![Successful connection test for a monitor-only UPS](docs/connection.png)

### Monitor additional UPS devices

The sidebar shows the main UPS and any active backup. The main UPS supplies the shutdown readings, tray icon, diagnostics and public power API. Select a UPS beside **Power History** to switch the chart and power events together. **View history** opens that device and time range.

1. In **Devices**, select **Add UPS**. Check the server and port. For authentication on a different server, enter a login for this UPS.
2. Discover or enter another UPS name. Select **Test connection**, then **Add UPS**.
3. Open **Connection** and select **Assign as Main UPS** to change which UPS controls shutdown. The previous main becomes monitor-only. Review NUT secondary registration after switching.
4. For a second power feed, choose **Backup 1** under **Power source**. Add more feeds in priority order. Leave unrelated devices on **Monitor Only**. Save your changes.

**Only select backups that actually power this machine.** Any [online backup](CONFIGURATION.md#multiple-ups-devices) cancels a countdown and prevents WNC from starting a power action, even on low battery or forced shutdown. Test with **Dry run** enabled first.

To edit or remove a UPS, open **Connection** for that UPS in **Overview** or **Devices**. Choose **Save changes** to apply edits. To remove a device, select **Remove UPS** and confirm. WNC keeps its history. Set the default poll interval in **Shared Settings**. Each UPS can [override the default](CONFIGURATION.md#multiple-ups-devices). History retention applies to every device.

## Set shutdown rules

Select **Edit Rules** in the sidebar. Choose a shutdown reason from the codes Windows reports, or keep the system default. See [power event commands](CONFIGURATION.md#power-event-commands) for local scripts. Leave **Dry run** on while testing. When a rule triggers shutdown, you’ll see **Would shut down**. The PC stays on.

Choose **Shut down**, **Hibernate** or **Sleep** for ordinary battery rules. Windows must support the chosen action. Monitoring pauses while the PC is suspended. Sleep still consumes power and can lose unsaved work if the UPS runs out. Low battery, forced shutdown and configured contact loss request shutdown unless an online backup blocks the action.

During an ordinary countdown, **Add 60 seconds** extends it once. **Run now** skips the remaining delay if the UPS still qualifies on the next check. Restored mains cancels a pending request. Both controls respect dry run.

With the initial settings, either threshold starts a 60-second delay while the UPS runs on battery.

| Rule | Initial threshold |
| --- | --- |
| Battery at or below | 25% |
| Runtime at or below | 5 minutes |
| Time on battery | Off |

Under **Power sources**, choose **Main UPS** on another device to switch the main UPS. You can also assign backup priorities or select **Monitor Only**. These changes take effect when you save the rules.

Choose minutes or seconds for runtime and time on battery. Select **Save changes** and check the rule summary in the sidebar.

<img src="docs/rules.png" width="900" alt="Edit Rules with Dry run on, Shut down selected, a 25% charge threshold, 5 minutes of runtime and a 60-second delay" />

### Before you turn off Dry run

- Keep the NUT server and network powered during outages.
- For the Windows service, verify monitoring after a restart and a cold start.
- Check that the monitor account can shut down Windows. Open apps or signed-in users can block shutdown.
- Review [unattended operation](CONFIGURATION.md#unattended-operation). **Shut down on UPS contact loss** skips the action delay during an outage. Under **Apps at shutdown**, **Force close** can discard unsaved work. Both are off by default.

**Save your work first.** Turning off **Dry run** and saving can shut down Windows immediately. A rule may already apply.

Low battery while on battery (`OB LB`) and forced shutdown (`FSD`) bypass the normal thresholds and delay. See [urgent requests and retries](CONFIGURATION.md#urgent-requests-and-retries).

## Guides

- [Readings and diagnostics](OPERATIONS.md#inspect-the-ups) · [Power history and retention](OPERATIONS.md#review-power-history)
- [Password recovery](OPERATIONS.md#change-or-recover-a-password) · [Service management](OPERATIONS.md#windows-service) · [Troubleshooting](OPERATIONS.md#troubleshooting) · [Updates](OPERATIONS.md#in-app-updates)
- [Settings and hooks](OPERATIONS.md#manage-settings) · [Configuration reference](CONFIGURATION.md) · [Command line](OPERATIONS.md#command-line)
- [Power API](OPERATIONS.md#read-ups-power-from-another-app) is enabled by default. It shares the dashboard listener and requires no token.

## Development

[Build and test WNC](OPERATIONS.md#development) with stable Rust and the Windows x64 MSVC build tools. To try it without hardware, run `python dev/simulate.py` from a source checkout. Open PRs against `dev`. Only promotion to `main` publishes a release.
