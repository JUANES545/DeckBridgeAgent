import json
from unittest.mock import Mock

import pytest
import websocket

import studio_desktop as desktop
from studio_integrations import sessions


def test_obs_only_permits_approved_scene_and_reads_outputs(monkeypatch):
    ws = Mock()
    commands = []
    pending = [{"op": 0, "d": {"authentication": {"salt": "s", "challenge": "c"}}}]
    def send(raw):
        request = json.loads(raw)
        data = request["d"]
        if request["op"] == 1:
            assert data["authentication"] and data["eventSubscriptions"] == 0
            pending.append({"op": 2, "d": {}})
            return
        command = data["requestType"]
        commands.append(command)
        result = {
            "GetSceneList": {"scenes": [{"sceneName": "Private"}, {"sceneName": "Public"}],
                             "currentProgramSceneName": "Private"},
            "GetRecordStatus": {"outputActive": False}, "GetStreamStatus": {"outputActive": False},
            "SetCurrentProgramScene": {}, "GetCurrentProgramScene": {"currentProgramSceneName": "Public"},
        }[command]
        pending.append({"op": 7, "d": {"requestId": data["requestId"], "requestStatus": {"result": True},
                                       "responseData": result}})
    ws.send.side_effect = send
    ws.recv.side_effect = lambda: json.dumps(pending.pop(0))
    connect = Mock(return_value=ws)
    monkeypatch.setattr(websocket, "create_connection", connect)
    monkeypatch.setenv("DECKBRIDGE_OBS_PASSWORD", "fixture")
    monkeypatch.setattr(desktop, "playback", lambda: None)
    monkeypatch.setattr(desktop, "volume", lambda: None)
    policy = {"obs": {"scenes": ["Public"]}}
    with pytest.raises(PermissionError):
        desktop.dispatch({"type": "obs_scene", "scene": "Private"}, policy)
    connect.assert_not_called()
    result = desktop.status(policy)
    assert result["obs"] == {"connected": True, "scene": None, "scenes": ["Public"],
                             "recording": False, "streaming": False}
    pending.append({"op": 0, "d": {"authentication": {"salt": "s", "challenge": "c"}}})
    desktop.dispatch({"type": "obs_scene", "scene": "Public"}, policy)
    assert commands == ["GetSceneList", "GetRecordStatus", "GetStreamStatus",
                        "SetCurrentProgramScene", "GetCurrentProgramScene"]
    assert connect.call_args.args[0] == "ws://127.0.0.1:4455"
    assert ws.close.call_count == 2


def test_mixer_changes_only_current_session_and_checks_readback():
    entry = Mock(ProcessId=12, InstanceIdentifier="instance", SimpleAudioVolume=Mock())
    entry.Process.name.return_value = "music.exe"
    audio = entry.SimpleAudioVolume
    audio.GetMasterVolume.return_value = .35
    audio.GetMute.return_value = False
    item, = sessions([entry])
    assert item["volume"] == 35 and not item["muted"] and "instance" not in str(item)
    action = {"type": "mixer_set", "id": item["id"], "volume": 35}
    with pytest.raises(PermissionError):
        desktop.dispatch(action, {})
    with pytest.raises(PermissionError):
        sessions([entry], {**action, "id": "expired"})
    with pytest.raises(ValueError):
        sessions([entry], {**action, "muted": True})
    audio.SetMasterVolume.assert_not_called()
    sessions([entry], action)
    audio.SetMasterVolume.assert_called_once_with(.35, None)
    with pytest.raises(OSError):
        sessions([entry], {"type": "mixer_set", "id": item["id"], "muted": True})


def test_extended_gestures_and_folders_preserve_local_references():
    from studio_profiles import encode, example
    profile = example("Work")
    pages = profile["deck"]["pages"]
    buttons = pages[0]["buttons"]
    target = {**buttons[1], "id": "anchor", "sortIndex": 0}
    pages.append({"rows": 1, "columns": 1, "buttons": [target]})
    buttons[0]["folderPageId"] = "anchor"
    step = {"intentId": "deck.intent.media.mute", "repeat": 3, "waitMs": 5000, "condition": "playing"}
    buttons[1].update(toggle=True, activeColor="#99BBFF", gestures={"tap": [step], "alternate": [step]})
    buttons[2]["gestures"] = {"press": [step], "release": [step]}
    assert json.loads(encode(profile)) == profile
    for change in ({"repeat": 4}, {"repeat": 0}, {"condition": "invalid"}):
        buttons[2]["gestures"]["press"] = [{**step, **change}]
        with pytest.raises(ValueError):
            encode(profile)


def test_editor_detects_external_changes_without_overwriting(tmp_path):
        from studio_editor import replace_item, save
        from studio_profiles import example, load
        target = tmp_path / "work.deckbridge"
        base = example("Work")
        revision = save(target, None, base)
        button = {**base["deck"]["pages"][0]["buttons"][0], "label": "Previous song"}
        changed = replace_item(base, 0, 0, button)
        assert base != changed
        save(target, revision, changed)
        with pytest.raises(ValueError):
            save(target, revision, base)
        assert load(target) == changed


def test_versions_report_independent_failures(monkeypatch):
        import update_checker
        lookup = Mock(side_effect=[None, ("2.0.1", "unused")])
        monkeypatch.setattr(update_checker, "_fetch_latest", lookup)
        assert update_checker.coordinated_versions() == {"agent": None, "android": "2.0.1"}
        assert lookup.call_args.args[0].endswith("/DeckBridge/releases/latest")
    buttons[2]["gestures"]["press"] = [step]
    buttons[0]["folderPageId"] = buttons[1]["id"]
    with pytest.raises(ValueError):
        encode(profile)
