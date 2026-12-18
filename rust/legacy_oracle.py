"""Probe local legacy HTTP, UDP and operator decisions, never an installed agent."""
import contextlib
import http.client
import json
import os
import socket
import subprocess
from oracle import ROOT

binary = ROOT / "target/debug" / ("legacy-probe.exe" if os.name == "nt" else "legacy-probe")


def request(path, body=None, token=None, expected=200, port=8765):
    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=4)) as client:
        client.request("GET" if body is None else "POST", path, None if body is None else json.dumps(body),
                       {"X-DeckBridge-Pair-Token": token} if token else {})
        response = client.getresponse()
        assert response.status == expected
        return json.load(response)


with subprocess.Popen([binary, "--classic-fixture"], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    try:
        assert child.stdout.readline().strip() == "ready"
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.settimeout(3)
            sock.sendto(b"DECKBRIDGE_DISCOVER_v1", ("127.0.0.1", 8766))
            reply = json.loads(sock.recv(512))
            assert reply["port"] == 8765 and reply["ip"] == "127.0.0.1"
        assert request("/health")["pairing"]["agent_state"] == "idle"
        session = request("/v1/pairing/host/qr-sessions", {})
        path = "/v1/pairing/sessions/" + session["session_id"]
        request(path + "/claim", {"mobile_device_id": "fixture"})
        request(path + "/claim", {"mobile_device_id": "other"}, expected=409)
        assert request(path)["status"] == "pending_approval"
        print("approve " + session["pairing_code"], file=child.stdin, flush=True)
        assert child.stdout.readline().strip() == "ok"
        token = request(path)["pair_token"]
        assert request("/health", token=token)["pairing"]["pair_token_valid"]
        request("/action", {"type": "test_echo"}, expected=401)
        request("/action", {"type": "test_echo"}, token)
        request("/action", {"type": "key", "key": "enter"}, token, 403)
        status = request("/api/status/")
        assert status["state"] == "connected" and status["device_name"] == "Android"
        assert [a["ok"] for a in status["last_actions"]] == [False, True]
        assert token not in json.dumps(status)
        request("/action", {"type": "unrecognized-input"}, token, 403)
        assert request("/api/status")["last_actions"][0]["type"] == "other"
        for route in ("/api/forget", "/api/pair", "/v1/pairing/host/respond", "/v1/pairing/host/unpair"):
            assert request(route, {}, token, 403)["error"] == "local_operator_required"
        assert request("/health", token=token)["pairing"]["pair_token_valid"]
        print("Legacy loopback discovery, QR claim, approval, token enforcement and action isolation passed")
    finally:
        if child.poll() is None:
            print("quit", file=child.stdin, flush=True)
        assert child.wait(8) == 0


with subprocess.Popen([binary, "--loopback-test"], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    try:
        assert child.stdout.readline().strip() == "ready"
        assert not request("/health", port=18765)["lan_discovery"]["listening"]
        session = request("/v1/pairing/sessions", {"mobile_device_id": "ci"}, port=18765)
        print("a " + session["pairing_code"], file=child.stdin, flush=True)
        assert child.stdout.readline().strip() == "ok"
        token = request("/v1/pairing/sessions/" + session["session_id"], port=18765)["pair_token"]
        assert request("/action", {"type": "test_echo"}, token, 403, 18765)["error"] == "actions_disabled"
        print("u", file=child.stdin, flush=True)
        assert child.stdout.readline().strip() == "ok"
        assert request("/api/status", port=18765)["state"] == "idle"
    finally:
        if child.poll() is None:
            print("q", file=child.stdin, flush=True)
        assert child.wait(8) == 0
