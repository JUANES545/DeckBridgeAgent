"""Desktop adapters. Only local policy supplies launch targets or OBS chords."""
from __future__ import annotations

import asyncio
import atexit
import ctypes
import gc
import json
import logging
import multiprocessing
import re
import subprocess
import sys
import threading
import time
from pathlib import Path

from studio_integrations import sessions, obs


def policy(folder: Path) -> dict:
    try:
        data = json.loads((folder / "catalog.json").read_text(encoding="utf-8"))
    except FileNotFoundError:
        return {}
    if not isinstance(data, dict) or data.keys() - {"apps", "obs_hotkeys", "active_app", "mcp", "obs", "mixer"}:
        raise ValueError("Invalid Studio catalog")
    if type(data.get("mixer", False)) is not bool:
        raise ValueError("Invalid mixer opt-in")
    if "obs" in data:
        config = data["obs"]
        if (not isinstance(config, dict) or config.keys() - {"scenes", "port"}
                or type(config.get("port", 4455)) is not int or not 1 <= config.get("port", 4455) <= 65535
                or not isinstance(config.get("scenes"), list)
                or not all(isinstance(s, str) and s.strip() for s in config["scenes"])):
            raise ValueError("Invalid OBS scene catalog")
    if type(data.get("active_app", False)) is not bool:
        raise ValueError("Invalid active_app opt-in")
    for group in ("apps", "obs_hotkeys", "mcp"):
        entries = data.get(group, {})
        if not isinstance(entries, dict):
            raise ValueError("Invalid catalog group")
        for key, entry in entries.items():
            if not re.fullmatch(r"[A-Za-z0-9_-]{1,64}", key) or not isinstance(entry, dict):
                raise ValueError("Invalid catalog ID")
            if group != "mcp" and (not isinstance(entry.get("label"), str) or not entry["label"].strip()):
                raise ValueError("Missing catalog label")
    return data


def active_app() -> str | None:
    if sys.platform == "darwin":
        from AppKit import NSWorkspace
        app = NSWorkspace.sharedWorkspace().frontmostApplication()
        return app.bundleIdentifier() if app else None
    import psutil
    user = ctypes.windll.user32
    user.GetForegroundWindow.restype = ctypes.c_void_p
    pid = ctypes.c_ulong()
    user.GetWindowThreadProcessId(ctypes.c_void_p(user.GetForegroundWindow()), ctypes.byref(pid))
    if pid.value:
        try:
            return Path(psutil.Process(pid.value).name()).name.lower()
        except psutil.Error:
            return None
    return None


def mixer(action: dict | None = None) -> list[dict]:
    if sys.platform != "win32":
        raise PermissionError("Windows only")
    return _reader.request("mixer", action)


def volume(level: int | None = None) -> tuple[int, bool]:
    if sys.platform == "win32":
        return _reader.request("volume", level)
    script = "set v to get volume settings\nreturn (output volume of v as text) & \":\" & (output muted of v as text)"
    if level is not None:
        script = f"set volume output volume {level}\n" + script
    output = subprocess.run(["/usr/bin/osascript", "-e", script], capture_output=True,
                            text=True, check=True, timeout=3).stdout.strip()
    value, muted = output.split(":")
    if muted not in ("true", "false"):
        raise ValueError("Unknown mute state")
    return int(value), muted == "true"


def _windows_audio(operation, value):
    from pycaw.pycaw import AudioUtilities
    if operation == "mixer":
        return sessions(AudioUtilities.GetAllSessions(), value)
    if operation != "volume":
        raise ValueError("Unknown audio operation")
    device = AudioUtilities.GetSpeakers()
    if device is None:
        raise OSError("No output device")
    audio = device.EndpointVolume
    if value is not None:
        audio.SetMasterVolumeLevelScalar(value / 100, None)
    return round(audio.GetMasterVolumeLevelScalar() * 100), bool(audio.GetMute())


async def _windows_telemetry(channel):
    # comtypes initializes the importing thread. Keep it alive until all COM
    # references (including exception tracebacks) have been released.
    manager = None
    while await asyncio.to_thread(channel.poll, 60):
        try:
            message = channel.recv()
        except EOFError:
            return
        if message is None:
            return
        operation, value = message
        try:
            if operation == "playback":
                from winrt.windows.media.control import GlobalSystemMediaTransportControlsSessionManager as Manager
                if manager is None:
                    manager = await asyncio.wait_for(Manager.request_async(), timeout=2)
                session = manager.get_current_session()
                name = session.get_playback_info().playback_status.name.lower() if session else None
                result = name if name in ("playing", "paused", "stopped") else None
            else:
                result = _windows_audio(operation, value)
        except Exception as exc:
            if operation == "playback":
                manager = None
            channel.send((type(exc).__name__, None))
        else:
            channel.send((None, result))


def _telemetry_worker(channel):
    sys.coinit_flags = 0  # COINIT_MULTITHREADED, only in the native worker.
    try:
        with channel:
            asyncio.run(_windows_telemetry(channel))
    except (EOFError, BrokenPipeError):
        return
    finally:
        # Collect cycles holding native interfaces on the owning thread, before
        # comtypes' interpreter-exit hook tears down the apartment.
        gc.collect()


class WindowsTelemetry:
    """Serialize WinRT and Core Audio in one process, isolated from HTTPS."""

    def __init__(self):
        self.lock = threading.RLock()
        self.process = None
        self.channel = None
        self.retry_at = 0.0

    def close(self):
        with self.lock:
            if self.channel is not None:
                try:
                    self.channel.send(None)
                except (OSError, EOFError):
                    logging.debug("Telemetry channel already closed")
                self.channel.close()
                self.channel = None
            if self.process is not None:
                self.process.join(timeout=1)
                if self.process.is_alive():
                    self.process.terminate()
                    self.process.join(timeout=1)
                exitcode = self.process.exitcode
                self.process.close()
                self.process = None
                if exitcode:
                    logging.warning("Native telemetry exited with code %s", exitcode)
                return exitcode

    def request(self, operation, value=None):
        with self.lock:
            if time.monotonic() < self.retry_at:
                raise OSError("Native telemetry is cooling down")
            try:
                if self.process is None or not self.process.is_alive():
                    self.close()
                    ctx = multiprocessing.get_context("spawn")
                    self.channel, child = ctx.Pipe()
                    with child:
                        process = ctx.Process(target=_telemetry_worker, args=(child,), daemon=True)
                        process.start()
                        self.process = process
                self.channel.send((operation, value))
                if not self.channel.poll(3):
                    raise TimeoutError
                error, result = self.channel.recv()
            except (EOFError, OSError, RuntimeError) as exc:
                self.close()
                self.retry_at = time.monotonic() + 30
                logging.warning("Telemetry worker disconnected (%s); retry in 30 s", type(exc).__name__)
                raise OSError("Native telemetry interrupted") from exc
            if error:
                failure = {"ValueError": ValueError, "PermissionError": PermissionError}.get(error, OSError)
                raise failure(f"Native {operation} unavailable ({error})")
            return result


_reader = WindowsTelemetry()
atexit.register(_reader.close)


def playback():
    if sys.platform == "win32":
        return _reader.request("playback")
    # Avoid Apple Events prompts or starting a player just to poll it.
    return None


def stop_telemetry():
    _reader.close()


def optional(fn):
    try:
        return fn()
    except Exception as exc:
        logging.warning("Studio %s unavailable (%s)", getattr(fn, "__name__", "sensor"), type(exc).__name__)
        return None


def keyboard_available() -> bool:
    if sys.platform == "darwin":
        from macos_accessibility import accessibility_trusted
        return accessibility_trusted() is True
    return sys.platform == "win32"


def launch_path(entry: dict) -> Path:
    path = Path(entry.get("path", ""))
    if not path.is_absolute() or str(path).startswith("\\\\") or path.is_symlink():
        raise PermissionError("Local absolute application path required")
    target = path.resolve(strict=True)
    if sys.platform == "win32":
        if target.suffix.lower() != ".exe" or not target.is_file():
            raise PermissionError("Expected a Windows executable")
    elif target.suffix != ".app" or not target.is_dir():
        raise PermissionError("Expected a macOS application")
    return target


def status(catalog: dict, *, integration=False) -> dict:
    os_name = "windows" if sys.platform == "win32" else "darwin"
    if integration:
        return {"agent_os": os_name, "capabilities": ["test_echo"], "volume": None,
                "muted": None, "playback": None, "active_app": None, "apps": [],
                "obs_hotkeys": [], "obs": None, "mixer": []}
    capabilities = []
    apps, hotkeys = [], []
    for key, entry in catalog.get("apps", {}).items():
        try:
            launch_path(entry)
        except (OSError, TypeError, ValueError):
            continue
        apps.append({"id": key, "label": entry["label"]})
    if apps:
        capabilities.append("app_launch")
    if keyboard_available():
        capabilities.extend(("media", "key", "combo", "text"))
        hotkeys = [{"id": key, "label": entry["label"]} for key, entry in catalog.get("obs_hotkeys", {}).items()
                   if valid_keys(entry.get("keys"))]
        if hotkeys:
            capabilities.append("obs_hotkey")
    level, muted = optional(volume) or (None, None)
    if level is not None:
        capabilities.append("volume_set")
    player = optional(playback)
    if player:
        capabilities.append("playback")
    foreground = None
    if catalog.get("active_app") is True:
        foreground = optional(active_app)
        capabilities.append("active_app")
    obs_state = None
    channels = []
    if "obs" in catalog:
        obs_state = optional(lambda: obs(catalog["obs"])) or {"connected": False, "scene": None,
                                                              "scenes": [], "recording": None, "streaming": None}
        if obs_state["scenes"]:
            capabilities.append("obs_scene")
    if catalog.get("mixer") is True and sys.platform == "win32":
        channels = optional(mixer) or []
        if channels:
            capabilities.append("mixer_set")
    return {"agent_os": os_name,
            "capabilities": capabilities, "volume": level, "muted": muted, "playback": player,
            "active_app": foreground, "apps": apps, "obs_hotkeys": hotkeys, "obs": obs_state, "mixer": channels}


def valid_keys(keys) -> bool:
    return isinstance(keys, list) and 1 <= len(keys) <= 8 and all(
        isinstance(key, str) and re.fullmatch(r"[a-zA-Z0-9]|ctrl|control|shift|alt|cmd|win|super|up|down|left|right", key)
        for key in keys)


def dispatch(action: dict, catalog: dict) -> None:
    kind = action.get("type")
    if kind == "obs_scene":
        if "obs" not in catalog or action.keys() != {"type", "scene"} or not isinstance(action["scene"], str):
            raise PermissionError("OBS scene control not enabled")
        obs(catalog["obs"], action["scene"])
        return
    if kind == "mixer_set":
        if catalog.get("mixer") is not True:
            raise PermissionError("Mixer not enabled")
        mixer(action)
        return
    if kind == "volume_set":
        level = action.get("volume")
        if type(level) is not int or not 0 <= level <= 100:
            raise ValueError("Invalid volume")
        actual, _ = volume(level)
        if abs(actual - level) > 1:
            raise OSError("Volume not applied")
        return
    if kind in ("app_launch", "obs_hotkey"):
        category, field = ("apps", "app_id") if kind == "app_launch" else ("obs_hotkeys", "id")
        key = action.get(field)
        if not isinstance(key, str) or action.keys() != {"type", field} or key not in catalog.get(category, {}):
            raise PermissionError("Not authorized")
        entry = catalog[category][key]
        if kind == "app_launch":
            path = launch_path(entry)
            if sys.platform == "win32":
                subprocess.Popen([str(path)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            else:
                subprocess.run(["/usr/bin/open", str(path)], timeout=5, check=True, capture_output=True)
            return
        action = {"type": "combo", "keys": entry.get("keys")}
        kind = "combo"
    if not keyboard_available():
        raise PermissionError("Input permission required")
    import server
    if kind == "media" and isinstance(action.get("action"), str):
        server.tap_media(action["action"])
    elif kind == "combo" and valid_keys(action.get("keys")):
        server.press_combo(action["keys"])
    elif kind == "key" and isinstance(action.get("key"), str):
        server.tap_named_key(action["key"])
    elif kind == "text" and isinstance(action.get("text"), str) and action["text"]:
        server.type_text_payload(action["text"])
    else:
        raise ValueError("Invalid action")
