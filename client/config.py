import os
import tempfile
from pathlib import Path
from typing import Annotated, Literal

import yaml
from pydantic import BaseModel, ConfigDict, Field, StringConstraints, model_validator

Name = Annotated[str, StringConstraints(pattern=r"^[a-z][a-z0-9_]{0,47}$")]
Host = Annotated[str, StringConstraints(pattern=r"^[a-zA-Z0-9][a-zA-Z0-9.:-]{0,252}$")]
Port = Annotated[int, Field(ge=1, le=65535)]
Seconds = Annotated[int, Field(ge=0, le=604800)]


class StrictModel(BaseModel):
    model_config = ConfigDict(extra="forbid", strict=True)


class Nut(StrictModel):
    host: Host
    port: Port = 3493
    ups: str = Field(pattern=r"^[a-zA-Z0-9_.-]{1,100}$")
    authenticate: bool = False


class SSH(StrictModel):
    host: Host
    port: Port = 22
    user: str = Field(pattern=r"^[a-zA-Z0-9_][a-zA-Z0-9_.-]{0,63}$")


class Machine(StrictModel):
    method: Literal["powershell", "ssh"] = "powershell"
    dry_run: bool = True
    battery_below: int | None = Field(None, ge=0, le=100)
    runtime_below_seconds: Seconds | None = None
    on_battery_seconds: Seconds | None = None
    delay_seconds: Seconds = 60
    ssh: SSH | None = None

    @model_validator(mode="after")
    def check_method(self):
        if (self.method == "ssh") != (self.ssh is not None):
            raise ValueError("Only SSH machines require an ssh section")
        return self


def agent_key(name):
    return "WNC_AGENT_" + name.upper()


class Config(StrictModel):
    nut: Nut
    poll_seconds: int = Field(5, ge=1, le=60)
    machines: dict[Name, Machine] = Field(min_length=1, max_length=64)

    def check_environment(self):
        keys = ["WNC_ADMIN_TOKEN"] + [
            agent_key(name)
            for name, m in self.machines.items()
            if m.method == "powershell"
        ]
        tokens = [os.getenv(key, "") for key in keys]
        for key, token in zip(keys, tokens):
            if len(token) < 32 or not token.isascii() or not token.isalnum():
                raise ValueError(f"Set {key} to at least 32 alphanumeric characters")
        if len(set(tokens)) != len(tokens):
            raise ValueError("Use a distinct token for each machine and administrator")
        if self.nut.authenticate:
            for key in ("NUT_USERNAME", "NUT_PASSWORD"):
                value = os.getenv(key, "")
                if not value or not value.isprintable():
                    raise ValueError(f"Set {key} to a nonempty printable value")


class Loader(yaml.SafeLoader):
    def construct_mapping(self, node, deep=False):
        result = super().construct_mapping(node, deep)
        if len(result) != len(node.value):
            raise ValueError("Duplicate YAML property")
        return result

    def compose_node(self, parent, index):
        if self.check_event(yaml.AliasEvent):
            raise ValueError("YAML aliases are not supported")
        return super().compose_node(parent, index)


def parse(raw):
    if len(raw) > 65536:
        raise ValueError("Configuration exceeds 64 KiB")
    config = Config.model_validate(yaml.load(raw, Loader=Loader))
    config.check_environment()
    return config


def write(path: Path, raw: str):
    with tempfile.NamedTemporaryFile(
        "w", dir=path.parent, delete=False, encoding="utf8"
    ) as temp:
        try:
            temp.write(raw)
            temp.close()
            os.replace(temp.name, path)
        finally:
            Path(temp.name).unlink(missing_ok=True)
