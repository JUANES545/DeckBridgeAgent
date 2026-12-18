"""Synthetic, loopback-only Python/native Studio interchange and restart checks."""
import concurrent.futures
import contextlib
import hashlib
import http.client
import json
import os
from pathlib import Path
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import time
import statistics
import uuid
from urllib.parse import parse_qs, urlparse

from oracle import ROOT, oracle
from studio_state import StudioState

BIN = ROOT / "target" / "debug" / ("studio-probe.exe" if os.name == "nt" else "studio-probe")


@contextlib.contextmanager
def session(folder):
    child = subprocess.Popen([BIN, folder], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
    try:
        port, pin = child.stdout.readline().strip().split()
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
        context.load_verify_locations(cafile=str(folder / "identity.pem"))

        def request(path, data=None, token=None, expected=200):
            with contextlib.closing(http.client.HTTPSConnection("127.0.0.1", int(port), context=context, timeout=6)) as conn:
                conn.connect()
                assert hashlib.sha256(conn.sock.getpeercert(binary_form=True)).hexdigest() == pin
                headers = {"Authorization": "Bearer " + token} if token else {}
                conn.request("GET" if data is None else "POST", "/studio/v1/" + path,
                             json.dumps(data) if data is not None else None, headers)
                res = conn.getresponse()
                assert res.status == expected, (path, res.status, expected)
                raw = res.read()
                if path == "config" and expected == 200:
                    assert res.getheader("ETag") == '"' + hashlib.sha256(raw).hexdigest() + '"'
                return json.loads(raw) if raw else None

        def command(cmd):
            print(cmd, file=child.stdin, flush=True)
            assert child.stdout.readline().strip() == "ok"
            if cmd == "invite":
                path = folder / "invite.uri"
                query = parse_qs(urlparse(path.read_text()).query)
                path.unlink()
                assert query["fp"] == [pin] and query["p"] == [port]
                return {"invite": query["invite"][0], "mobile_device_id": "ci", "mobile_display_name": "CI"}
        yield request, command, pin
    finally:
        if child.poll() is None:
            print("quit", file=child.stdin, flush=True)
        assert child.wait(10) == 0


def exercise(folder):
    with session(folder) as (call, cmd, pin):
        invite = cmd("invite")
        cmd("cancel")
        call("pair", invite, expected=403)
        invite = cmd("invite")
        token = call("pair", invite)["token"]
        call("pair", invite, expected=403)
        call("status", token="invalid", expected=401)
        assert call("status", token=token)["host_id"] == pin
        catalog = folder / "catalog.json"
        catalog.write_text('{"audio":true,"mixer":true}', encoding="utf-8")
        denied = {"id": str(uuid.uuid4()), "action": {"type": "volume_set", "volume": 101}}
        assert call("action", denied, token, 403)["error"] == "not_allowed"
        catalog.unlink()
        proposal = {"base_revision": None, "profile": oracle.example("Demo 💡")}
        revision = call("config", proposal, token, 202)["revision"]
        assert revision == hashlib.sha256(oracle.encode(proposal["profile"])).hexdigest()
        call("config", token=token, expected=204)
        cmd("accept " + revision)
        assert call("config", token=token) == proposal["profile"]
        call("config", proposal, token, 409)
        echo = {"id": str(uuid.uuid4()), "action": {"type": "test_echo"}}
        with concurrent.futures.ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(lambda _: call("action", echo, token), range(8)))
        assert all(item["id"] == echo["id"] and item["ok"] for item in results)
    db = StudioState(folder, pin)
    assert db.authorized("Bearer " + token)
    assert db.perform("phone", echo["id"], echo["action"], lambda _: sys.exit("duplicate"))[0] == 200
    action = {"unicode": "Café 🎛 \x7f", "nested": {"z": True, "a": ["\n", 12]}}
    uid = str(uuid.uuid4())
    db.perform("phone", uid, action, lambda _: None)
    uncertain = str(uuid.uuid4())
    with contextlib.closing(sqlite3.connect(db.database)) as sql, sql:
        sql.execute("INSERT INTO receipts SELECT source,?,request,NULL,NULL FROM receipts WHERE id=?", (uncertain, uid))
    with session(folder) as (call, cmd, new_pin):
        assert pin == new_pin
        assert call("action", {"id": uid, "action": action}, token)["ok"]
        assert call("action", {"id": uncertain, "action": action}, token, 409)["error"] == "outcome_unknown"
        assert call("action", {"id": echo["id"], "action": action}, token, 409)["error"] == "id_conflict"
        cmd("revoke")
        call("status", token=token, expected=401)
    print("TLS pin, one-use pairing, config consent, ETag, concurrent replay and SQLite interchange passed")


def soak(folder):
    started = time.monotonic()
    durations = []
    previous = None
    for cycle in range(13):
        with session(folder) as (call, cmd, fingerprint):
            if cycle == 0:
                pin = fingerprint
                token = call("pair", cmd("invite"))["token"]
            assert fingerprint == pin
            if previous:
                assert call("action", previous, token)["ok"]
                assert call("action", {**previous, "action": {}}, token, 409)["error"] == "id_conflict"
            until = started + 1801 * (cycle + 1) / 13
            while time.monotonic() < until:
                begin = time.monotonic()
                assert call("status", token=token)["host_id"] == pin
                durations.append(1000 * (time.monotonic()-begin))
                previous = {"id": str(uuid.uuid4()), "action": {"type": "test_echo"}}
                for _ in range(2):
                    assert call("action", previous, token)["id"] == previous["id"]
                time.sleep(.7)
        with contextlib.closing(sqlite3.connect(folder / "studio.sqlite3")) as db:
            assert db.execute("SELECT count(*) FROM receipts WHERE status=200").fetchone()[0] == len(durations)
        print("cycle", cycle, "total receipts", len(durations), flush=True)
    print("seconds", time.monotonic()-started, "status ms p50/p95", statistics.median(durations),
          statistics.quantiles(durations, n=100)[94])


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        (soak if "--soak" in sys.argv else exercise)(Path(directory))
