import json
from unittest.mock import Mock

import pytest

import mac_bridge_client as bridge


@pytest.fixture
def config(tmp_path, monkeypatch):
    path = tmp_path / "mac_bridge.json"
    monkeypatch.setattr(bridge, "_STATE_DIR", tmp_path)
    monkeypatch.setattr(bridge, "_BRIDGE_CONFIG_JSON", path)
    return path


@pytest.mark.parametrize("port", ["broken", 65536, -1, [], True])
def test_invalid_lan_port_does_not_stop_reconnect(config, monkeypatch, port):
    config.write_text(json.dumps({
        "android_ip": "192.0.2.2", "android_port": port, "tailscale_ip": "192.0.2.3",
    }))
    monkeypatch.setattr(bridge, "_adb_connected_device", lambda: None)
    health = Mock(return_value=True)
    monkeypatch.setattr(bridge, "_health_ok", health)
    assert bridge._resolve_base_url(None) == "http://192.0.2.3:8767"
    health.assert_called_once_with("http://192.0.2.3:8767", None)


def test_failed_replace_keeps_previous_config(config, monkeypatch):
    original = '{"android_ip":"192.0.2.1"}'
    config.write_text(original)
    monkeypatch.setattr(type(config), "replace", Mock(side_effect=OSError("disk full")))
    with pytest.raises(OSError, match="disk full"):
        bridge._write_bridge_config({"tailscale_ip": "192.0.2.2"})
    assert config.read_text() == original
    assert not config.with_suffix(".tmp").exists()


def test_corrupt_cache_does_not_drop_connection_or_overwrite_file(config, monkeypatch, caplog):
    config.write_text("{unfinished")
    monkeypatch.setattr(bridge, "_adb_connected_device", lambda: "test-phone")
    monkeypatch.setattr(bridge, "_adb_setup_forward", lambda device: True)
    monkeypatch.setattr(bridge, "_health_ok", lambda url, token: True)
    assert bridge._resolve_base_url(None) == "http://127.0.0.1:8767"
    assert config.read_text() == "{unfinished"
    assert "could not save endpoint" in caplog.text
