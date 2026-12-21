import asyncio
import os
import shlex
import time
from dataclasses import dataclass
from datetime import UTC, datetime


def timestamp():
    return datetime.now(UTC).isoformat(timespec="seconds")


def number(values, key, limit):
    try:
        value = float(values[key])
        if 0 <= value <= limit:
            return value
    except (KeyError, ValueError):
        pass
    return None


def snapshot(values):
    flags = set(values.get("ups.status", "").split())
    if "FSD" in flags:
        power = "forced_shutdown"
    elif "OB" in flags and "OL" not in flags:
        power = "low_battery" if "LB" in flags else "on_battery"
    elif "OL" in flags and "OB" not in flags:
        power = "online"
    else:
        return {"power": "unknown"}
    return {
        "power": power,
        "status": values["ups.status"],
        "sampled_at": timestamp(),
        "battery_percent": number(values, "battery.charge", 100),
        "runtime_seconds": number(values, "battery.runtime", 31536000),
        "load_percent": number(values, "ups.load", 1000),
    }


async def read_ups(nut):
    reader, writer = await asyncio.open_connection(nut.host, nut.port)

    async def send(command):
        writer.write((command + "\n").encode())
        await writer.drain()

    async def receive():
        line = await reader.readuntil(b"\n")
        return line.decode(errors="replace").strip()

    try:
        if nut.authenticate:
            for field in ("USERNAME", "PASSWORD"):
                value = (
                    os.environ["NUT_" + field].replace("\\", "\\\\").replace('"', '\\"')
                )
                await send(f'{field} "{value}"')
                if await receive() != "OK":
                    raise ValueError("NUT authentication failed")
        query = f"LIST VAR {nut.ups}"
        await send(query)
        if await receive() != "BEGIN " + query:
            raise ValueError("UPS unavailable")
        values = {}
        for _ in range(4096):
            line = await receive()
            if line == "END " + query:
                return snapshot(values)
            parts = shlex.split(line)
            if len(parts) != 4 or parts[:2] != ["VAR", nut.ups]:
                raise ValueError("Invalid response")
            if parts[2] in (
                "ups.status",
                "battery.charge",
                "battery.runtime",
                "ups.load",
            ):
                values[parts[2]] = parts[3]
        raise ValueError("Too many variables")
    finally:
        writer.close()


@dataclass
class Rule:
    since: float | None = None
    pending: float | None = None
    sent: bool = False
    retry_at: float = 0

    def evaluate(self, machine, state, now):
        power = state["power"]
        if power in ("online", "unknown"):
            self.since = self.pending = None
            if power == "online":
                self.sent = False
                self.retry_at = 0
            return "idle", None
        if self.since is None:
            self.since = now
        if self.sent:
            return "sent", None
        urgent = power in ("low_battery", "forced_shutdown")

        def below(key, limit):
            return (
                limit is not None and state.get(key) is not None and state[key] <= limit
            )

        if not (
            urgent
            or below("battery_percent", machine.battery_below)
            or below("runtime_seconds", machine.runtime_below_seconds)
            or (
                machine.on_battery_seconds is not None
                and now - self.since >= machine.on_battery_seconds
            )
        ):
            self.pending = None
            return "idle", None
        if self.pending is None:
            self.pending = now
        left = self.pending + machine.delay_seconds - now
        if left > 0 and not urgent:
            return "pending", round(left, 1)
        return ("dry_run" if machine.dry_run else "shutdown"), 0


async def dispatch(name, target):
    process = await asyncio.create_subprocess_exec(
        "ssh",
        "-F",
        "/dev/null",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=4",
        "-o",
        "StrictHostKeyChecking=yes",
        "-o",
        "UserKnownHostsFile=/keys/known_hosts",
        "-o",
        "IdentitiesOnly=yes",
        "-i",
        f"/keys/{name}",
        "-p",
        str(target.port),
        "-l",
        target.user,
        "--",
        target.host,
        "shutdown.exe /s /t 0",
        stdin=asyncio.subprocess.DEVNULL,
        stdout=asyncio.subprocess.DEVNULL,
        stderr=asyncio.subprocess.DEVNULL,
    )
    try:
        return await asyncio.wait_for(process.wait(), 7) == 0
    except (TimeoutError, asyncio.CancelledError) as error:
        if process.returncode is None:
            process.kill()
            await process.wait()
        if isinstance(error, asyncio.CancelledError):
            raise
        return False


class Monitor:
    def __init__(self, config):
        self.config = config
        self.rules = {name: Rule() for name in config.machines}
        self.seen = {}
        self.checked = 0
        self.update({"power": "unknown"})

    def update(self, state):
        self.state = state
        self.checked = time.monotonic()
        self.actions = {}
        for name, machine in self.config.machines.items():
            action, remaining = self.rules[name].evaluate(machine, state, self.checked)
            self.actions[name] = {"action": action, "remaining_seconds": remaining}

    def response(self, name):
        if time.monotonic() - self.checked > self.config.poll_seconds + 8:
            return {"power": "unknown", "action": "idle"}
        return self.state | self.actions[name]

    async def deliver(self, name, target):
        rule = self.rules[name]
        try:
            success = await dispatch(name, target)
        except OSError:
            success = False
        rule.sent = success
        rule.retry_at = time.monotonic() + 30
        self.actions[name]["action"] = "sent" if success else "ssh_error"

    async def run(self):
        while True:
            try:
                state = await asyncio.wait_for(read_ups(self.config.nut), 5)
            except (
                OSError,
                TimeoutError,
                ValueError,
                asyncio.IncompleteReadError,
                asyncio.LimitOverrunError,
            ):
                state = {"power": "unknown"}
            self.update(state)
            jobs = []
            for name, machine in self.config.machines.items():
                if machine.ssh and self.actions[name]["action"] == "shutdown":
                    if self.checked >= self.rules[name].retry_at:
                        jobs.append(self.deliver(name, machine.ssh))
                    else:
                        self.actions[name]["action"] = "ssh_error"
            await asyncio.gather(*jobs)
            await asyncio.sleep(self.config.poll_seconds)
