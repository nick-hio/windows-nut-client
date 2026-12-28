"""Exercise the simulator through the recorder build and real dashboard API."""

import os
import time
import unittest
from unittest.mock import patch

from simulate import DEVICES, api, reading, simulation


class SimulationTest(unittest.TestCase):
    def test_outage(self):
        for elapsed, expected in [(0, "OB DISCHRG"), (24, "OB LB"), (30, "OL CHRG"), (50, "OL")]:
            with patch("time.monotonic", return_value=elapsed):
                self.assertEqual(reading("outage", {}, 0)[0], expected)

    @patch.dict(os.environ, WNC_HOST="invalid", WNC_ADMIN_TOKEN="ignore-me", NUT_PASSWORD="ignore-me")
    def test_monitor(self):
        with simulation(record=True) as (nut, directory, port):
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
            doc["config"]["nut"].update(authenticate=True, secondary=True)
            edit = {"revision": doc["revision"], "config": doc["config"]}
            self.assertEqual(set(api(port, "discover", token, edit)), set(DEVICES))
            api(port, "config", token, edit)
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
            nut.change(["low"])
            wait_for(lambda s: s["action"] == "sent")
            self.assertEqual(requests.read_text().splitlines(), ["/s /t 0"])
        self.assertFalse(directory.exists())


if __name__ == "__main__":
    unittest.main()
