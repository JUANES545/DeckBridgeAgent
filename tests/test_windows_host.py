import ctypes
import io
import json
import sys
from http.client import HTTPConnection
from pathlib import Path
from unittest.mock import Mock

import pytest

if sys.platform != "win32":
    pytest.skip("Windows host integration", allow_module_level=True)

import server


def test_companion_is_lazy_and_reopens_after_native_close(monkeypatch):
    import windows_tray
    monkeypatch.setattr(windows_tray.pystray, "Icon", Mock())
    monkeypatch.setattr(windows_tray, "_tray_icon_image", Mock())
    first, second = Mock(), Mock()
    factory = Mock(side_effect=[first, second])
    monkeypatch.setattr(windows_tray.multiprocessing, "Process", factory)
    tray = windows_tray.WindowsTray(18767)
    factory.assert_not_called()
    tray.open_window_clicked(tray._icon, None)
    assert factory.call_args.kwargs["args"][0] == 18767
    first.is_alive.return_value = False
    tray.open_window_clicked(tray._icon, None)
    first.close.assert_called_once()
    assert factory.call_count == 2
    second.is_alive.return_value = False
    tray.run()
    second.join.assert_called_once_with(timeout=5)
    second.close.assert_called_once()


@pytest.mark.parametrize("redirected", [True, False])
def test_desktop_preview_runs_real_http_under_tray_without_lan(monkeypatch, redirected):
    import windows_tray
    monkeypatch.setattr(sys, "argv", ["DeckBridge.exe", "--desktop-test"])
    monkeypatch.setattr(sys, "stderr", None)
    stream = io.TextIOWrapper(io.BytesIO(), encoding="cp1252") if redirected else None
    monkeypatch.setattr(sys, "stdout", stream)
    never = Mock(side_effect=AssertionError("unexpected system operation"))
    monkeypatch.setattr(server, "_maybe_prompt_windows_firewall_inbound", never)
    monkeypatch.setattr(server, "start_discovery_responder", never)
    monkeypatch.setattr(server, "execute_lan_action", never)
    tray = Mock()
    def inspect():
        conn = HTTPConnection("127.0.0.1", 18767, timeout=5)
        try:
            conn.request("GET", "/api/status")
            status = json.load(conn.getresponse())
            assert status["port"] == 18767 and status["lan_ip"] == "127.0.0.1"
            assert status["udp_ok"] is False
            conn.request("GET", "/ui")
            assert b"DeckBridge" in conn.getresponse().read()
            conn.request("POST", "/action", "{}")
            assert conn.getresponse().status == 403
        finally:
            conn.close()
    tray.run.side_effect = inspect
    factory = Mock(return_value=tray)
    monkeypatch.setattr(windows_tray, "WindowsTray", factory)
    server.main()
    factory.assert_called_once_with(18767)
    tray.run.assert_called_once()
    never.assert_not_called()


def test_skip_firewall_does_not_even_query_rules(monkeypatch):
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.setenv("DECKBRIDGE_SKIP_FIREWALL", "1")
    query = Mock()
    monkeypatch.setattr(server, "_windows_firewall_rule_exists", query)
    server._maybe_prompt_windows_firewall_inbound(Path(sys.executable), 8765)
    query.assert_not_called()


def test_packaged_firewall_setup_preserves_existing_rules(monkeypatch, tmp_path):
    monkeypatch.setattr(sys, "frozen", True, raising=False)
    monkeypatch.delenv("DECKBRIDGE_SKIP_FIREWALL", raising=False)
    monkeypatch.setattr(server, "_windows_firewall_rule_exists", lambda name: False)
    monkeypatch.setattr(server.tempfile, "tempdir", str(tmp_path))
    monkeypatch.setattr(ctypes.windll.shell32, "ShellExecuteW", Mock(return_value=33))
    server._maybe_prompt_windows_firewall_inbound(tmp_path / "DeckBridge.exe", 8765)
    script = next(tmp_path.glob("deckbridge_fw_*.bat")).read_text(encoding="utf-8").lower()
    assert "remove-netfirewallrule" not in script
    assert "delete rule" not in script
    assert "protocol=tcp" in script and "protocol=udp" in script


def test_pairing_console_is_temporary_and_never_dispatches_actions(monkeypatch, tmp_path):
    monkeypatch.setattr(sys, "argv", ["server.py", "--loopback-test"])
    monkeypatch.setenv("DECKBRIDGE_STATE_DIR", str(tmp_path))
    monkeypatch.delenv("DECKBRIDGE_NO_CONSOLE_MENU", raising=False)
    unexpected = Mock(side_effect=AssertionError("unexpected desktop or network operation"))
    for name in ("_maybe_prompt_windows_firewall_inbound", "start_discovery_responder",
                 "_lan_ipv4_for_reply", "execute_lan_action"):
        monkeypatch.setattr(server, name, unexpected)

    states = []

    def console(ux, pairing, httpd):
        assert httpd.server_address == ("127.0.0.1", 18765)
        states.append(ux._state_dir)
        assert ux._state_dir != tmp_path
        conn = HTTPConnection("127.0.0.1", 18765, timeout=5)
        try:
            conn.request("GET", "/health")
            health = json.load(conn.getresponse())
            assert not health["lan_discovery"]["listening"]
            assert not health["pairing"]["paired"]
            conn.request("POST", "/v1/pairing/sessions", json.dumps({"mobile_device_id": "test-phone"}))
            assert json.load(conn.getresponse())["ok"]
            ux.menu_approve(pairing)
            assert (ux._state_dir / "paired_device.json").is_file()
            conn.request("POST", "/action", "{}")
            assert conn.getresponse().status == 401
        finally:
            conn.close()
        conn = HTTPConnection("127.0.0.1", 18765, timeout=5)
        try:
            pairing.unpair()
            conn.request("POST", "/action", "{}")
            response = conn.getresponse()
            assert response.status == 403
            assert response.getheader("Connection") == "close"
            assert response.will_close
            assert json.load(response)["error"] == "actions_disabled"
        finally:
            conn.close()

    monkeypatch.setattr(server.AgentUx, "stdin_loop", console)
    server.main()
    unexpected.assert_not_called()
    assert not states[0].exists()
    assert not list(tmp_path.iterdir())
