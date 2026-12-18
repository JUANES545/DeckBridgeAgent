"""Strict Android .deckbridge v1 exchange. A draft is never published by editing it."""
from __future__ import annotations

import base64
import io
import json
import os
import re
import tempfile
from pathlib import Path

from PIL import Image

MAX_BYTES = 1024 * 1024
KNOBS = ("knob_top", "knob_middle", "knob_bottom")
INTENTS = {
    "media": {"media." + name for name in ("vol_up", "vol_down", "mute", "play_pause", "prev_track", "next_track")},
    "combo": {
        "copy", "paste", "cut", "search", "undo", "redo", "show_desktop", "snipping_overlay",
        "vscode_palette", "vscode_quick_open", "vscode_sidebar",
        "discord_mute", "discord_deafen", "discord_switch",
        "premiere_cut", "premiere_export", "premiere_save",
    },
    "key": {"key.enter", "key.escape"},
    "page_nav": {"page.next", "page.prev"},
    "noop": {"noop"},
    "text": {"inject_text"},
}
ACTION = {"kind", "intentId", "payload"}
CONTROL = {"id", "sortIndex", "label", "subtitle", "enabled", "visible"}
GESTURES = {"rotateCcw", "rotateCw", "press"}
ID = re.compile(r"[A-Za-z0-9_-]{1,64}")
PNG = "data:image/png;base64,"
STEP_IDS = {"deck.intent." + name for kind in ("media", "key", "combo") for name in INTENTS[kind]}
STUDIO_FIELDS = {"studio.app_launch": "app_id", "studio.obs_hotkey": "id", "studio.volume_set": "volume"}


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
                and string(payload["literal"], 2000) and bool(payload["literal"].strip()), "text payload")
    else:
        require(payload == {}, "payload")


def validate_image(value: str, side: int) -> None:
    require(isinstance(value, str) and value.startswith(PNG) and len(value) <= MAX_BYTES, "PNG URI")
    try:
        raw = base64.b64decode(value[len(PNG):], validate=True)
        require(len(raw) <= MAX_BYTES // 2, "PNG size")
        with Image.open(io.BytesIO(raw), formats=["PNG"]) as image:
            require(max(image.size) <= side, "PNG dimensions")
            image.load()
    except (OSError, Image.DecompressionBombError, SyntaxError) as exc:
        raise ValueError("Invalid .deckbridge PNG") from exc


def validate_style(style: dict) -> None:
    require(isinstance(style, dict) and style.keys() - {"image"} == {"theme", "backdrop", "textSize", "immersive"}
            and style["theme"] in ("OBSIDIAN", "TITANIUM", "MIDNIGHT")
            and style["backdrop"] in ("GRID", "GRADIENT", "IMAGE", "ANIMATED")
            and integer(style["textSize"], 10, 24) and type(style["immersive"]) is bool, "style")
    if "image" in style or style["backdrop"] == "IMAGE":
        validate_image(style.get("image"), 1280)


def validate_steps(gestures: dict) -> None:
    require(isinstance(gestures, dict) and bool(gestures)
            and gestures.keys() <= {"tap", "double", "long", "alternate", "press", "release"}, "gestures")
    if gestures.keys() & {"press", "release"}:
        require(gestures.keys() <= {"press", "release"}, "press/release gestures")
    for steps in gestures.values():
        require(isinstance(steps, list) and 1 <= len(steps) <= 8, "step count")
        for step in steps:
            require(isinstance(step, dict) and isinstance(step.get("intentId"), str)
                    and integer(step.get("waitMs"), 0, 5000), "step")
            require(integer(step.get("repeat", 1), 1, 4)
                    and step.get("condition", "muted") in ("muted", "unmuted", "playing", "paused"), "step options")
            keys = step.keys() - {"repeat", "condition"}
            intent = step["intentId"]
            field = STUDIO_FIELDS.get(intent)
            if field is None:
                require(intent in STEP_IDS and keys == {"intentId", "waitMs"}, "step intent")
                continue
            require(keys == {"intentId", "waitMs", field}, "Studio step fields")
            value = step[field]
            if field == "volume":
                require(integer(value, 0, 100), "Studio volume")
            else:
                require(isinstance(value, str) and bool(ID.fullmatch(value)), "Studio catalog ID")
        require(sum(step.get("repeat", 1) for step in steps) <= 8, "execution count")
        require(sum(step["waitMs"] * step.get("repeat", 1) for step in steps) <= 15000, "sequence duration")


def validate_control(item: dict, index: int, knob: bool, ids: set[str]) -> None:
    keys = CONTROL | (GESTURES if knob else ACTION)
    optional = {"iconToken"} if knob else {"iconToken", "color", "activeColor", "gestures", "toggle", "folderPageId"}
    require(isinstance(item, dict) and item.keys() - optional == keys, "control fields")
    name = item["id"]
    require(isinstance(name, str) and bool(ID.fullmatch(name)) and not name.startswith("audio_")
            and name not in ids, "control ID")
    ids.add(name)
    require(integer(item["sortIndex"], index, index), "sortIndex")
    require(all(type(item[k]) is bool for k in ("enabled", "visible")), "control flags")
    require(string(item["label"], 100) and (bool(item["label"].strip()) or item.get("kind") == "noop")
            and string(item["subtitle"], 200), "control label")
    if "iconToken" in item:
        token = item["iconToken"]
        require(isinstance(token, str), "icon")
        if not ID.fullmatch(token):
            require(not knob, "knob icon")
            validate_image(token, 256)
    for key in item.keys() & {"color", "activeColor"}:
        require(isinstance(item[key], str) and bool(re.fullmatch(r"#[a-fA-F0-9]{6}", item[key])), key)
    if "gestures" in item:
        validate_steps(item["gestures"])
    toggle = item.get("toggle", False)
    gestures = item.get("gestures", {})
    require(type(toggle) is bool and toggle == ("alternate" in gestures)
            and (not toggle or "tap" in gestures), "toggle")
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
    require(isinstance(deck, dict) and deck.keys() - {"profileName", "style"} ==
            {"schemaVersion", "activePageIndex", "pages", "knobs"} and integer(deck["schemaVersion"], 4, 4)
            and deck.get("profileName", profile["name"]) == profile["name"], "deck")
    if "style" in deck:
        validate_style(deck["style"])
    pages = deck["pages"]
    require(isinstance(pages, list) and 1 <= len(pages) <= 10
            and integer(deck["activePageIndex"], 0, len(pages) - 1), "pages")
    ids = set()
    locations = {}
    for number, page in enumerate(pages):
        require(isinstance(page, dict) and {"buttons"} <= page.keys() <= {"name", "buttons", "columns", "rows"}
                and ("name" not in page or (string(page["name"], 64) and bool(page["name"].strip()))), "page")
        w, h = page.get("columns", 3), page.get("rows", 3)
        require(integer(w, 1, 6) and integer(h, 1, 6) and isinstance(page["buttons"], list)
                and len(page["buttons"]) == w * h, "grid")
        for i, item in enumerate(page["buttons"]):
            validate_control(item, i, False, ids)
            locations[item["id"]] = number
    for number, page in enumerate(pages):
        for button in page["buttons"]:
            if "folderPageId" in button:
                target = button["folderPageId"]
                require(isinstance(target, str) and target in locations and locations[target] != number
                        and "gestures" not in button, "folder target")
    require(isinstance(deck["knobs"], list) and len(deck["knobs"]) == 3, "knobs")
    for i, item in enumerate(deck["knobs"]):
        validate_control(item, i, True, ids)
    raw = json.dumps(profile, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()
    require(len(raw) <= MAX_BYTES, "size")
    return raw


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate key")
    return obj


def load(path: Path) -> dict:
    with path.open("rb") as file:
        raw = file.read(MAX_BYTES + 1)
    require(len(raw) <= MAX_BYTES, "size")
    profile = json.loads(raw.decode("utf-8"), object_pairs_hook=unique)
    encode(profile)
    return profile


def write(path: Path, raw: bytes) -> None:
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as tmp:
        try:
            tmp.write(raw)
            tmp.close()
            os.replace(tmp.name, path)
        finally:
            tmp.close()
            Path(tmp.name).unlink(missing_ok=True)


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
        "profileName": name,
        "style": {"theme": "OBSIDIAN", "backdrop": "GRID", "textSize": 14, "immersive": False},
        "pages": [{"name": "Media", "columns": 3, "rows": 2, "buttons": buttons}], "knobs": knobs,
    }}
