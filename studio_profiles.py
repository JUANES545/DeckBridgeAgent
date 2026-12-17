"""Strict Android .deckbridge v1 exchange. A draft is never published by editing it."""
from __future__ import annotations

import json
import re
from pathlib import Path

MAX_BYTES = 1024 * 1024
KNOBS = ("knob_top", "knob_middle", "knob_bottom")
INTENTS = {
    "media": {"media." + name for name in ("vol_up", "vol_down", "mute", "play_pause", "prev_track", "next_track")},
    "combo": {"copy", "paste", "cut", "search", "undo", "redo", "show_desktop", "snipping_overlay"},
    "key": {"key.enter", "key.escape"},
    "page_nav": {"page.next", "page.prev"},
    "noop": {"noop"},
    "text": {"inject_text"},
}
ACTION = {"kind", "intentId", "payload"}
CONTROL = {"id", "sortIndex", "label", "subtitle", "enabled", "visible"}
GESTURES = {"rotateCcw", "rotateCw", "press"}


def require(condition: bool, field: str) -> None:
    if not condition:
        raise ValueError(f"Invalid .deckbridge {field}")


def string(value, limit=128) -> bool:
    return isinstance(value, str) and len(value.encode("utf-16-le")) <= limit * 2


def integer(value, low, high) -> bool:
    return type(value) is int and low <= value <= high


def validate_action(action: dict) -> None:
    require(isinstance(action, dict) and action.keys() == ACTION, "action fields")
    kind, intent = action["kind"], action["intentId"]
    require(isinstance(kind, str) and isinstance(intent, str) and intent.startswith("deck.intent.")
            and intent[12:] in INTENTS.get(kind, set()), "intent")
    payload = action["payload"]
    if kind == "text":
        require(isinstance(payload, dict) and payload.keys() == {"literal"}
                and string(payload["literal"], 2000), "text payload")
    else:
        require(payload == {}, "payload")


def validate_control(item: dict, index: int, knob: bool, ids: set[str]) -> None:
    keys = CONTROL | (GESTURES if knob else ACTION)
    require(isinstance(item, dict) and item.keys() - {"iconToken"} == keys, "control fields")
    name = item["id"]
    require(isinstance(name, str) and bool(re.fullmatch(r"[A-Za-z0-9_-]{1,64}", name))
            and name not in ids, "control ID")
    ids.add(name)
    require(integer(item["sortIndex"], index, index), "sortIndex")
    require(all(type(item[k]) is bool for k in ("enabled", "visible")), "control flags")
    require(string(item["label"], 100) and (bool(item["label"].strip()) or item.get("kind") == "noop")
            and string(item["subtitle"], 200) and string(item.get("iconToken", "")), "control label")
    if knob:
        require(name == KNOBS[index], "knob ID")
        for key in GESTURES:
            validate_action(item[key])
    else:
        validate_action({k: item[k] for k in ACTION})


def encode(profile: dict) -> bytes:
    require(isinstance(profile, dict) and profile.keys() == {"format", "version", "name", "deck"}
            and profile["format"] == "deckbridge" and integer(profile["version"], 1, 1)
            and string(profile["name"], 64) and bool(profile["name"].strip()), "header")
    deck = profile["deck"]
    require(isinstance(deck, dict) and deck.keys() == {"schemaVersion", "activePageIndex", "pages", "knobs"}
            and integer(deck["schemaVersion"], 4, 4), "deck")
    pages = deck["pages"]
    require(isinstance(pages, list) and 1 <= len(pages) <= 10
            and integer(deck["activePageIndex"], 0, len(pages) - 1), "pages")
    ids = set()
    for page in pages:
        require(isinstance(page, dict) and {"name", "buttons"} <= page.keys()
                <= {"name", "buttons", "columns", "rows"} and string(page["name"], 64)
                and bool(page["name"].strip()), "page")
        w, h = page.get("columns", 3), page.get("rows", 3)
        require(integer(w, 1, 6) and integer(h, 1, 6) and isinstance(page["buttons"], list)
                and len(page["buttons"]) == w * h, "grid")
        for i, item in enumerate(page["buttons"]):
            validate_control(item, i, False, ids)
    require(isinstance(deck["knobs"], list) and len(deck["knobs"]) == 3, "knobs")
    for i, item in enumerate(deck["knobs"]):
        validate_control(item, i, True, ids)
    raw = json.dumps(profile, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()
    require(len(raw) <= MAX_BYTES, "size")
    return raw


def load(path: Path) -> dict:
    with path.open("rb") as file:
        raw = file.read(MAX_BYTES + 1)
    require(len(raw) <= MAX_BYTES, "size")
    profile = json.loads(raw.decode("utf-8"))
    encode(profile)
    return profile


def example(name: str) -> dict:
    def media(key):
        return {"kind": "media", "intentId": "deck.intent.media." + key, "payload": {}}

    def control(key, index, label):
        return {"id": key, "sortIndex": index, "label": label, "subtitle": "", "enabled": True, "visible": True}

    buttons = [{**control(f"media_{i}", i, label), **media(action)} for i, (label, action) in enumerate([
        ("Previous", "prev_track"), ("Play / Pause", "play_pause"), ("Next", "next_track"),
        ("Quieter", "vol_down"), ("Mute", "mute"), ("Louder", "vol_up"),
    ])]
    knobs = [{**control(key, i, label), "rotateCcw": media(left), "rotateCw": media(right), "press": media(press)}
             for i, (key, label, left, right, press) in enumerate([
                 (KNOBS[0], "Volume", "vol_down", "vol_up", "mute"),
                 (KNOBS[1], "Track", "prev_track", "next_track", "play_pause"),
                 (KNOBS[2], "Playback", "vol_down", "vol_up", "play_pause"),
             ])]
    return {"format": "deckbridge", "version": 1, "name": name, "deck": {
        "schemaVersion": 4, "activePageIndex": 0,
        "pages": [{"name": "Media", "columns": 3, "rows": 2, "buttons": buttons}], "knobs": knobs,
    }}
