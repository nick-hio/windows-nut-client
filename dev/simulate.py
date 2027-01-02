"""Run WNC against a private, controllable NUT server. See dev/README.md."""

import argparse
from contextlib import closing, contextmanager
from http.client import HTTPConnection, HTTPException
from ipaddress import ip_address
import json
import math
import os
from pathlib import Path
import re
import shutil
import signal
import socketserver
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time


ROOT = Path(__file__).resolve().parents[1]
HOST = "127.0.0.1"
# Model, rated watts, load %, initial state
DEVICES = {
    "office": ("Tower 1500", 900, 34, "online"),
    "rack": ("Rack 2200", 1980, 58, "battery"),
    "network": ("Compact 850", 510, 21, "online"),
    "studio": ("Tower 1000", 600, 43, "calibration"),
}
# Status flags, charge %, runtime in seconds
STATES = {
    "online": ("OL", 100, 2460),
    "battery": ("OB DISCHRG", 72, 1210),
    "countdown": ("OB DISCHRG", 22, 240),
    "low": ("OB LB", 8, 70),
    "fsd": ("FSD OB", 6, 45),
    "calibration": ("OB CAL", 91, 1860),
    "charging": ("OL CHRG", 56, 830),
    "missing": ("OB", None, None),
    "unknown": ("OL OB", None, None),
}
FAULTS = {"stale": "DATA-STALE", "disconnected": "DRIVER-NOT-CONNECTED", "denied": "ACCESS-DENIED"}
MODES = [*STATES, *FAULTS, "outage"]
HELP = f"""[UPS] STATE [charge% [runtime_seconds [load%]]]
UPS: {', '.join(DEVICES)} (default office)
STATE: {', '.join(MODES)}
Other commands: status, wait SECONDS, help, quit"""


def reading(mode, overrides, started):
    if mode == "outage":
        elapsed = int(time.monotonic() - started)
        if elapsed < 24:
            return "OB DISCHRG", 90 - 3 * elapsed, 900 - 30 * elapsed
        if elapsed < 30:
            return STATES["low"]
        if elapsed < 50:
            return "OL CHRG", 10 + 4 * (elapsed - 30), 120 + 100 * (elapsed - 30)
        return STATES["online"]
    flags, charge, runtime = STATES[mode]
    return flags, overrides.get("charge", charge), overrides.get("runtime", runtime)


def variables(ups, mode, overrides, started):
    flags, charge, runtime = reading(mode, overrides, started)
    model, watts, load, _ = DEVICES[ups]
    load = overrides.get("load", load)
    mains = "OL" in flags.split()
    return {
        "device.mfr": ("Summit Power", "Manufacturer"),
        "device.model": (model, "Model name"),
        "device.serial": (f"DEMO-{ups.upper()}", "Device serial number"),
        "driver.name": ("usbhid-ups", "Driver name"),
        "ups.firmware": ("2.4.1", "Firmware version"),
        "ups.status": (flags, "UPS status flags"),
        "ups.load": (load, "Load as a percentage of rated power"),
        "ups.realpower": (round(watts * load / 100), "Active power (W)"),
        "ups.power": (round(watts * load / 90), "Apparent power (VA)"),
        "ups.temperature": (31, "UPS temperature (C)"),
        "battery.charge": (charge, "Battery charge (%)"),
        "battery.runtime": (runtime, "Estimated runtime (seconds)"),
        "battery.temperature": (26, "Battery temperature (C)"),
        "battery.voltage": (26.8 if mains else 24.2, "Battery voltage (V)"),
        "input.voltage": (121.4 if mains else 0, "Utility voltage (V)"),
        "input.frequency": (60 if mains else 0, "Utility frequency (Hz)"),
        "output.voltage": (120, "Output voltage (V)"),
        "output.frequency": (60, "Output frequency (Hz)"),
    }


class NutHandler(socketserver.StreamRequestHandler):
    def handle(self):
        self.connection.settimeout(30)
        try:
            self.serve_commands()
        except (ConnectionError, TimeoutError):
            pass  # The client disconnected or left the socket idle.

    def serve_commands(self):
        username_ok = authenticated = False
        while line := self.rfile.readline(1024):
            command = line.decode("ascii", errors="replace").strip()
            if command.startswith("USERNAME "):
                username_ok = command == 'USERNAME "demo"'
                reply = "OK" if username_ok else "ERR ACCESS-DENIED"
            elif command.startswith("PASSWORD "):
                authenticated = username_ok and command == 'PASSWORD "simulation"'
                reply = "OK" if authenticated else "ERR ACCESS-DENIED"
            elif command == "LIST UPS":
                rows = [f'UPS {name} "{model}"' for name, (model, *_) in DEVICES.items()]
                reply = "\n".join(["BEGIN LIST UPS", *rows, "END LIST UPS"])
            elif command == "VER":
                reply = "Network UPS Tools upsd 2.8.2 - https://www.networkupstools.org/"
            elif command in ("NETVER", "PROTVER"):
                reply = "1.3"
            elif command == "LOGOUT":
                return
            else:
                reply = self.query(command.split(), authenticated)
            self.wfile.write((reply + "\n").encode())

    def query(self, parts, authenticated):
        match parts:
            case ["LOGIN", ups] if ups in DEVICES:
                return "OK" if authenticated else "ERR ACCESS-DENIED"
            case ["GET", "NUMLOGINS", ups] if ups in DEVICES:
                return f"NUMLOGINS {ups} 1"
            case ["GET", "DESC", ups, key] if ups in DEVICES:
                fields = variables(ups, "online", {}, 0)
                if key in fields:
                    return f'DESC {ups} {key} "{fields[key][1]}"'
                return "ERR VAR-NOT-SUPPORTED"
            case ["LIST", "VAR", ups] if ups in DEVICES:
                mode, overrides, started = self.server.states[ups]
                if mode in FAULTS:
                    return "ERR " + FAULTS[mode]
                fields = variables(ups, mode, overrides, started)
                rows = [f'VAR {ups} {key} "{value}"' for key, (value, _) in fields.items()
                        if value is not None]
                return "\n".join([f"BEGIN LIST VAR {ups}", *rows, f"END LIST VAR {ups}"])
            case ["LIST", "VAR", _] | ["LOGIN", _] | ["GET", "DESC", _, _] | ["GET", "NUMLOGINS", _]:
                return "ERR UNKNOWN-UPS"
            case _:
                return "ERR UNKNOWN-COMMAND"


class NutServer(socketserver.ThreadingTCPServer):
    daemon_threads = True

    def __init__(self):
        super().__init__((HOST, 0), NutHandler)
        self.states = {name: (state, {}, 0) for name, (*_, state) in DEVICES.items()}

    def change(self, words):
        ups = words.pop(0) if words[0] in DEVICES else "office"
        if not words or words[0] not in MODES or len(words) > 4:
            raise ValueError(HELP)
        mode, *numbers = words
        if numbers and mode not in STATES:
            raise ValueError("Overrides require a fixed reading")
        overrides = {}
        for key, limit, value in zip(("charge", "runtime", "load"), (100, 31536000, 1000), numbers):
            if not 0 <= int(value) <= limit:
                raise ValueError(f"{key} must be between 0 and {limit}")
            overrides[key] = int(value)
        self.states[ups] = mode, overrides, time.monotonic()


def endpoint(value):
    name, _, address = value.partition("=")
    host, _, port = address.rpartition(":")
    if name not in DEVICES or not port.isdecimal() or not 1 <= int(port) <= 65535:
        raise argparse.ArgumentTypeError("Expected UPS=IP:PORT, for example rack=192.168.1.20:3493")
    if host.startswith("[") and host.endswith("]"):
        host = host[1:-1]
    if "%" in host:
        raise argparse.ArgumentTypeError("Use an IP address without a scope ID")
    return name, (str(ip_address(host)), int(port))


def seed_history(directory, endpoints):
    # Match history::Point and Nut::source. Only create the temporary archive.
    now = int(time.time() * 1000)
    with closing(sqlite3.connect(directory / "config.yaml.sqlite3")) as db, db:
        db.execute("CREATE TABLE samples(source TEXT, at INTEGER, point TEXT NOT NULL, "
                   "PRIMARY KEY(source,at)) WITHOUT ROWID")
        for index, (ups, (_, _, load, _)) in enumerate(DEVICES.items()):
            host, port = endpoints[ups]
            source = f"{ups} @ {host}:{port}"
            # Seed the three-day overview at ten-minute intervals. Stagger
            # a daily outage for each UPS, then use finer polls for the last hour.
            for step in range(3 * 144, 6, -1):
                at = now - step * 600000
                outage = step % 144 == 36 + 24 * index
                point = dict(at=at, power="on_battery" if outage else "online", battery=96 if outage else 100,
                             load=load, gap=False, monitor_only=index != 0)
                db.execute("INSERT INTO samples VALUES (?,?,?)", (source, at, json.dumps(point)))
            for step in range(120):
                at = now - (120 - step) * 30000
                # Rack is on battery on both sides of WNC's startup gap.
                start = 110 if ups == "rack" else 26 + 15 * index
                duration = 16 - 2 * index
                discharge = min(max(step - start, 0), duration)
                recharge = max(step - start - duration, 0)
                charge = min(100, 100 - discharge * 3 + recharge * 2)
                power = "on_battery" if start <= step < start + duration else "online"
                point = dict(at=at, power=power, battery=charge, gap=False, monitor_only=index != 0,
                             load=round(load + 5 * math.sin(step / 7) + 2 * math.sin(step)))
                db.execute("INSERT INTO samples VALUES (?,?,?)", (source, at, json.dumps(point)))


def build():
    command = ["cargo", "build", "--locked", "--features", "test-recorder",
               "--message-format=json-render-diagnostics"]
    try:
        result = subprocess.run(command, cwd=ROOT, stdout=subprocess.PIPE, check=True)
    except OSError as error:
        raise RuntimeError(f"Cannot start Cargo. Check that Rust is on PATH. {error}") from None
    except subprocess.CalledProcessError:
        raise RuntimeError("WNC recorder build failed. See the Cargo output above.") from None
    for line in result.stdout.splitlines():
        artifact = json.loads(line)
        if artifact.get("executable") and artifact["target"]["name"] == "wnc":
            return Path(artifact["executable"])
    raise RuntimeError("Cargo did not report a WNC executable")


def check_running(process):
    if process.poll() is not None:
        raise RuntimeError(f"WNC exited unexpectedly with code {process.returncode}")


def dashboard_port(process, directory):
    log = directory / "monitor.log"
    for _ in range(600):
        check_running(process)
        if log.exists():
            match = re.search(r"Dashboard listening on http://127\.0\.0\.1:(\d+)/", log.read_text())
            if match:
                return int(match[1])
        time.sleep(0.05)
    raise RuntimeError("WNC did not report a dashboard port")


@contextmanager
def runtime_directory():
    directory = Path(tempfile.mkdtemp(prefix="wnc-"))
    try:
        yield directory
    finally:
        # Windows can keep the copied executable locked briefly after process.wait().
        for attempt in range(51):
            try:
                shutil.rmtree(directory)
                break
            except PermissionError:
                if attempt == 50:
                    raise
                time.sleep(0.1)


@contextmanager
def simulation(state="online", record=False, *, endpoints=None, action="shutdown", delay=60):
    executable = build()
    with runtime_directory() as directory, NutServer() as nut:
        # WNC reads .env beside both the executable and the configuration.
        binary = shutil.copy2(executable, directory)
        port = nut.server_address[1]
        endpoints = {name: (HOST, port) for name in DEVICES} | (endpoints or {})
        config = directory / "config.yaml"
        main, *additional = DEVICES
        monitors = "".join(f'  - host: "{endpoints[name][0]}"\n    port: {endpoints[name][1]}\n    ups: {name}\n'
                           for name in additional)
        if monitors:
            monitors = "additional:\n" + monitors
        config.write_text(f"""nut:
  host: "{endpoints[main][0]}"
  port: {endpoints[main][1]}
  ups: {main}
{monitors}poll_seconds: 1
history_days: 90
shutdown:
  dry_run: {str(not record).lower()}
  action: {action}
  delay_seconds: {delay}
  battery_below: 25
  runtime_below_seconds: 300
""")
        seed_history(directory, endpoints)
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith(("NUT_", "WNC_"))}
        env.update(WNC_HOST=HOST, WNC_SIMULATOR_PORT=str(port), NUT_USERNAME="demo", NUT_PASSWORD="simulation")
        nut.change([state])
        command = [binary, "--record-shutdown", "--port", "0"]
        threading.Thread(target=nut.serve_forever, daemon=True).start()
        try:
            with subprocess.Popen(command, cwd=directory, env=env, stdin=subprocess.DEVNULL) as process:
                try:
                    yield nut, directory, dashboard_port(process, directory), process
                    check_running(process)  # Also catch a crash before EOF or quit.
                finally:
                    process.terminate()
                    # Release the executable before Windows removes the directory, even on Ctrl+C.
                    try:
                        process.wait(timeout=10)
                    except subprocess.TimeoutExpired:
                        process.kill()
                        process.wait()
        finally:
            nut.shutdown()


def api(port, path, token="", body=None):
    headers = {"Content-Type": "application/json", "Authorization": f"Bearer {token}"}
    with closing(HTTPConnection(HOST, port, timeout=5)) as client:
        client.request("PUT" if body is not None else "GET", "/api/" + path,
                       json.dumps(body) if body is not None else None, headers)
        response = client.getresponse()
        if response.status == 401:
            raise PermissionError("Dashboard session expired or password required. Check the dashboard.")
        if response.status != 200:
            raise RuntimeError(f"{path}: {response.status} {response.read().decode()}")
        return json.load(response)


def dashboard_status(port, token):
    try:
        status = api(port, "status", token)
    except PermissionError:
        # Browser reloads can evict our session. Retry once.
        token = api(port, "login", body={})["token"]
        status = api(port, "status", token)
    del status["history"]
    return status, token


def screenshots(url, output, sync_playwright, show_backup):
    output.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch()
        page = browser.new_page(viewport={"width": 1360, "height": 1155}, device_scale_factor=2,
                                locale="en-US", timezone_id="UTC", reduced_motion="reduce")
        page.goto(url)

        def capture(name, target=None):
            page.mouse.move(0, 0)
            page.evaluate("document.fonts.ready")
            path = output / f"{name}.png"
            if target is None:
                page.screenshot(path=path, animations="disabled", full_page=True)
            else:
                target.screenshot(path=path, animations="disabled")
            print(path, flush=True)

        if show_backup:
            page.locator("#rules").click()
            page.get_by_label("Power source for network", exact=False).select_option("1")
            page.locator("#editorsave").click()
            page.locator("#monitorList").get_by_text("Backup 1").wait_for()
            page.reload()

        page.locator("#intervals .event").first.wait_for()
        page.locator("#monitorList .monitorStats:visible").nth(len(DEVICES) - 2).wait_for()
        # The mini graphs load their archived readings after the first status poll.
        page.wait_for_function("""() => [...document.querySelectorAll('.monitorStats')].every(row =>
            row.trend?.loaded && row.points.length > 10)""")
        capture("overview")
        page.locator("#plotSourceButton").click()
        page.get_by_role("option", name="rack", exact=True).click()
        page.locator("#plot svg").wait_for()
        capture("rack-history")
        page.locator("#plotSourceButton").click()
        page.get_by_role("option", name="office", exact=True).click()
        page.locator("#rules").click()
        capture("rules", page.locator("#editor"))
        page.locator("#editorClose").click()
        page.locator("#deviceNav").click()
        page.locator("#devicePicker button").filter(has_text="rack").click()
        page.locator("#identity").get_by_text("DEMO-RACK").wait_for()
        page.locator("#openShared").click()
        capture("shared-settings", page.locator("#shared"))
        page.locator("#sharedClose").click()
        page.locator("#deviceConnection").click()
        page.locator("#test").click()
        page.locator("#result.success").wait_for()
        capture("connection", page.locator("#connection"))
        page.locator("#connectionClose").click()
        page.locator("#addUps").click()
        capture("add-ups", page.locator("#connection"))
        # Escape inside a picker must leave the modal and its draft intact.
        page.locator("#poll_seconds").fill("7")
        page.locator("#backupPriority").click()
        page.keyboard.press("Escape")
        if not page.locator("#connection").is_visible() or page.locator("#poll_seconds").input_value() != "7":
            raise RuntimeError("Closing the power source menu discarded the Add UPS draft")
        page.locator("#connectioncancel").click()
        page.locator("#electricalPanel summary").click()
        page.locator("#variablePanel summary").click()
        capture("devices")
        # Some Chromium versions toggle the summary on Space keyup.
        search = page.locator("#variableFilter")
        search.press_sequentially("Summit Power")
        if not search.is_visible() or search.input_value() != "Summit Power":
            raise RuntimeError("Typing a space interrupted the variable search")
        page.locator("#showConfig").click()
        page.locator("#editYaml").click()
        capture("yaml", page.locator("#raw"))
        page.locator("#rawClose").click()
        page.set_viewport_size({"width": 1360, "height": 1250})
        page.locator("#historyNav").click()
        page.locator("#lanes .timelineRow").last.wait_for()
        page.locator("#ruler .lane.mine").wait_for(state="attached")
        capture("history")
        browser.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--state", choices=MODES, default="online", help="initial office UPS state")
    parser.add_argument("--endpoint", type=endpoint, action="append", metavar="UPS=IP:PORT",
                        help="display a custom address for one UPS (repeat for other devices)")
    parser.add_argument("--live", "--record", action="store_true", help="show Live and record power actions")
    parser.add_argument("--action", choices=["shutdown", "sleep", "hibernate"], default="shutdown",
                        help="power action for ordinary outages")
    parser.add_argument("--delay", type=int, default=60, metavar="SECONDS",
                        help="countdown length, 0 for immediate action (default 60)")
    parser.add_argument("--screenshots", type=Path, metavar="DIR", help="capture documentation views and exit")
    args = parser.parse_args()
    if not 0 <= args.delay <= 604800:
        parser.error("--delay must be between 0 and 604800 seconds")
    if args.screenshots:
        try:
            from playwright.sync_api import sync_playwright
        except ImportError:
            parser.error("Screenshots need Playwright. See dev/README.md.")
    elif sys.stdin is None:
        parser.error("No stdin. Pipe 'wait 600' to hold the dashboard open for ten minutes.")
    with simulation(args.state, args.live, endpoints=dict(args.endpoint or []),
                    action=args.action, delay=args.delay) as (nut, directory, port, process):
        url = f"http://{HOST}:{port}/"
        if not args.screenshots:
            token = api(port, "login", body={})["token"]
        print(f"Dashboard: {url}\nNUT: {HOST}:{nut.server_address[1]}\nTemporary files: {directory}", flush=True)
        if args.screenshots:
            screenshots(url, args.screenshots, sync_playwright, show_backup=args.state == "online")
            return
        print(HELP, flush=True)
        received_command = False
        for line in sys.stdin:
            check_running(process)
            words = line.split()
            if not words:
                continue
            received_command = True
            try:
                match words:
                    case ["quit"]:
                        return
                    case ["help"]:
                        print(HELP, flush=True)
                    case ["wait", seconds]:
                        delay = float(seconds)
                        if not 0 <= delay <= threading.TIMEOUT_MAX:
                            raise ValueError("Expected a non-negative wait within the system timeout limit")
                        try:
                            process.wait(timeout=delay)
                        except subprocess.TimeoutExpired:
                            continue
                        check_running(process)
                    case ["status"]:
                        try:
                            status, token = dashboard_status(port, token)
                        except (OSError, HTTPException, RuntimeError) as error:
                            status = {"error": str(error)}
                        requests = directory / "requests.txt"
                        status["requests"] = requests.read_text().splitlines() if requests.exists() else []
                        print(json.dumps(status), flush=True)
                    case _:
                        nut.change(words)
            except (ValueError, OverflowError) as error:
                if not sys.stdin.isatty():
                    sys.exit(str(error))
                print(error, flush=True)
        if not received_command:
            sys.exit("Stdin closed without commands. Pipe 'wait 600' to hold the dashboard open.")


if __name__ == "__main__":
    def stop(signum, _frame):
        sys.exit(128 + signum)

    signal.signal(signal.SIGTERM, stop)
    if hasattr(signal, "SIGBREAK"):
        signal.signal(signal.SIGBREAK, stop)
    if hasattr(signal, "SIGHUP"):
        signal.signal(signal.SIGHUP, stop)
    try:
        main()
    except KeyboardInterrupt:
        sys.exit(130)
    except RuntimeError as error:
        sys.exit(str(error))
