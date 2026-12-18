"""Run the shipping codec and native process on the same synthetic inputs."""
import copy
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
import studio_profiles as oracle

BIN = ROOT / "target" / "debug" / ("deck-codec.exe" if os.name == "nt" else "deck-codec")


def compare(raw):
    try:
        if len(raw) > oracle.MAX_BYTES:
            raise ValueError
        expected = oracle.encode(json.loads(raw.decode(), object_pairs_hook=oracle.unique))
    except (ValueError, OSError):
        expected = None
    child = subprocess.run([BIN], input=raw, capture_output=True, timeout=10)
    assert child.returncode in (0, 1), child.stderr
    assert (child.returncode == 0) == (expected is not None), (len(raw), child.stderr)
    if expected is not None:
        assert child.stdout == expected


def cases():
    yield (ROOT / "tests/fixtures/studio-roundtrip.deckbridge").read_bytes()
    deck = oracle.example("Café ☕ 🎛")
    yield oracle.encode(deck)
    yield oracle.encode(deck).replace(b'"version":1', b'"version":1,"version":1')
    yield oracle.encode(deck).replace(b'"enabled":true', b'"enabled":false,"enabled":true')
    yield b" " * oracle.MAX_BYTES + b"{}"
    for change in [
        {"label": "🎵" * 50}, {"label": "🎵" * 51}, {"id": "audio_test"}, {"id": "knob_top"},
        {"visible": 1}, {"sortIndex": True}, {"unexpected": True}, {"iconToken": "data:image/png;base64,AAAA"},
        {"color": "#00ab89"}, {"color": "#FFFF"}, {"folderPageId": "media_1"},
        {"kind": "text", "intentId": "deck.intent.inject_text", "payload": {"literal": "ñ💡"}},
        {"gestures": {"tap": json.loads((ROOT / "tests/fixtures/studio-sequence.json").read_bytes())}},
        {"gestures": {"press": [{"intentId": "deck.intent.copy", "waitMs": 5000, "repeat": 4}]}},
    ]:
        item = copy.deepcopy(deck)
        item["deck"]["pages"][0]["buttons"][0].update(change)
        yield json.dumps(item).encode()
    for path, value in [
        ("activePageIndex", 1), ("knobs", []), ("profileName", "Other"), ("pages", []),
        ("style", {"theme": "OBSIDIAN", "backdrop": "IMAGE", "textSize": 14, "immersive": True}),
    ]:
        item = copy.deepcopy(deck)
        item["deck"][path] = value
        yield json.dumps(item).encode()


if __name__ == "__main__":
    for index, data in enumerate(cases(), 1):
        compare(data)
    print("Python/native profile cases:", index)
