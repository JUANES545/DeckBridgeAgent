"""Opt-in OBS v5 scene control and Windows per-session audio."""
import base64
import hashlib
import json
import os
import sys
import uuid
from contextlib import closing


def _challenge(value: str) -> str:
    return base64.b64encode(hashlib.sha256(value.encode()).digest()).decode()


def obs(config: dict, scene: str | None = None) -> dict:
    import websocket
    allowed = config["scenes"]
    if scene is not None and scene not in allowed:
        raise PermissionError("Scene not approved")
    password = os.environ.get("DECKBRIDGE_OBS_PASSWORD")
    if not password:
        raise PermissionError("Missing local OBS credentials")
    port = config.get("port", 4455)
    with closing(websocket.create_connection(f"ws://127.0.0.1:{port}", timeout=1.5,
                                           http_no_proxy=["127.0.0.1"], redirect_limit=0)) as ws:
        def receive(op):
            frame = json.loads(ws.recv())
            if frame.get("op") != op:
                raise OSError("Unexpected OBS reply")
            return frame["d"]

        auth = receive(0).get("authentication")
        if not auth:
            raise PermissionError("Enable authentication in OBS")
        response = _challenge(_challenge(password + auth["salt"]) + auth["challenge"])
        ws.send(json.dumps({"op": 1, "d": {"rpcVersion": 1, "eventSubscriptions": 0, "authentication": response}}))
        receive(2)

        def call(name, **params):
            key = str(uuid.uuid4())
            ws.send(json.dumps({"op": 6, "d": {"requestType": name, "requestId": key, "requestData": params}}))
            reply = receive(7)
            if reply["requestId"] != key or not reply["requestStatus"]["result"]:
                raise OSError("OBS rejected request")
            return reply.get("responseData", {})

        if scene is not None:
            call("SetCurrentProgramScene", sceneName=scene)
            if call("GetCurrentProgramScene")["currentProgramSceneName"] != scene:
                raise OSError("OBS did not confirm scene")
            return {"scene": scene}
        scenes = call("GetSceneList")
        current = scenes["currentProgramSceneName"]
        return {"connected": True, "scene": current if current in allowed else None,
                "scenes": [s["sceneName"] for s in scenes["scenes"] if s["sceneName"] in allowed],
                "recording": call("GetRecordStatus")["outputActive"],
                "streaming": call("GetStreamStatus")["outputActive"]}


def mixer(action: dict | None = None) -> list[dict]:
    if sys.platform != "win32":
        raise PermissionError("Windows only")
    import comtypes
    from pycaw.pycaw import AudioUtilities
    comtypes.CoInitialize()
    try:
        return sessions(AudioUtilities.GetAllSessions(), action)
    finally:
        comtypes.CoUninitialize()


def sessions(entries, action=None):
    result = []
    for entry in entries:
        if not entry.ProcessId or not entry.InstanceIdentifier:
            continue
        key = hashlib.sha256(entry.InstanceIdentifier.encode()).hexdigest()
        if action is not None and key != action.get("id"):
            continue
        volume = entry.SimpleAudioVolume
        if action is not None:
            if action.keys() == {"type", "id", "volume"} and type(action["volume"]) is int and 0 <= action["volume"] <= 100:
                volume.SetMasterVolume(action["volume"] / 100, None)
                if abs(volume.GetMasterVolume() * 100 - action["volume"]) > 1:
                    raise OSError("Session volume not applied")
            elif action.keys() == {"type", "id", "muted"} and type(action["muted"]) is bool:
                volume.SetMute(action["muted"], None)
                if bool(volume.GetMute()) != action["muted"]:
                    raise OSError("Session mute not applied")
            else:
                raise ValueError("Invalid mixer setting")
            return []
        process = entry.Process
        if process is not None:
            result.append({"id": key, "label": process.name(), "volume": round(volume.GetMasterVolume() * 100),
                           "muted": bool(volume.GetMute())})
    if action is not None:
        raise PermissionError("Session no longer available")
    return result
