import asyncio
import os
import secrets
from pathlib import Path

import pytest
from fastapi.testclient import TestClient

from client import app, monitor
from client.config import SSH, Machine, Nut, parse
from client.monitor import Rule, snapshot

example = Path("config.example.yaml").read_text()


@pytest.fixture(autouse=True)
def environment(monkeypatch):
    for key in ("WNC_ADMIN_TOKEN", "WNC_AGENT_DESKTOP", "WNC_AGENT_SPARE"):
        monkeypatch.setenv(key, secrets.token_hex(32))


def test_rule_timing():
    rule = Rule()
    machine = Machine(
        battery_below=20, on_battery_seconds=10, delay_seconds=5, dry_run=False
    )
    battery = snapshot({"ups.status": "OB DISCHRG"})
    assert rule.evaluate(machine, battery, 0) == ("idle", None)
    assert rule.evaluate(machine, battery, 10) == ("pending", 5)
    assert rule.evaluate(machine, {"power": "unknown"}, 11) == ("idle", None)
    assert rule.evaluate(machine, battery, 15) == ("idle", None)
    battery["battery_percent"] = 20
    assert rule.evaluate(machine, battery, 16) == ("pending", 5)
    assert rule.evaluate(machine, {"power": "online"}, 17) == ("idle", None)
    assert rule.evaluate(machine, battery, 21) == ("pending", 5)
    assert rule.evaluate(machine, battery, 26) == ("shutdown", 0)
    assert rule.evaluate(machine, {"power": "unknown"}, 27) == ("idle", None)


def test_urgent_and_unknown():
    for flags in ("FSD OL", "OB LB"):
        state = snapshot({"ups.status": flags})
        assert Rule().evaluate(Machine(), state, 0) == ("dry_run", 0)
        assert Rule().evaluate(Machine(dry_run=False), state, 0) == ("shutdown", 0)
    for flags in ("OL LB", "LB", "OB OL", ""):
        state = snapshot({"ups.status": flags})
        assert Rule().evaluate(Machine(dry_run=False), state, 0) == ("idle", None)


def test_read_nut(monkeypatch):
    monkeypatch.setenv("NUT_USERNAME", "monitor")
    monkeypatch.setenv("NUT_PASSWORD", 'a"b')

    async def sample(reader, writer):
        for command in [b'USERNAME "monitor"\n', b'PASSWORD "a\\"b"\n']:
            assert await reader.readline() == command
            writer.write(b"OK\n")
        assert await reader.readline() == b"LIST VAR ups\n"
        writer.write(
            b'BEGIN LIST VAR ups\nVAR ups ups.status "OB DISCHRG"\nVAR ups battery.runtime "102"\nVAR ups battery.charge "NaN"\nEND LIST VAR ups\n'
        )
        await writer.drain()
        writer.close()

    async def run():
        async with await asyncio.start_server(sample, "127.0.0.1", 0) as server:
            nut = Nut(
                host="127.0.0.1",
                port=server.sockets[0].getsockname()[1],
                ups="ups",
                authenticate=True,
            )
            state = await asyncio.wait_for(monitor.read_ups(nut), 2)
            assert state["battery_percent"] is None
            assert Rule().evaluate(Machine(runtime_below_seconds=105), state, 0) == (
                "pending",
                60,
            )

    asyncio.run(run())


def test_auth_config_and_poll(tmp_path, monkeypatch):
    path = tmp_path / "config.yaml"
    monkeypatch.setattr(app, "path", path)

    async def sample(nut):
        return snapshot({"ups.status": "OB LB"})

    monkeypatch.setattr(monitor, "read_ups", sample)
    admin = {"Authorization": "Bearer " + os.environ["WNC_ADMIN_TOKEN"]}
    agent = {"Authorization": "Bearer " + os.environ["WNC_AGENT_DESKTOP"]}
    with TestClient(app.app) as client:
        assert client.get("/api/status").status_code == 401
        assert client.get("/api/config", headers=agent).status_code == 401
        assert client.get("/api/agent/desktop", headers=admin).status_code == 401
        assert (
            client.get("/api/agent/desktop", headers=agent).json()["action"]
            == "dry_run"
        )
        original = client.get("/api/config", headers=admin).json()

        def save(raw):
            return client.put(
                "/api/config",
                headers=admin,
                json={"revision": original["revision"], "yaml": raw},
            )

        for bad in (
            "\nextra: true",
            "\npoll_seconds: 1",
            "\n  spare: {method: ssh}",
            "\n  bad-name: {}",
        ):
            assert save(example + bad).status_code == 422
            assert path.read_text() == example
        edited = example + "  spare: {dry_run: false}\n"
        assert save(edited).status_code == 200
        assert path.with_suffix(".yaml.bak").read_text() == example
        assert save(example).status_code == 409
        assert client.get("/api/agent/spare", headers=agent).status_code == 401
        spare = {"Authorization": "Bearer " + os.environ["WNC_AGENT_SPARE"]}
        assert (
            client.get("/api/agent/spare", headers=spare).json()["action"] == "shutdown"
        )
        app.app.state.monitor.checked = 0
        assert (
            client.get("/api/agent/spare", headers=spare).json()["power"] == "unknown"
        )


def test_ssh(monkeypatch):
    config = parse(
        example
        + "  backup: {method: ssh, dry_run: false, ssh: {host: pc.example.com, user: monitor}}"
    )
    assert config.machines["backup"].ssh == SSH(host="pc.example.com", user="monitor")
    calls = []

    class Process:
        async def wait(self):
            return 0

    async def ssh(*args, **kwargs):
        calls.append(args)
        return Process()

    monkeypatch.setattr(asyncio, "create_subprocess_exec", ssh)
    service = monitor.Monitor(config)
    service.update({"power": "low_battery"})
    asyncio.run(service.deliver("backup", config.machines["backup"].ssh))
    service.update({"power": "low_battery"})
    assert service.response("backup")["action"] == "sent"
    assert calls[0][-2:] == ("pc.example.com", "shutdown.exe /s /t 0")
    assert "StrictHostKeyChecking=yes" in calls[0]
    service.update({"power": "online"})
    assert not service.rules["backup"].sent


def test_windows_line_endings(tmp_path, monkeypatch):
    monkeypatch.setattr(app, "path", tmp_path / "config.yaml")

    async def sample(nut):
        return snapshot({"ups.status": "OL"})

    monkeypatch.setattr(monitor, "read_ups", sample)
    headers = {"Authorization": "Bearer " + os.environ["WNC_ADMIN_TOKEN"]}
    with TestClient(app.app, headers=headers) as client:
        revision = client.get("/api/config").json()["revision"]
        for raw in [
            example.replace("\n", "\r\n"),
            "\ufeff" + example,
            "\ufeff\ufeff" + example,
            example,
        ]:
            saved = client.put("/api/config", json={"yaml": raw, "revision": revision})
            assert saved.status_code == 200
            revision = saved.json()["revision"]
