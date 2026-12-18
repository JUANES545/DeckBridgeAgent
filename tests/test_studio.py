import hashlib
import json
import ssl
import sys
import threading
import uuid
from http.client import HTTPSConnection
from pathlib import Path
from unittest.mock import Mock
from urllib.parse import parse_qs, urlparse

import pytest

import studio
import studio_desktop as desktop
from studio_state import StudioState


def test_failed_first_bind_does_not_pin_unusable_address(tmp_path, monkeypatch):
    with monkeypatch.context() as patch:
        patch.setattr(studio.StudioServer, "server_bind", Mock(side_effect=OSError("not assigned")))
        with pytest.raises(OSError, match="not assigned"):
            studio.StudioServer(("192.168.0.55", 8768), tmp_path)
    assert not (tmp_path / "identity.pem").exists()
    with studio.StudioServer(("127.0.0.1", 0), tmp_path) as host:
        original = host.state.host_id
    with pytest.raises(ValueError, match=r"127\.0\.0\.1"):
        studio.identity(tmp_path, "192.168.0.55")
    with studio.StudioServer(("127.0.0.1", 0), tmp_path) as host:
        assert host.state.host_id == original


def test_tls_pair_status_receipts_and_revocation(tmp_path, monkeypatch):
    dispatch = Mock()
    monkeypatch.setattr(desktop, "dispatch", dispatch)
    monkeypatch.setattr(desktop, "volume", lambda: (41, False))
    monkeypatch.setattr(desktop, "playback", lambda: "paused")
    with studio.StudioServer(("127.0.0.1", 0), tmp_path) as host:
        thread = threading.Thread(target=host.serve_forever, daemon=True)
        thread.start()
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.load_verify_locations(cafile=str(tmp_path / "identity.pem"))
        conn = HTTPSConnection(*host.server_address, context=context, timeout=5)

        def request(path, data=None, token=None):
            headers = {"Authorization": "Bearer " + token} if token else {}
            conn.request("GET" if data is None else "POST", "/studio/v1/" + path,
                         json.dumps(data) if data is not None else None, headers)
            response = conn.getresponse()
            raw = response.read()
            return response.status, json.loads(raw) if raw else None

        try:
            qr = parse_qs(urlparse(host.state.invite(*host.server_address)).query)
            conn.connect()
            assert hashlib.sha256(conn.sock.getpeercert(binary_form=True)).hexdigest() == qr["fp"][0]
            assert request("status")[0] == 401
            data = {"invite": "wrong", "mobile_device_id": "phone", "mobile_display_name": "Test"}
            assert request("pair", data)[0] == 403
            data["invite"] = qr["invite"][0]
            code, result = request("pair", data)
            assert code == 200 and result["host_id"] == qr["fp"][0]
            token = result["token"]
            assert request("pair", data)[0] == 403
            code, snapshot = request("status", token=token)
            assert code == 200 and snapshot["volume"] == 41 and snapshot["active_app"] is None
            assert snapshot["protocol"] == 1 and snapshot["agent_version"].endswith("-dev")
            assert request("config", token=token) == (204, None)
            profile = studio.profiles.example("Phone")
            proposal = {"base_revision": None, "profile": profile}
            socket = conn.sock
            assert request("config", proposal) == (401, {"ok": False, "error": "unauthorized"})
            assert conn.sock is socket
            code, review = request("config", proposal, token)
            assert code == 202 and review["pending"]
            assert request("config", token=token) == (204, None)
            assert request("config", {**proposal, "profile": studio.profiles.example("Other")}, token)[0] == 409
            host.state.review(review["revision"], False)
            assert request("status", token=token)[1]["config_proposal"]["status"] == "rejected"
            assert request("config", proposal, token)[0] == 202
            host.share(b'{"name":"Media"}')
            assert request("status", token=token)[1]["config_proposal"]["status"] == "conflict"
            with pytest.raises(ValueError):
                host.state.review(review["revision"], True)
            assert request("config", proposal, token)[0] == 409
            assert request("config", token=token) == (200, {"name": "Media"})
            proposal["base_revision"] = host.state.revision
            assert request("config", proposal, token)[0] == 202
            host.state.review(review["revision"], True)
            conn.request("GET", "/studio/v1/config", headers={"Authorization": "Bearer " + token})
            response = conn.getresponse()
            assert response.getheader("ETag") == f'"{review["revision"]}"'
            assert json.loads(response.read()) == profile
            assert studio.profiles.load(tmp_path / f"received-{review['revision']}.deckbridge") == profile
            assert request("status", token=token)[1]["config_proposal"]["status"] == "accepted"
            body = {"id": str(uuid.uuid4()), "action": {"type": "volume_set", "volume": 25}}
            assert request("action", body)[0] == 401
            for _ in range(2):
                assert request("action", body, token) == (200, {"ok": True, "id": body["id"]})
            body["action"]["volume"] = 35
            assert request("action", body, token)[0] == 409
            dispatch.assert_called_once()
            host.state.forget()
            assert request("config", token=token)[0] == 401
            assert host.state.config is None
        finally:
            conn.close()
            host.shutdown()
            thread.join()


def test_expired_invite_and_ambiguous_action_are_not_replayed(tmp_path, monkeypatch):
    state = StudioState(tmp_path, "host")
    monkeypatch.setattr("studio_state.time.monotonic", lambda: 0)
    invitation = parse_qs(urlparse(state.invite("127.0.0.1", 8768)).query)["invite"][0]
    monkeypatch.setattr("studio_state.time.monotonic", lambda: 121)
    assert not state.pair({"invite": invitation, "mobile_device_id": "id", "mobile_display_name": "Test"})
    key = str(uuid.uuid4())
    action = {"type": "media", "action": "play_pause"}
    with pytest.raises(KeyboardInterrupt):
        state.perform("phone", key, action, Mock(side_effect=KeyboardInterrupt))
    execute = Mock()
    code, result = StudioState(tmp_path, "host").perform("phone", key, action, execute)
    assert code == 409 and result["error"] == "outcome_unknown"
    execute.assert_not_called()


def test_integration_rejects_non_tailnet_and_real_actions(tmp_path):
    with pytest.raises(ValueError):
        studio.StudioServer(("127.0.0.1", 0), tmp_path, peer="100.64.1.1")
    with studio.StudioServer(("127.0.0.1", 0), tmp_path) as host:
        with pytest.raises(ValueError):
            host.share(b"{}")
        host.peer = "100.64.1.1"
        assert not host.verify_request(None, ("100.64.1.2", 99))
        host.dispatch({"type": "test_echo"})
        with pytest.raises(PermissionError):
            host.dispatch({"type": "media", "action": "vol_up"})


def test_private_invitation_is_test_only_and_removed_after_pair(tmp_path):
    folder = tmp_path / "isolated"
    folder.mkdir()
    studio.restrict_test_folder(folder)
    with studio.StudioServer(("127.0.0.1", 0), folder) as host:
        with pytest.raises(PermissionError):
            host.test_invitation()
        host.peer = "127.0.0.1"
        path = host.test_invitation()
        if sys.platform != "win32":
            assert path.stat().st_mode & 0o077 == 0
        invitation = parse_qs(urlparse(path.read_text()).query)["invite"][0]
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.load_verify_locations(cafile=str(folder / "identity.pem"))
        conn = HTTPSConnection(*host.server_address, context=context, timeout=5)
        thread = threading.Thread(target=host.serve_forever, daemon=True)
        thread.start()
        try:
            conn.request("POST", "/studio/v1/pair", json.dumps({
                "invite": invitation, "mobile_device_id": "test", "mobile_display_name": "Android",
            }))
            assert conn.getresponse().status == 200
            assert not path.exists()
        finally:
            conn.close()
            host.shutdown()
            thread.join()


def test_tailnet_requires_local_ip_and_online_android_peer(monkeypatch):
    peer = {"TailscaleIPs": ["100.64.1.2"], "OS": "android", "Online": True}
    status = {"BackendState": "Running", "Self": {"TailscaleIPs": ["100.64.1.1"]}, "Peer": {"device": peer}}
    monkeypatch.setattr(studio.subprocess, "run", lambda *args, **kw: Mock(stdout=json.dumps(status)))
    studio.check_tailnet("100.64.1.1", "100.64.1.2")
    with pytest.raises(ValueError):
        studio.check_tailnet("100.64.1.3", "100.64.1.2")
    peer["Online"] = False
    with pytest.raises(ValueError):
        studio.check_tailnet("100.64.1.1", "100.64.1.2")


def test_studio_entry_does_not_start_legacy_services(monkeypatch):
    import server
    start = Mock()
    monkeypatch.setattr(studio, "main", start)
    monkeypatch.setattr(sys, "argv", ["server.py", "--studio", "--host", "127.0.0.1"])
    server.main()
    start.assert_called_once_with(["--host", "127.0.0.1"], window=True)


@pytest.mark.parametrize("arguments", [[], ["--studio"]])
def test_installed_picker_starts_no_listener_by_default(monkeypatch, arguments):
    import server
    import studio_window
    picker = Mock(return_value=False)
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setattr(sys, "argv", ["DeckBridge", *arguments])
    monkeypatch.setattr(studio_window, "launch", picker)
    never = Mock(side_effect=AssertionError("unexpected service startup"))
    monkeypatch.setattr(studio, "serve", never)
    monkeypatch.setattr(server, "_maybe_prompt_windows_firewall_inbound", never)
    monkeypatch.setattr(server, "start_discovery_responder", never)
    server.main()
    picker.assert_called_once_with(allow_legacy=not arguments)
    never.assert_not_called()


def test_platform_status_does_not_request_foreground_without_opt_in(monkeypatch):
    foreground = Mock(return_value="test.app")
    monkeypatch.setattr(desktop, "active_app", foreground)
    monkeypatch.setattr(desktop, "volume", Mock(side_effect=OSError))
    monkeypatch.setattr(desktop, "playback", lambda: None)
    result = desktop.status({})
    foreground.assert_not_called()
    assert result["volume"] is None and "volume_set" not in result["capabilities"]
    assert desktop.status({"active_app": True})["active_app"] == "test.app"


def test_echo_status_never_loads_native_sensors(monkeypatch):
    sensor = Mock(side_effect=AssertionError("unexpected desktop access"))
    for name in ("volume", "active_app", "playback", "keyboard_available", "obs", "mixer"):
        monkeypatch.setattr(desktop, name, sensor)
    snapshot = desktop.status({"active_app": True, "obs": {}, "mixer": True}, integration=True)
    sensor.assert_not_called()
    assert snapshot["capabilities"] == ["test_echo"]
    assert snapshot["volume"] is snapshot["muted"] is snapshot["playback"] is None


@pytest.mark.skipif(sys.platform not in ("darwin", "win32"), reason="Native desktop adapters")
@pytest.mark.parametrize("sample", json.loads(
    (Path(__file__).parent / "fixtures" / "studio-active-apps.json").read_bytes()
), ids=lambda item: item["template"])
def test_native_active_app_identifier_is_dynamic_and_opt_in(sample, monkeypatch):
    monkeypatch.setattr(desktop, "volume", lambda: None)
    monkeypatch.setattr(desktop, "playback", lambda: None)
    monkeypatch.setattr(desktop, "keyboard_available", lambda: False)
    if sys.platform == "win32":
        import psutil
        user = Mock()
        user.GetForegroundWindow.return_value = 42
        def set_pid(handle, ptr):
            desktop.ctypes.cast(ptr, desktop.ctypes.POINTER(desktop.ctypes.c_ulong))[0] = 17
        user.GetWindowThreadProcessId.side_effect = set_pid
        monkeypatch.setattr(desktop.ctypes.windll, "user32", user)
        lookup = Mock()
        lookup.return_value.name.return_value = "C:\\Sample\\" + sample["process"]
        monkeypatch.setattr(psutil, "Process", lookup)
        expected = sample["windows"]
    else:
        appkit = Mock()
        lookup = appkit.NSWorkspace.sharedWorkspace.return_value.frontmostApplication
        lookup.return_value.bundleIdentifier.return_value = sample["darwin"]
        monkeypatch.setitem(sys.modules, "AppKit", appkit)
        expected = sample["darwin"]
    assert desktop.status({})["active_app"] is None
    assert desktop.status({"active_app": True}, integration=True)["active_app"] is None
    lookup.assert_not_called()
    snapshot = desktop.status({"active_app": True})
    assert snapshot["active_app"] == expected
    assert "active_app" in snapshot["capabilities"]
    lookup.assert_called_once()


def test_dispatch_enforces_local_targets_and_integer_volume(monkeypatch):
    volume = Mock(return_value=(24, False))
    monkeypatch.setattr(desktop, "volume", volume)
    for level in (False, -1, 101, "50", 1.2):
        with pytest.raises(ValueError):
            desktop.dispatch({"type": "volume_set", "volume": level}, {})
    desktop.dispatch({"type": "volume_set", "volume": 24}, {})
    volume.assert_called_once_with(24)
    for action in ({"type": "app_launch", "app_id": "other"}, {"type": "obs_hotkey", "id": "other"},
                   {"type": "app_launch", "app_id": "editor", "args": ["unapproved"]}):
        with pytest.raises(PermissionError):
            desktop.dispatch(action, {"apps": {"editor": {"label": "Editor"}}})
