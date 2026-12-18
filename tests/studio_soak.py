"""Windows CI: restart real HTTPS processes, drop acknowledgements and replay receipts."""
import hashlib
import json
import multiprocessing
import os
import ssl
import sys
import tempfile
import threading
import time
import uuid
from http.client import HTTPSConnection, RemoteDisconnected
from pathlib import Path
from urllib.parse import parse_qs, urlparse

import studio
import studio_desktop


def exit_sensor(channel):
    channel.recv()
    os._exit(17)


def run_host(folder, port, channel, fail_sensor):
    class DropFirstAck(studio.StudioHandler):
        def reply(self, code, body=None, *, close=False):
            if self.path.endswith("/action") and code == 200 and self.server.drop_ack:
                self.server.drop_ack = False
                self.close_connection = True
                return
            super().reply(code, body, close=close)

    class Echo(studio.StudioServer):
        drop_ack = True

        def dispatch(self, action):
            if action != {"type": "test_echo"}:
                raise PermissionError
            with (folder / "executions").open("a", encoding="ascii") as log:
                log.write("echo\n")

    if fail_sensor:
        studio_desktop._telemetry_worker = exit_sensor
    with Echo(("127.0.0.1", port), folder) as host:
        host.RequestHandlerClass = DropFirstAck
        invitation = None if host.state.paired() else host.state.invite(*host.server_address)
        worker = threading.Thread(target=host.serve_forever, args=(.05,), daemon=True)
        worker.start()
        try:
            channel.send((host.server_address, host.state.host_id, invitation))
            if channel.recv() != "stop":
                raise RuntimeError("Unexpected control message")
            if fail_sensor:
                assert studio_desktop._reader.retry_at > 0, "Sensor failure was not exercised"
            else:
                assert studio_desktop._reader.retry_at == 0, "Unplanned native worker loss"
        finally:
            host.shutdown()
            worker.join()
            code = studio_desktop._reader.close()
            if not fail_sensor:
                assert code == 0, f"Native worker exit code {code}"


def run(folder, cycles, duration):
    started = time.monotonic()
    ctx = multiprocessing.get_context("spawn")
    port = 0
    token = previous = pin = None
    stats = dict(restarts=0, statuses=0, reconnects=0, lost_acks=0, replays=0, conflicts=0)
    for n in range(cycles + 1):
        parent, child = ctx.Pipe()
        process = ctx.Process(target=run_host, args=(folder, port, child, n == 1))
        process.start()
        child.close()
        conn = None
        try:
            assert parent.poll(30), "TLS startup timed out"
            address, fingerprint, invitation = parent.recv()
            if not port:
                port, pin = address[1], fingerprint
            else:
                stats["restarts"] += 1
                assert address[1] == port and fingerprint == pin and invitation is None
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_CLIENT)
            context.load_verify_locations(cafile=str(folder / "identity.pem"))

            def connect():
                client = HTTPSConnection(*address, context=context, timeout=8)
                client.connect()
                assert hashlib.sha256(client.sock.getpeercert(binary_form=True)).hexdigest() == pin
                stats["reconnects"] += 1
                return client

            def call(path, body=None, expected=200):
                headers = {"Authorization": "Bearer " + token} if token else {}
                conn.request("GET" if body is None else "POST", "/studio/v1/" + path,
                             json.dumps(body) if body is not None else None, headers)
                response = conn.getresponse()
                assert response.status == expected, (path, response.status)
                return json.loads(response.read())

            conn = connect()
            if n == 0:
                secret = parse_qs(urlparse(invitation).query)["invite"][0]
                token = call("pair", {"invite": secret, "mobile_device_id": "soak",
                                      "mobile_display_name": "CI phone"})["token"]
            if previous:
                # The first action of each *new* process is a replay. Drop its
                # response too, then prove both attempts were read-only.
                try:
                    call("action", previous)
                    raise AssertionError("Expected lost reply")
                except RemoteDisconnected:
                    stats["lost_acks"] += 1
                conn.close()
                conn = connect()
                assert call("action", previous) == {"id": previous["id"], "ok": True}
                assert call("action", {**previous, "action": {"type": "other"}}, 409)["error"] == "id_conflict"
                stats["conflicts"] += 1
                stats["replays"] += 2
            if n < cycles:
                current = {"id": str(uuid.uuid4()), "action": {"type": "test_echo"}}
                if n == 0:
                    try:
                        call("action", current)
                        raise AssertionError("Expected lost reply")
                    except RemoteDisconnected:
                        stats["lost_acks"] += 1
                    conn.close()
                    conn = connect()
                else:
                    assert call("action", current)["ok"]
                assert call("action", current)["ok"]
                stats["replays"] += 1
                previous = current
            deadline = started + duration * (n + 1) / (cycles + 1)
            count = 0
            while count < 3 or time.monotonic() < deadline:
                snapshot = call("status")
                assert snapshot["host_id"] == pin and snapshot["protocol"] == 1
                if n == 1:
                    assert snapshot["playback"] is None
                count += 1
                stats["statuses"] += 1
                if count % 5 == 0:
                    conn.close()
                    conn = connect()
                time.sleep(.25)
            assert len((folder / "executions").read_text().splitlines()) == min(n + 1, cycles)
            parent.send("stop")
            process.join(15)
            assert process.exitcode == 0, f"Unexpected server exit: {process.exitcode}"
            print(f"cycle={n} statuses={count} server exit=0", flush=True)
        finally:
            if conn:
                conn.close()
            parent.close()
            if process.is_alive():
                process.terminate()
                process.join(5)
            process.close()
    print(json.dumps({**stats, "elapsed_s": round(time.monotonic() - started, 1),
                      "executions": cycles, "duplicates": 0}), flush=True)


if __name__ == "__main__":
    if sys.platform != "win32":
        raise SystemExit("This soak test targets Windows")
    with tempfile.TemporaryDirectory(prefix="studio-soak-") as folder:
        run(Path(folder), cycles=12, duration=300)
