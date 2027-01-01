"""Exercise the simulator through the recorder build and real dashboard API."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import time
import unittest
from unittest.mock import DEFAULT, patch
from urllib.parse import urlencode, urlparse

from simulate import DEVICES, api, runtime_directory, simulation

CLI = [sys.executable, Path(__file__).with_name("simulate.py")]


class SimulationTest(unittest.TestCase):
    def test_cleanup_retries_a_locked_recorder(self):
        with patch("simulate.shutil.rmtree", wraps=shutil.rmtree, side_effect=[PermissionError(), DEFAULT]):
            with runtime_directory() as directory:
                (directory / "wnc.exe").touch()
        self.assertFalse(directory.exists())

    def test_hooks_editor(self):
        with simulation(record=True) as (nut, directory, port, process):
            token = api(port, "login", body={})["token"]

            def unlock():
                return subprocess.check_output([process.args[0], "--record-shutdown", "--edit-hooks"],
                                               text=True, cwd=directory).strip()

            with self.assertRaisesRegex(RuntimeError, "403"):
                api(port, "hooks", token, {"code": "invalid"})
            first = unlock()
            second = unlock()
            with self.assertRaisesRegex(RuntimeError, "403"):
                api(port, "hooks", token, {"code": first})
            key = directory / "config.yaml.hooks-key"
            key.write_text("1 " + key.read_text().split()[1])
            with self.assertRaisesRegex(RuntimeError, "403"):
                api(port, "hooks", token, {"code": second})
            code = unlock()
            with self.assertRaises(PermissionError):
                api(port, "hooks", body={"code": code})
            doc = api(port, "hooks", token, {"code": code})
            self.assertEqual(doc["entries"], [])

            def marker_hook(event, filename):
                return dict(event=event, program=sys.executable, after_seconds=0,
                            args=["-c", f"from pathlib import Path; Path('{filename}').touch()"])

            def wait_for(filename):
                deadline = time.monotonic() + 10
                while not (directory / filename).exists() and time.monotonic() < deadline:
                    time.sleep(0.1)
                self.assertTrue((directory / filename).exists())

            entry = marker_hook("on_battery", "event.txt")
            draft = dict(code=code, revision=doc["revision"], entries=[entry])
            preview = api(port, "hooks", token, draft)
            self.assertIn("  args:\n    - ", preview["yaml"])
            no_args = api(port, "hooks", token, dict(draft, entries=[dict(entry, args=[])]))
            self.assertNotIn("args:", no_args["yaml"])
            self.assertEqual(no_args["entries"][0]["args"], [])
            path = directory / "hooks.yaml"
            self.assertFalse(path.exists())
            with self.assertRaisesRegex(RuntimeError, "422"):
                api(port, "hooks", token, dict(draft, save=True, entries=[dict(entry, program="relative")]))
            with self.assertRaisesRegex(RuntimeError, "422"):
                api(port, "hooks", token, dict(draft, entries=[dict(entry, program=sys.executable + "\n")]))
            bad = dict(entry, event="before_shutdown", after_seconds=1)
            with self.assertRaisesRegex(RuntimeError, "422"):
                api(port, "hooks", token, dict(draft, entries=[bad], save=True))
            self.assertFalse(path.exists())
            saved = api(port, "hooks", token, dict(draft, save=True))
            self.assertEqual(saved["yaml"], preview["yaml"])
            self.assertEqual(path.read_text(), saved["yaml"])
            with self.assertRaisesRegex(RuntimeError, "403"):
                api(port, "hooks", token, {"code": code})
            with self.assertRaisesRegex(RuntimeError, "403"):
                api(port, "hooks", token, dict(draft, revision=saved["revision"], save=True))
            nut.change(["battery"])
            wait_for("event.txt")
            code = unlock()
            with self.assertRaisesRegex(RuntimeError, "409"):
                api(port, "hooks", token, dict(draft, code=code, save=True))
            with self.assertRaisesRegex(RuntimeError, "409"):
                api(port, "hooks", token, dict(draft, code=code))
            empty = api(port, "hooks", token, dict(code=code, revision=saved["revision"], entries=[]))
            self.assertEqual(empty["entries"], [])
            raw = "# No hooks\n[]\n"
            api(port, "hooks", token, dict(code=code, revision=saved["revision"], save=True, yaml=raw))
            self.assertEqual(path.read_text(), raw)
            oversized = "#" * 65536 + "\n[]\n"
            code = unlock()
            path.write_text("- event: online\n  program: relative.exe\n")
            invalid = api(port, "hooks", token, {"code": code})
            self.assertIn("absolute", invalid["problem"])
            self.assertEqual(path.read_text(), invalid["yaml"])
            path.write_text(oversized)
            doc = api(port, "hooks", token, {"code": code})
            self.assertEqual(doc["yaml"], oversized)
            self.assertIsNone(doc["entries"])
            self.assertIn("64 KiB", doc["problem"])
            with self.assertRaisesRegex(RuntimeError, "422"):
                api(port, "hooks", token, dict(code=code, revision=doc["revision"], save=True, yaml=oversized))
            api(port, "hooks", token, dict(code=code, revision=doc["revision"], save=True, yaml=raw))

            # Shutdown dispatch used to hold the registrations from startup.
            for name in ("original.txt", "replacement.txt"):
                code = unlock()
                revision = api(port, "hooks", token, {"code": code})["revision"]
                api(port, "hooks", token, dict(code=code, revision=revision, save=True,
                                                entries=[marker_hook("shutdown", name)]))
            nut.change(["low"])
            wait_for("replacement.txt")
            wait_for("requests.txt")
            self.assertFalse((directory / "original.txt").exists())

    def test_missing_device_password_keeps_main_running(self):
        def missing_login(directory, endpoints):
            path = directory / "config.yaml"
            raw = path.read_text().replace("    ups: rack\n", f"""    ups: rack
    authenticate: true
    username: demo
    credential: "{'a' * 64}"
""")
            path.write_text(raw)

        with patch("simulate.seed_history", missing_login), simulation() as (_, directory, port, process):
            token = api(port, "login", body={})["token"]
            doc = api(port, "config", token)
            self.assertEqual(doc["missing_credentials"], ["a" * 64])
            check = subprocess.run([process.args[0], "--record-shutdown", "--check"], cwd=directory,
                                   capture_output=True)
            self.assertNotEqual(check.returncode, 0)
            deadline = time.monotonic() + 10
            while api(port, "status", token)["state"]["power"] != "online":
                if time.monotonic() >= deadline:
                    self.fail("Main UPS lost monitoring")
                time.sleep(0.1)
            for action in ("discover", "test-connection"):
                api(port, action, token, dict(revision=doc["revision"], config=doc["config"]))
            config = doc["config"]
            extra = config["additional"]
            config["nut"], extra[0] = extra[0], config["nut"]
            with self.assertRaisesRegex(RuntimeError, "422.*missing UPS password"):
                api(port, "config", token, dict(revision=doc["revision"], config=config))
            config["nut"], extra[0] = extra[0], config["nut"]
            extra[0]["backup_priority"] = 1
            with self.assertRaisesRegex(RuntimeError, "422.*missing UPS password"):
                api(port, "config", token, dict(revision=doc["revision"], config=config))
            del extra[0]["backup_priority"]
            doc["config"]["shutdown"]["dry_run"] = False
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            self.assertEqual(doc["missing_credentials"], ["a" * 64])
            device = doc["config"]["additional"][0]
            self.assertFalse(doc["config"]["shutdown"]["dry_run"])
            device["authenticate"] = False
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            device = doc["config"]["additional"][0]
            device["authenticate"] = True
            with self.assertRaisesRegex(RuntimeError, "422.*missing UPS password"):
                api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            device["authenticate"] = False
            device["host"] = "other"
            with self.assertRaisesRegex(RuntimeError, "422"):
                api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            doc["config"]["additional"].pop(0)
            api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))

    def test_device_credentials(self):
        with simulation() as (_, directory, port, process):
            token = api(port, "login", body={})["token"]
            doc = api(port, "config", token)
            device = doc["config"]["additional"][0]
            other = dict(device, port=1 if device["port"] != 1 else 2, authenticate=True)
            shared = dict(config=dict(doc["config"], nut=other, additional=[]),
                          revision=doc["revision"], monitor_only=True)
            for action in ("discover", "test-connection"):
                with self.assertRaisesRegex(RuntimeError, "403.*another NUT server"):
                    api(port, action, token, shared)
            # A main-server change would also redirect later shared-login requests.
            pinned = dict(shared, monitor_only=False, passwords={"0": "simulation"})
            other["username"] = "demo"
            for action in ("discover", "test-connection", "config"):
                with self.assertRaisesRegex(RuntimeError, "403.*main NUT server"):
                    api(port, action, token, pinned)
            device.update(authenticate=True, username="demo")
            password = "simulation"
            probe = dict(config=dict(doc["config"], nut=device, additional=[]),
                         revision=doc["revision"], passwords={"0": password}, monitor_only=True)
            api(port, "test-connection", token, probe)
            with self.assertRaisesRegex(RuntimeError, "authentication failed") as rejected:
                api(port, "test-connection", token, dict(probe, passwords={"0": "wrong-login"}))
            self.assertNotIn("wrong-login", str(rejected.exception))
            self.assertFalse((directory / "config.yaml.nut-credentials").exists())
            edit = dict(config=doc["config"], revision=doc["revision"], passwords={"1": password})
            if os.name != "nt":
                with self.assertRaisesRegex(RuntimeError, "Windows"):
                    api(port, "config", token, edit)
                self.assertEqual(doc["yaml"], api(port, "config", token)["yaml"])
                return
            saved = api(port, "config", token, edit)
            self.assertNotIn(password, json.dumps(saved))
            self.assertNotIn(password.encode(), (directory / "config.yaml.nut-credentials").read_bytes())
            self.assertNotIn(password, (directory / "config.yaml").read_text())
            self.assertNotIn(password, json.dumps(api(port, "config", token)))
            subprocess.run([process.args[0], "--record-shutdown", "--check"], cwd=directory, check=True)
            device = saved["config"]["additional"][0]
            self.assertEqual(device["username"], "demo")
            self.assertTrue(device["credential"])
            probe = dict(config=dict(saved["config"], nut=device, additional=[]),
                         revision=saved["revision"], monitor_only=True)
            api(port, "test-connection", token, probe)
            original_port = device["port"]
            device["port"] = 1 if original_port != 1 else 2
            with self.assertRaisesRegex(RuntimeError, "422|403"):
                api(port, "test-connection", token, probe)
            device["port"] = original_port
            device["username"] = "replacement"
            changed = api(port, "config", token, dict(config=saved["config"], revision=saved["revision"],
                                                       passwords={"1": "new-secret"}))
            updated = changed["config"]["additional"][0]
            self.assertEqual(updated["username"], "replacement")
            self.assertNotEqual(updated["credential"], device["credential"])
            self.assertNotIn("new-secret", json.dumps(changed))
            self.assertNotIn("new-secret", (directory / "config.yaml.bak").read_text())
            with self.assertRaisesRegex(RuntimeError, "422|403"):
                api(port, "test-connection", token, probe)

    def test_backup_priority(self):
        with simulation(record=True) as (nut, directory, port, _):
            token = api(port, "login", body={})["token"]

            def wait_for(ready):
                deadline = time.monotonic() + 12
                while time.monotonic() < deadline:
                    status = api(port, "status", token)
                    if ready(status):
                        return status
                    time.sleep(0.1)
                self.fail(f"Last state: {status['state']}, action: {status['action']}")

            doc = api(port, "config", token)
            # Move protection to another device. The former main is now a monitor.
            config = doc["config"]
            other = config["additional"]
            config["nut"], other[1] = other[1], config["nut"]
            doc = api(port, "config", token, dict(config=config, revision=doc["revision"]))
            nut.change(["low"])
            state = wait_for(lambda s: s["ups"] == "network" and s["state"]["power"] == "online"
                             and s["additional"][1]["state"]["power"] == "low_battery")
            self.assertEqual(state["action"], "idle")
            self.assertIsNone(state["active_backup"])
            self.assertFalse((directory / "requests.txt").exists())

            # Restore the original main while it is already reporting low battery.
            config = doc["config"]
            other = config["additional"]
            config["nut"], other[1] = other[1], config["nut"]
            rack, network, _ = other
            rack.update(backup_priority=2)
            network.update(backup_priority=1)
            nut.change(["rack", "online"])
            nut.change(["studio", "online"])
            api(port, "config", token, dict(config=doc["config"], revision=doc["revision"]))
            requests = directory / "requests.txt"
            # The badge updates as each device replies. Check rank only
            # after both feeds are online and the main poll is recorded.
            state = wait_for(lambda s: s["history"] and s["history"][-1]["power"] == "low_battery"
                             and all(n["state"]["power"] == "online" for n in s["additional"][:2])
                             and (s["active_backup"] or {}).get("ups") == "network")
            self.assertEqual(state["action"], "idle")
            nut.change(["network", "disconnected"])
            nut.change(["fsd"])
            wait_for(lambda s: s["history"] and s["history"][-1]["power"] == "forced_shutdown"
                     and s["additional"][1]["nut_error"] and (s["active_backup"] or {}).get("ups") == "rack")
            self.assertFalse(requests.exists())
            nut.change(["countdown"])
            nut.change(["rack", "battery"])
            wait_for(lambda s: s["action"] == "pending")
            nut.change(["rack", "online"])
            wait_for(lambda s: s["action"] == "idle" and s["active_backup"])
            self.assertFalse(requests.exists())
            nut.change(["rack", "stale"])
            nut.change(["low"])
            wait_for(lambda s: s["action"] == "sent")
            self.assertTrue(requests.exists())
            # An online backup cannot recall an accepted command. Editing
            # membership must not dispatch it a second time either.
            nut.change(["rack", "online"])
            wait_for(lambda s: s["action"] == "sent" and s["active_backup"])
            doc = api(port, "config", token)
            del doc["config"]["additional"][0]["backup_priority"]
            api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            wait_for(lambda s: s["action"] == "sent" and not s["active_backup"]
                     and s["additional"][0]["state"]["power"] == "online")
            self.assertEqual(len(requests.read_text().splitlines()), 1)

    def test_reordering_backups_preserves_a_confirmed_outage(self):
        with simulation(record=True) as (nut, directory, port, _):
            token = api(port, "login", body={})["token"]
            doc = api(port, "config", token)
            doc["config"]["shutdown"]["contact_loss_seconds"] = 30
            rack, network, _ = doc["config"]["additional"]
            rack.update(backup_priority=1)
            network.update(backup_priority=2)
            nut.change(["rack", "online"])
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))

            def wait_for(power, action, active=None):
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    status = api(port, "status", token)
                    if (status["state"]["power"] == power and status["action"] == action
                            and (active is None or (status["active_backup"] or {}).get("ups") == active)):
                        return
                    time.sleep(0.1)
                self.fail(f"Expected {power}/{action}, backup {active}")

            nut.change(["battery"])
            wait_for("on_battery", "idle", "rack")
            nut.change(["disconnected"])
            wait_for("unknown", "idle", "rack")
            # Pinning inherited intervals must preserve the confirmed outage.
            doc["config"]["nut"]["poll_seconds"] = doc["config"]["poll_seconds"]
            doc["config"]["additional"][0]["poll_seconds"] = doc["config"]["poll_seconds"]
            doc["config"]["additional"].reverse()
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            wait_for("unknown", "idle", "rack")
            _, network, rack = doc["config"]["additional"]
            rack.update(backup_priority=2)
            network.update(backup_priority=1)
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            wait_for("unknown", "idle", "network")
            # Removing or editing backups must not forget the outage even
            # if the main never answers another poll.
            del doc["config"]["additional"][2]["backup_priority"]
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            wait_for("unknown", "idle", "network")
            del doc["config"]["additional"][1]["backup_priority"]
            api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            wait_for("unknown", "pending")
            self.assertFalse((directory / "requests.txt").exists())

    def test_contact_loss_stays_visible_through_backup_timeouts(self):
        from simulate import NutHandler
        original = NutHandler.query
        with simulation(record=True) as (nut, directory, port, _):
            token = api(port, "login", body={})["token"]
            doc = api(port, "config", token)
            doc["config"]["additional"][1]["backup_priority"] = 1
            doc["config"]["shutdown"]["contact_loss_seconds"] = 40
            api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            nut.change(["battery"])
            deadline = time.monotonic() + 12
            while not api(port, "status", token)["active_backup"]:
                if time.monotonic() >= deadline:
                    self.fail("Expected an outage protected by backup power")
                time.sleep(0.1)

            def delayed(handler, parts, authenticated):
                if parts == ["LIST", "VAR", "network"]:
                    time.sleep(5.5)
                return original(handler, parts, authenticated)

            with patch.object(NutHandler, "query", delayed):
                nut.change(["disconnected"])
                deadline = time.monotonic() + 15
                while (status := api(port, "status", token))["action"] != "pending":
                    if status["state"]["power"] == "unknown":
                        # The previous OL remains visible in the individual
                        # UPS reading but cannot protect this new outage.
                        self.assertIsNone(status["active_backup"])
                        self.assertTrue(status["nut_error"])
                    if time.monotonic() >= deadline:
                        self.fail("Contact-loss countdown did not start")
                    time.sleep(0.1)
                # The previous main reading expires four seconds into the
                # next six-second cycle. The countdown must not disappear.
                deadline = time.monotonic() + 7
                while time.monotonic() < deadline:
                    status = api(port, "status", token)
                    self.assertEqual(status["action"], "pending")
                    self.assertEqual(status["state"]["power"], "unknown")
                    time.sleep(0.1)
                self.assertFalse((directory / "requests.txt").exists())

    def test_late_online_reply_from_a_demoted_backup_cannot_veto_fsd(self):
        self.check_demotion_during_fsd(timeouts=False)

    def test_demoting_last_backup_does_not_shorten_fsd_lifetime(self):
        self.check_demotion_during_fsd(timeouts=True)

    def check_demotion_during_fsd(self, timeouts):
        from threading import Event
        from simulate import NutHandler
        with simulation(record=True) as (nut, directory, port, _):
            token = api(port, "login", body={})["token"]
            doc = api(port, "config", token)
            doc["config"]["additional"][1]["backup_priority"] = 1
            doc = api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
            # Start both delayed replies in the same poll, after the
            # first lookup on the promoted device has completed.
            deadline = time.monotonic() + 6
            while api(port, "status", token)["additional"][1]["state"]["power"] != "online":
                if time.monotonic() >= deadline:
                    self.fail("Backup did not come online")
                time.sleep(0.05)
            original = NutHandler.query
            main, backup, release = Event(), Event(), Event()

            def delayed(handler, parts, authenticated):
                if parts == ["LIST", "VAR", "network"]:
                    backup.set()
                    release.wait(5.5 if timeouts else 4)
                if parts == ["LIST", "VAR", "office"] and timeouts and main.is_set():
                    time.sleep(5.5)
                if parts == ["LIST", "VAR", "office"] and not main.is_set():
                    nut.change(["fsd"])
                    reply = original(handler, parts, authenticated)
                    nut.change(["disconnected"])
                    main.set()
                    return reply
                return original(handler, parts, authenticated)

            with patch.object(NutHandler, "query", delayed):
                self.assertTrue(main.wait(4) and backup.wait(4))
                del doc["config"]["additional"][1]["backup_priority"]
                api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
                if not timeouts:
                    release.set()
                deadline = time.monotonic() + (14 if timeouts else 6)
                while not (directory / "requests.txt").exists():
                    if time.monotonic() >= deadline:
                        self.fail("Demoting the backup suppressed forced shutdown")
                    time.sleep(0.1)

    def test_backup_recovery_during_hook(self):
        self.check_during_hook(["network", "online"], "low_battery")

    def test_main_calibration_during_slow_backup_poll(self):
        self.check_during_hook(["calibration"], "calibrating")

    def test_slow_backup_does_not_starve_a_valid_shutdown(self):
        self.check_during_hook(["disconnected"], "unknown", "sent")

    def test_forced_shutdown_survives_hook_and_two_backup_timeouts(self):
        self.check_during_hook(["disconnected"], "unknown", "sent", repeated_timeouts=True, initial="fsd")

    def test_repeated_backup_timeouts_allow_a_confirmed_ordinary_shutdown(self):
        self.check_during_hook(["countdown"], "on_battery", "sent", repeated_timeouts=True, initial="countdown")

    def check_during_hook(self, change, expected, action="idle", repeated_timeouts=False, initial="low"):
        from simulate import NutHandler
        original = NutHandler.query
        with simulation(record=True) as (nut, directory, port, process):
            token = api(port, "login", body={})["token"]
            code = subprocess.check_output([process.args[0], "--record-shutdown", "--edit-hooks"],
                                           cwd=directory, text=True).strip()
            hooks = api(port, "hooks", token, {"code": code})
            marker = directory / "hook-started"
            hook = dict(event="before_shutdown", program=sys.executable, after_seconds=0,
                        args=["-c", "from pathlib import Path; import time; Path('hook-started').touch(); time.sleep(1.8)"])
            api(port, "hooks", token, dict(code=code, revision=hooks["revision"], entries=[hook], save=True))
            doc = api(port, "config", token)
            rack, network, _ = doc["config"]["additional"]
            rack.update(backup_priority=1)
            network.update(backup_priority=2)
            nut.change(["network", "battery"])
            if repeated_timeouts:
                doc["config"]["shutdown"]["delay_seconds"] = 0

            def delayed(handler, parts, authenticated):
                if parts == ["LIST", "VAR", "rack"]:
                    if repeated_timeouts:
                        time.sleep(5.5)
                    elif marker.exists():
                        time.sleep(3)
                return original(handler, parts, authenticated)

            with patch.object(NutHandler, "query", delayed):
                api(port, "config", token, dict(revision=doc["revision"], config=doc["config"]))
                nut.change([initial])
                deadline = time.monotonic() + (25 if repeated_timeouts else 12)
                while not marker.exists():
                    if time.monotonic() >= deadline:
                        self.fail("Hook did not start")
                    time.sleep(0.05)
                nut.change(change)
                while True:
                    status = api(port, "status", token)
                    if initial == "countdown":
                        self.assertEqual(status["state"]["power"], "on_battery")
                        self.assertEqual(api(port, "power")["power"], "on_battery")
                    if status["state"]["power"] == expected and status["action"] == action:
                        break
                    if time.monotonic() >= deadline:
                        self.fail(f"Expected {expected}/{action}, got {status['state']['power']}/{status['action']}")
                    time.sleep(0.1)
                self.assertEqual((directory / "requests.txt").exists(), action == "sent")

    def test_screenshot_settings_use_the_local_recorder(self):
        command = [*CLI, "--live", "--state", "countdown", "--action", "hibernate", "--delay", "180",
                   "--endpoint", "office=192.0.2.10:3493", "--endpoint", "rack=[2001:db8::20]:4493"]
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as cli:
            port = urlparse(cli.stdout.readline().removeprefix("Dashboard: ").strip()).port
            token = api(port, "login", body={})["token"]
            deadline = time.monotonic() + 10
            while True:
                status = api(port, "status", token)
                rack = status["additional"][0]
                # The archive can finish loading after the first live readings.
                if (status["action"] == "pending" and rack["state"]["power"] == "on_battery"
                        and len(status["history"]) >= 120):
                    break
                if time.monotonic() >= deadline:
                    self.fail("Expected a pending countdown, rack on battery and 120 history samples. "
                              f"Got {status['action']}, {rack['state']['power']} and {len(status['history'])} samples.")
                time.sleep(0.1)
            self.assertFalse(status["dry_run"])
            self.assertEqual(status["rules"]["action"], "hibernate")
            self.assertEqual(status["rules"]["delay_seconds"], 180)
            self.assertEqual((status["host"], status["port"]), ("192.0.2.10", 3493))
            self.assertEqual((rack["host"], rack["port"]), ("2001:db8::20", 4493))
            self.assertEqual(status["additional"][1]["host"], "127.0.0.1")
            query = urlencode({"source": "rack @ 2001:db8::20:4493"})
            self.assertGreaterEqual(len(api(port, "history?" + query, token)["history"]), 120)
            calendar = api(port, "history?calendar=5760&" + query, token)
            self.assertIn(len(calendar["cells"]), (384, 385))
            self.assertEqual(calendar["start"] % calendar["cell_ms"], 0)
            for day in range(1, 4):
                self.assertIn("on_battery", calendar["cells"][day*96:(day+1)*96])
            self.assertIsNone(calendar["cells"][0])
            doc = api(port, "config", token)
            self.assertIn("2001:db8::20", doc["yaml"])
            api(port, "test-connection", token, dict(revision=doc["revision"], config=doc["config"]))
            cli.communicate("quit\n", timeout=10)
            self.assertEqual(cli.returncode, 0)

    def test_cli_sessions(self):
        command = [*CLI, "--state", "low"]
        with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as cli:
            url = cli.stdout.readline().removeprefix("Dashboard: ").strip()
            port = urlparse(url).port
            self.assertIsNotNone(port)
            # src/auth.rs::issue retains the last 16 logins. Evict the CLI's original token.
            for _ in range(16):
                browser = api(port, "login", body={})["token"]
            deadline = time.monotonic() + 10
            while api(port, "status", browser)["action"] != "dry_run":
                if time.monotonic() >= deadline:
                    self.fail("Low battery did not trigger dry run")
                time.sleep(0.1)
            cli.stdin.write("status\n")
            cli.stdin.flush()
            status = json.loads(next(line for line in cli.stdout if line.startswith("{")))
            self.assertEqual(status["action"], "dry_run")
            self.assertEqual(status["requests"], [])
            self.assertEqual(status["rules"]["delay_seconds"], 60)

            # Setting a password invalidates every previous session.
            api(port, "password", browser, {"password": "temporary-test-password"})
            output, _ = cli.communicate("status\nhelp\nquit\n", timeout=10)
            self.assertIn("error", json.loads(output.splitlines()[0]))
            self.assertIn("Other commands", output)
            self.assertEqual(cli.returncode, 0)

    def test_empty_input_fails_run(self):
        run = subprocess.run(CLI, stdin=subprocess.DEVNULL, text=True, capture_output=True, timeout=60)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("Stdin closed without commands", run.stderr)

    def test_invalid_script_cleans_up(self):
        run = subprocess.run(CLI, input="battery 101\n", text=True, capture_output=True, timeout=60)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("charge must be between 0 and 100", run.stderr)
        directory = next(line.removeprefix("Temporary files: ") for line in run.stdout.splitlines()
                         if line.startswith("Temporary files: "))
        self.assertFalse(Path(directory).exists())

    def test_stopped_recorder_fails_run(self):
        with self.assertRaisesRegex(RuntimeError, "WNC exited unexpectedly"):
            with simulation() as (_, directory, _, process):
                process.kill()
                process.wait(timeout=10)
        self.assertFalse(directory.exists())

    @patch.dict(os.environ, WNC_HOST="invalid", WNC_ADMIN_TOKEN="ignore-me", NUT_PASSWORD="ignore-me")
    def test_monitor(self):
        with simulation(record=True) as (nut, directory, port, _):
            token = api(port, "login", body={})["token"]

            def wait_for(ready):
                deadline = time.monotonic() + 10
                while time.monotonic() < deadline:
                    status = api(port, "status", token)
                    if ready(status):
                        return status
                    time.sleep(0.1)
                self.fail(f"Last state: {status['state']}, action: {status['action']}")

            doc = api(port, "config", token)
            self.assertIn("nut:\n  host:", doc["yaml"])
            self.assertIn("additional:\n  - host:", doc["yaml"])
            doc["config"]["nut"].update(authenticate=True, secondary=True)
            edit = {"revision": doc["revision"], "config": doc["config"]}
            self.assertEqual(set(api(port, "discover", token, edit)), set(DEVICES))
            saved = api(port, "config", token, edit)
            self.assertIn("additional:\n  - host:", saved["yaml"])
            self.assertEqual(api(port, "description", token, "battery.charge"), "Battery charge (%)")
            nut.change(["rack", "fsd"])
            status = wait_for(lambda s: s["registration"] == "Registered"
                              and s["additional"][0]["state"]["power"] == "forced_shutdown"
                              and len(s["history"]) >= 120)
            self.assertEqual(status["action"], "idle")
            self.assertIn("on_battery", {p["power"] for p in status["history"]})

            nut.change(["battery", "21", "180", "42"])
            status = wait_for(lambda s: s["action"] == "pending")
            self.assertEqual(status["state"]["load_percent"], 42)
            nut.change(["online"])
            wait_for(lambda s: s["state"]["power"] == "online" and s["action"] == "idle")
            nut.change(["stale"])
            wait_for(lambda s: s["nut_error"] == "NUT data is stale")
            requests = directory / "requests.txt"
            self.assertFalse(requests.exists())
            # Advance only the simulated UPS clock. WNC still polls the real server.
            with patch("simulate.time") as clock:
                clock.monotonic.return_value = 0
                nut.change(["outage"])
                wait_for(lambda s: s["state"]["power"] == "on_battery" and s["action"] == "idle")
                clock.monotonic.return_value = 21
                wait_for(lambda s: s["action"] == "pending")
                clock.monotonic.return_value = 24
                wait_for(lambda s: s["action"] == "sent")
                clock.monotonic.return_value = 30
                wait_for(lambda s: s["state"]["power"] == "online" and s["action"] == "idle"
                         and s["state"]["battery_percent"] == 10)
                clock.monotonic.return_value = 50
                wait_for(lambda s: s["state"]["battery_percent"] == 100)
            self.assertEqual(requests.read_text().splitlines(), ["/s /t 0"])
        self.assertFalse(directory.exists())


if __name__ == "__main__":
    unittest.main()
