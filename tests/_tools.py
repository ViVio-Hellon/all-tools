"""載せているツールの一覧(`config/tools.json` と、各ツールの `config/app.json`)を、試験のために読む"""
from __future__ import annotations

import json
from pathlib import Path
from typing import NamedTuple

ROOT = Path(__file__).resolve().parent.parent


class Tool(NamedTuple):
    id: str
    title: str
    name: str
    dir: Path
    env_prefix: str
    local_dir_name: str
    config: dict

    @property
    def version(self) -> str:
        return self.config["version"]


def read(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8-sig"))


def listing() -> dict:
    return read(ROOT / "config" / "tools.json")


def tools() -> list[Tool]:
    return [Tool(t["id"], t["title"], t["name"], ROOT / t["dir"], t["env_prefix"], t["local_dir_name"], read(ROOT / t["dir"] / "config" / "app.json")) for t in listing()["tools"]]
