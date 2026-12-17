import asyncio
import json
import os
import sys
import uuid
from pathlib import Path
from unittest.mock import Mock

import pytest
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

import studio_mcp as tools
import studio_profiles as profiles


def test_stdio_generates_android_example(tmp_path):
    async def run():
        params = StdioServerParameters(command=sys.executable, args=["studio_mcp.py"],
                                       env={"DECKBRIDGE_STATE_DIR": str(tmp_path)})
        async with stdio_client(params) as (reader, writer):
            async with ClientSession(reader, writer) as session:
                await session.initialize()
                result = await session.call_tool("create_profile", {"name": "Media"})
                assert not result.isError
                denied = await session.call_tool("run_authorized", {
                    "action_id": "unlisted", "request_id": str(uuid.uuid4()),
                })
                assert json.loads(denied.content[0].text)["error"] == "not_allowed"
    asyncio.run(run())
    data = profiles.load(tmp_path / "studio" / "draft.deckbridge")
    assert len(data["deck"]["pages"][0]["buttons"]) == 6
    if os.environ.get("GITHUB_ACTIONS") == "true":
        Path("Media.deckbridge").write_bytes(profiles.encode(data))


def test_edit_is_validated_and_cannot_change_published_copy(tmp_path, monkeypatch):
    monkeypatch.setenv("DECKBRIDGE_STATE_DIR", str(tmp_path))
    created = tools.create_profile("Work")
    profile = tools.read_profile()["profile"]
    page = profile["deck"]["pages"][0]
    page["name"] = "Office"
    revision = tools.edit_profile(created["sha256"], "page", page)["sha256"]
    button = page["buttons"][0]
    button["label"] = "Back"
    revision = tools.edit_profile(revision, "button", button)["sha256"]
    knob = profile["deck"]["knobs"][0]
    knob["label"] = "Master"
    updated = tools.edit_profile(revision, "knob", knob)
    with pytest.raises(ValueError, match="Stale"):
        tools.edit_profile(revision, "profile", profile)
    button["intentId"] = "deck.intent.unsupported"
    with pytest.raises(ValueError):
        tools.edit_profile(updated["sha256"], "button", button)
    assert tools.read_profile()["sha256"] == updated["sha256"]
    assert not (tmp_path / "studio" / "studio.sqlite3").exists()


def test_mcp_uses_only_local_action_and_deduplicates(tmp_path, monkeypatch):
    monkeypatch.setenv("DECKBRIDGE_STATE_DIR", str(tmp_path))
    folder = tmp_path / "studio"
    folder.mkdir()
    action = {"type": "media", "action": "mute"}
    catalog = {"mcp": {"quiet": action}}
    (folder / "catalog.json").write_text(json.dumps(catalog))
    dispatch = Mock()
    monkeypatch.setattr(tools.desktop, "dispatch", dispatch)
    key = str(uuid.uuid4())
    assert tools.run_authorized("quiet", key)["ok"]
    assert tools.run_authorized("quiet", key)["ok"]
    dispatch.assert_called_once_with(action, catalog)


def test_draft_rejects_credential_fields_and_duplicate_ids():
    deck = profiles.example("Work")
    buttons = deck["deck"]["pages"][0]["buttons"]
    buttons[1]["id"] = buttons[0]["id"]
    with pytest.raises(ValueError):
        profiles.encode(deck)
    deck = profiles.example("Work")
    deck["deck"]["token"] = "not a deck field"
    with pytest.raises(ValueError):
        profiles.encode(deck)


def test_android_roundtrip_preserves_images_gestures_and_unnamed_page(tmp_path, monkeypatch):
    monkeypatch.setenv("DECKBRIDGE_STATE_DIR", str(tmp_path))
    fixture = Path(__file__).parent / "fixtures" / "studio-roundtrip.deckbridge"
    original = json.loads(fixture.read_bytes())
    created = tools.save(profiles.load(fixture))
    assert tools.read_profile()["profile"] == original
    button = original["deck"]["pages"][0]["buttons"][0]
    button["subtitle"] = "Edited"
    tools.edit_profile(created["sha256"], "button", button)
    assert json.loads((tmp_path / "studio" / "draft.deckbridge").read_bytes()) == original


@pytest.mark.parametrize("field,value", [
    ("label", "😀" * 51), ("subtitle", "x" * 201), ("id", "audio_private"),
    ("iconToken", "data:image/png;base64,bm90IHBuZw=="), ("color", "#999"),
    ("gestures", {"long": [{"intentId": "deck.intent.copy", "waitMs": 4000}] * 4}),
    ("gestures", {"tap": [{"intentId": "deck.intent.inject_text", "waitMs": 0}]}),
])
def test_profile_bounds_match_android(field, value):
    draft = profiles.example("Work")
    draft["deck"]["pages"][0]["buttons"][0][field] = value
    with pytest.raises(ValueError):
        profiles.encode(draft)


def test_studio_steps_roundtrip_without_authorizing_actions():
    profile = profiles.example("Work")
    button = profile["deck"]["pages"][0]["buttons"][0]
    steps = json.loads((Path(__file__).parent / "fixtures" / "studio-sequence.json").read_bytes())
    button["gestures"] = {"long": steps}
    assert json.loads(profiles.encode(profile)) == profile


def test_sequence_import_does_not_grant_mcp_or_desktop_permissions(tmp_path, monkeypatch):
    import server
    monkeypatch.setenv("DECKBRIDGE_STATE_DIR", str(tmp_path))
    monkeypatch.setattr(tools.desktop, "keyboard_available", lambda: True)
    effects = Mock()
    monkeypatch.setattr(tools.desktop.subprocess, "Popen", effects.launch)
    monkeypatch.setattr(tools.desktop.subprocess, "run", effects.open)
    monkeypatch.setattr(server, "press_combo", effects.chord)
    monkeypatch.setattr(tools.desktop, "volume", effects.volume)
    effects.volume.return_value = (35, False)
    steps = json.loads((Path(__file__).parent / "fixtures" / "studio-sequence.json").read_bytes())
    actions = [{"type": step["intentId"].split(".")[1],
                **{k: v for k, v in step.items() if k not in ("intentId", "waitMs")}} for step in steps]
    draft = profiles.example("Demo")
    draft["deck"]["pages"][0]["buttons"][0]["gestures"] = {"double": steps}
    tools.save(draft)
    for action in actions:
        assert tools.run_authorized(action["type"], str(uuid.uuid4()))["error"] == "not_allowed"
    policy = {"mcp": {action["type"]: action for action in actions}}
    path = tmp_path / "studio" / "catalog.json"
    path.write_text(json.dumps(policy))
    for action in actions[:2]:
        assert tools.run_authorized(action["type"], str(uuid.uuid4()))["error"] == "not_allowed"
    assert not effects.mock_calls
    if sys.platform == "win32":
        target = tmp_path / "Editor.exe"
        target.touch()
    else:
        target = tmp_path / "Editor.app"
        target.mkdir()
    policy["apps"] = {"notes": {"label": "Editor", "path": str(target)}}
    policy["obs_hotkeys"] = {"preview": {"label": "Preview", "keys": ["ctrl", "shift", "9"]}}
    path.write_text(json.dumps(policy))
    for action in actions:
        request_id = str(uuid.uuid4())
        for _ in range(2):
            assert tools.run_authorized(action["type"], request_id)["ok"]
    assert effects.launch.call_count + effects.open.call_count == 1
    effects.chord.assert_called_once_with(["ctrl", "shift", "9"])
    effects.volume.assert_called_once_with(35)


@pytest.mark.parametrize("intent,extra", [
    ("studio.app_launch", {"app_id": "notes", "args": []}),
    ("studio.obs_hotkey", {"id": "../path"}),
    ("studio.app_launch", {"id": "notes"}),
    ("studio.volume_set", {"volume": True}),
    ("studio.volume_set", {"volume": 101}),
    ("studio.volume_set", {"volume": 10, "host": "other"}),
])
def test_studio_steps_reject_unapproved_fields(intent, extra):
    with pytest.raises(ValueError):
        profiles.validate_steps({"tap": [{"intentId": intent, "waitMs": 0, **extra}]})


@pytest.mark.parametrize("intent,keys", [
    ("vscode_palette", ["shift", "p"]), ("vscode_quick_open", ["p"]), ("vscode_sidebar", ["b"]),
    ("discord_mute", ["shift", "m"]), ("discord_deafen", ["shift", "d"]), ("discord_switch", ["k"]),
    ("premiere_cut", ["k"]), ("premiere_export", ["m"]), ("premiere_save", ["s"]),
])
def test_android_template_chords_roundtrip_and_dispatch(monkeypatch, intent, keys):
    import server
    profile = profiles.example("Shortcuts")
    button = profile["deck"]["pages"][0]["buttons"][0]
    action = {"kind": "combo", "intentId": "deck.intent." + intent, "payload": {}}
    button.update(action)
    button["gestures"] = {"tap": [{"intentId": action["intentId"], "waitMs": 0}]}
    profile["deck"]["knobs"][0]["press"] = action
    assert json.loads(profiles.encode(profile)) == profile
    press = Mock()
    monkeypatch.setattr(server, "press_combo", press)
    monkeypatch.setattr(tools.desktop, "keyboard_available", lambda: True)
    chord = ["cmd" if sys.platform == "darwin" else "ctrl", *keys]
    tools.desktop.dispatch({"type": "combo", "keys": chord}, {})
    press.assert_called_once_with(chord)
    action["payload"] = {"keys": chord}
    with pytest.raises(ValueError):
        profiles.encode(profile)
