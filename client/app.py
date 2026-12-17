import asyncio
import hashlib
import os
import secrets
from contextlib import asynccontextmanager, suppress
from pathlib import Path

import yaml
from fastapi import Depends, FastAPI, HTTPException, Request
from fastapi.staticfiles import StaticFiles
from pydantic import BaseModel, ValidationError

from .config import Config, agent_key, parse, write
from .monitor import Monitor, timestamp

path = Path(os.getenv("WNC_CONFIG", "/config/config.yaml"))


def revision(raw):
    return hashlib.sha256(raw.encode()).hexdigest()


async def stop():
    app.state.worker.cancel()
    with suppress(asyncio.CancelledError):
        await app.state.worker


def start(raw, config):
    app.state.raw = raw
    app.state.monitor = Monitor(config)
    app.state.worker = asyncio.create_task(app.state.monitor.run())


@asynccontextmanager
async def lifespan(app):
    app.state.lock = asyncio.Lock()
    if not path.exists():
        raw = Path("config.example.yaml").read_text()
        parse(raw)
        write(path, raw)
    raw = path.read_text(encoding="utf-8-sig")
    start(raw, parse(raw))
    try:
        yield
    finally:
        await stop()


app = FastAPI(lifespan=lifespan, docs_url=None, redoc_url=None, openapi_url=None)


@app.middleware("http")
async def headers(request, call_next):
    response = await call_next(request)
    response.headers["Cache-Control"] = "no-store"
    response.headers["Content-Security-Policy"] = (
        "default-src 'self'; frame-ancestors 'none'; base-uri 'none'"
    )
    response.headers["X-Content-Type-Options"] = "nosniff"
    return response


def authorize(request, key):
    token = os.environ.get(key)
    if not token or not secrets.compare_digest(
        request.headers.get("authorization", "").encode(), ("Bearer " + token).encode()
    ):
        raise HTTPException(401, "Invalid token")


async def admin(request: Request):
    authorize(request, "WNC_ADMIN_TOKEN")


@app.get("/api/agent/{name}")
async def poll(name: str, request: Request):
    monitor = app.state.monitor
    machine = monitor.config.machines.get(name)
    if not machine or machine.method != "powershell":
        raise HTTPException(404)
    authorize(request, agent_key(name))
    monitor.seen[name] = timestamp()
    return monitor.response(name)


@app.get("/api/status", dependencies=[Depends(admin)])
async def status():
    monitor = app.state.monitor
    return {
        "state": monitor.state,
        "machines": {
            name: monitor.actions[name]
            | {
                "method": m.method,
                "dry_run": m.dry_run,
                "last_seen": monitor.seen.get(name),
            }
            for name, m in monitor.config.machines.items()
        },
        "ups": monitor.config.nut.ups,
        "host": monitor.config.nut.host,
    }


def document():
    raw = app.state.raw
    return {
        "yaml": raw,
        "revision": revision(raw),
        "config": app.state.monitor.config.model_dump(),
    }


@app.get("/api/config", dependencies=[Depends(admin)])
async def load():
    return document()


class Edit(BaseModel):
    revision: str
    yaml: str | None = None
    config: Config | None = None


@app.put("/api/config", dependencies=[Depends(admin)])
async def save(edit: Edit):
    raw = edit.yaml
    if raw is None and edit.config:
        raw = yaml.safe_dump(edit.config.model_dump(exclude_none=True), sort_keys=False)
    if not raw:
        raise HTTPException(422, "Provide a configuration")
    raw = raw.lstrip("\ufeff").replace("\r\n", "\n").replace("\r", "\n")
    try:
        config = parse(raw)
    except ValidationError as error:
        first = error.errors()[0]
        raise HTTPException(
            422, ".".join(map(str, first["loc"])) + " — " + first["msg"]
        )
    except (yaml.YAMLError, RecursionError):
        raise HTTPException(422, "Invalid YAML")
    except ValueError as error:
        raise HTTPException(422, str(error))
    async with app.state.lock:
        try:
            if (
                edit.revision != revision(app.state.raw)
                or path.read_text(encoding="utf-8-sig") != app.state.raw
            ):
                raise HTTPException(
                    409,
                    "Configuration changed. Reload the page or restart after external edits.",
                )
            write(path.with_suffix(".yaml.bak"), app.state.raw)
            write(path, raw)
        except OSError:
            raise HTTPException(500, "Cannot write the configuration directory")
        await stop()
        start(raw, config)
        return document()


app.mount("/", StaticFiles(directory=Path(__file__).parent / "static", html=True))
