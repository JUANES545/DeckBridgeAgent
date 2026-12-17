"""Optional local stdio tools. No network listener, pairing or publication tools."""
from __future__ import annotations

import hashlib
import os
import tempfile
from typing import Literal

from mcp.server.fastmcp import FastMCP

import studio_desktop as desktop
import studio_profiles as profiles
from studio_state import StudioState, state_dir

app = FastMCP("DeckBridge Studio")


def save(profile: dict) -> dict:
    raw = profiles.encode(profile)
    folder = state_dir()
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=folder, delete=False) as tmp:
        tmp.write(raw)
    try:
        os.replace(tmp.name, folder / "draft.deckbridge")
    finally:
        if os.path.exists(tmp.name):
            os.unlink(tmp.name)
    return {"name": profile["name"], "sha256": hashlib.sha256(raw).hexdigest(), "bytes": len(raw)}


@app.tool()
def desktop_status() -> dict:
    """Read available desktop capabilities and locally enabled telemetry."""
    catalog = desktop.policy(state_dir())
    return {**desktop.status(catalog), "authorized_actions": list(catalog.get("mcp", {}))}


@app.tool()
def run_authorized(action_id: str, request_id: str) -> dict:
    """Run one local catalog entry by ID. Reuse the original UUID only for retries."""
    folder = state_dir()
    catalog = desktop.policy(folder)
    action = catalog.get("mcp", {}).get(action_id)
    if not action:
        return {"ok": False, "error": "not_allowed"}
    state = StudioState(folder, "local")
    _, result = state.perform("mcp", request_id, action, lambda item: desktop.dispatch(item, catalog))
    return result


@app.tool()
def create_profile(name: str) -> dict:
    """Create a media starter draft without overwriting an existing draft."""
    if (state_dir() / "draft.deckbridge").exists():
        raise ValueError("Draft exists; use read_profile and edit_profile")
    return save(profiles.example(name))


@app.tool()
def read_profile() -> dict:
    """Read the local draft and its revision. Never reads a paired phone's data."""
    profile = profiles.load(state_dir() / "draft.deckbridge")
    return {"profile": profile, "sha256": hashlib.sha256(profiles.encode(profile)).hexdigest()}


@app.tool()
def edit_profile(revision: str, target: Literal["profile", "page", "button", "knob"],
                 value: dict, page: int = 0, index: int = 0) -> dict:
    """Replace an object in the draft. Page and control indices start at zero. Never sends it."""
    current = read_profile()
    if current["sha256"] != revision:
        raise ValueError("Stale draft; read the latest revision")
    profile = current["profile"]
    deck = profile["deck"]
    if page < 0 or index < 0:
        raise ValueError("Negative index")
    if target == "profile":
        profile = value
    elif target == "page":
        deck["pages"][page] = value
    elif target == "button":
        deck["pages"][page]["buttons"][index] = value
    elif target == "knob":
        deck["knobs"][index] = value
    else:
        raise ValueError("Unknown target")
    return save(profile)


if __name__ == "__main__":
    app.run(transport="stdio")
