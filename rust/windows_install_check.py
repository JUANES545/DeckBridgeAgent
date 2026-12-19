"""Exercise the actual per-user Setup on a disposable Windows runner."""
import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import time

import psutil

version = os.environ["VERSION"]
setup = Path(f"DeckBridgeAgent-v{version}-Windows-Setup.exe").resolve()
source = Path("dist/DeckBridge")


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").digest()


with tempfile.TemporaryDirectory() as tmp:
    folder = Path(tmp) / "DeckBridge"
    folder.mkdir()
    sentinel = folder / "existing.deckbridge"
    sentinel.write_bytes(b"keep existing profiles")
    exe = folder / "DeckBridge.exe"
    command = [setup, "/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/SP-", f"/DIR={folder}", "/TASKS="]
    for _ in range(2):
        subprocess.run(command, check=True, timeout=120)
        assert sentinel.read_bytes() == b"keep existing profiles"
        for name in ("DeckBridge.exe", "deck-audio.exe", "deck-mcp.exe", "THIRD-PARTY.txt", "LICENSE"):
            assert digest(folder / name) == digest(source / name)
        assert not any(folder.glob("*probe*")) and not (folder / "_internal").exists()
        subprocess.run([exe, "--studio-check", version], check=True, timeout=45)
    tray = subprocess.Popen([exe, "--tray"])
    try:
        time.sleep(3)
        assert tray.poll() is None
        subprocess.run([exe, "--tray"], timeout=10, check=True)
        assert not psutil.Process(tray.pid).children() and tray.poll() is None
        assert subprocess.run(command, timeout=30).returncode != 0
        assert tray.poll() is None and sentinel.read_bytes() == b"keep existing profiles"
    finally:
        if tray.poll() is None:
            tray.terminate()
        tray.wait(10)
