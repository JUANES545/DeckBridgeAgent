"""Opt-in Studio HTTPS listener. Never starts the legacy server or discovery."""
from __future__ import annotations

import argparse
import csv
import hashlib
import ipaddress
import json
import logging
import os
import ssl
import subprocess
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import studio_desktop as desktop
import studio_profiles as profiles
from studio_state import StudioState, identity, state_dir
from update_checker import studio_version

BASE = "/studio/v1"
TAILNET = ipaddress.ip_network("100.64.0.0/10")


def restrict_test_folder(folder: Path) -> None:
    if os.name != "nt":
        folder.chmod(0o700)
        return
    system = Path(os.environ["SystemRoot"]) / "System32"
    result = subprocess.run([system / "whoami.exe", "/user", "/fo", "csv", "/nh"],
                            capture_output=True, check=True, timeout=5)
    sid = next(csv.reader([result.stdout.decode("ascii", "replace")]))[-1]
    if not sid.startswith("S-1-"):
        raise ValueError("Cannot establish the local user SID")
    subprocess.run([system / "icacls.exe", folder, "/inheritance:r", "/grant:r", f"*{sid}:(OI)(CI)F"],
                   check=True, capture_output=True, timeout=5)


class StudioServer(ThreadingHTTPServer):
    def __init__(self, address, folder: Path, *, peer=None, test_sync=False):
        ip = ipaddress.IPv4Address(address[0])
        if not (ip.is_loopback or ip in TAILNET or any(ip in ipaddress.ip_network(block)
                for block in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"))):
            raise ValueError("Use a specific LAN or Tailscale IP")
        if peer is not None and (ip not in TAILNET or ipaddress.IPv4Address(peer) not in TAILNET or peer == address[0]):
            raise ValueError("Integration requires distinct Tailscale addresses")
        self.peer = peer
        self.profile_sync = not peer or test_sync
        self.folder = folder
        self.catalog = {} if peer else desktop.policy(folder)
        self.slots = threading.BoundedSemaphore(16)
        super().__init__(address, StudioHandler)

    def server_activate(self):
        # Never pin a mistyped phone address or a busy port on first launch.
        self.context, host_id = identity(self.folder, self.server_address[0])
        self.state = StudioState(self.folder, host_id)
        super().server_activate()

    def verify_request(self, request, client_address):
        return (not self.peer or client_address[0] == self.peer) and self.slots.acquire(blocking=False)

    def process_request_thread(self, request, client_address):
        try:
            request.settimeout(10)
            with self.context.wrap_socket(request, server_side=True) as channel:
                self.finish_request(channel, client_address)
        except (ssl.SSLError, ConnectionError, TimeoutError):
            logging.debug("Studio connection closed")
        except Exception as exc:
            logging.error("Studio request failed (%s)", type(exc).__name__)
        finally:
            request.close()
            self.slots.release()

    def dispatch(self, action):
        if self.peer:
            if action != {"type": "test_echo"}:
                raise PermissionError("Integration only")
            return
        desktop.dispatch(action, self.catalog)

    def share(self, raw: bytes) -> None:
        self.state.publish(raw)

    def test_invitation(self) -> Path:
        if not self.peer:
            raise PermissionError("Only available for an isolated test peer")
        path = self.folder / "invite.uri"
        with self.state.lock:
            path.unlink(missing_ok=True)
            uri = self.state.invite(*self.server_address)
            flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL
            with os.fdopen(os.open(path, flags, 0o600), "w", encoding="ascii") as file:
                file.write(uri)
            invitation = self.state.invitation

        def expire():
            with self.state.lock:
                if self.state.invitation is invitation:
                    self.state.invitation = None
                    path.unlink(missing_ok=True)

        timer = threading.Timer(120, expire)
        timer.daemon = True
        timer.start()
        return path


class StudioHandler(BaseHTTPRequestHandler):
    server: StudioServer
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        # Paths and headers must never be copied to agent logs.
        pass

    def reply(self, code, body=None, *, close=False):
        raw = b"" if body is None else body if isinstance(body, bytes) else json.dumps(body).encode()
        self.send_response(code)
        self.send_header("Cache-Control", "no-store")
        if self.path == BASE + "/config" and code == 200:
            self.send_header("ETag", f'"{hashlib.sha256(raw).hexdigest()}"')
        if code != 204:
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(raw)))
        if close or self.close_connection:
            self.send_header("Connection", "close")
        self.end_headers()
        if raw:
            self.wfile.write(raw)

    def authenticated(self):
        headers = self.headers.get_all("Authorization", [])
        if len(headers) != 1 or not self.server.state.authorized(headers[0]):
            return False
        self.server.state.last_contact = time.monotonic()
        return True

    def do_GET(self):
        if self.headers.get("Content-Length", "0") != "0" or "Transfer-Encoding" in self.headers:
            return self.reply(400, {"ok": False, "error": "invalid_body"}, close=True)
        state = self.server.state
        with state.lock:
            if not self.authenticated():
                return self.reply(401, {"ok": False, "error": "unauthorized"})
            if self.path == BASE + "/config":
                data = state.config
            elif self.path != BASE + "/status":
                return self.reply(404, {"ok": False, "error": "not_found"})
        if self.path == BASE + "/config":
            return self.reply(200 if data else 204, data)
        snapshot = desktop.status(self.server.catalog, integration=self.server.peer is not None)
        if self.server.profile_sync:
            snapshot["capabilities"].append("profile_sync")
        with state.lock:
            snapshot.update(config_revision=state.revision,
                            config_proposal=state.proposal.copy() if state.proposal else None)
        self.reply(200, {"ok": True, "protocol": 1, "agent_version": studio_version(), "host_id": state.host_id, **snapshot})

    def do_POST(self):
        state = self.server.state
        config = self.path == BASE + "/config"
        if self.path not in (BASE + "/action", BASE + "/pair", BASE + "/config"):
            return self.reply(404, {"ok": False, "error": "not_found"}, close=True)
        try:
            if "Transfer-Encoding" in self.headers or len(self.headers.get_all("Content-Length", [])) != 1:
                raise ValueError
            length = int(self.headers["Content-Length"])
            if not 0 < length <= (profiles.MAX_BYTES + 1024 if config else 32768):
                raise ValueError
            raw_body = self.rfile.read(length)
            if len(raw_body) != length:
                raise ValueError
            if config and not self.authenticated():
                return self.reply(401, {"ok": False, "error": "unauthorized"})
            data = json.loads(raw_body.decode("utf-8"), object_pairs_hook=profiles.unique)
            if not isinstance(data, dict):
                raise ValueError
        except (ValueError, RecursionError):
            return self.reply(400, {"ok": False, "error": "invalid_body"}, close=True)
        if self.path == BASE + "/pair":
            token = state.pair(data)
            if token is None:
                return self.reply(403, {"ok": False, "error": "invalid_invite"})
            if self.server.peer:
                (self.server.folder / "invite.uri").unlink(missing_ok=True)
            return self.reply(200, {"ok": True, "token": token, "host_id": state.host_id})
        if config:
            if not self.server.profile_sync:
                return self.reply(403, {"ok": False, "error": "not_allowed"})
            try:
                if data.keys() != {"profile", "base_revision"}:
                    raise ValueError
                raw = profiles.encode(data["profile"])
            except (ValueError, RecursionError):
                return self.reply(400, {"ok": False, "error": "invalid_profile"})
        with state.lock:
            if not self.authenticated():
                return self.reply(401, {"ok": False, "error": "unauthorized"})
            if config:
                result = state.propose(data["base_revision"], raw)
            else:
                result = state.perform("phone", data.get("id"), data.get("action"), self.server.dispatch)
        self.reply(*result)


def console(host: StudioServer) -> None:
    from pairing_console_qr import print_pairing_qr_to_stdout

    state = host.state
    print(f"Studio HTTPS {host.server_address} | Host SHA-256: {state.host_id}")
    print("pair | forget | share | review | withdraw | quit")
    if host.peer:
        print("Test peer only: invite-file creates a private invitation for 120 seconds.")
    while True:
        try:
            cmd = input("Studio> ").strip()
            if cmd == "quit":
                return
            if cmd == "invite-file" and host.peer:
                print("Private URI file:", host.test_invitation())
            elif cmd == "pair":
                if host.peer:
                    (host.folder / "invite.uri").unlink(missing_ok=True)
                uri = state.invite(*host.server_address)
                if not print_pairing_qr_to_stdout(uri):
                    state.invitation = None
                    raise ValueError("QR unavailable")
            elif cmd == "forget" and input("Revoke the phone? Type REVOKE: ") == "REVOKE":
                state.forget()
            elif cmd == "withdraw":
                state.publish(None)
            elif cmd == "review":
                with state.lock:
                    if not state.pending:
                        print("No proposal pending.")
                        continue
                    name = json.loads(state.pending)["name"]
                    revision = state.proposal["revision"]
                print("Incoming profile:", ascii(name), revision)
                decision = input("Save and share this snapshot? ACCEPT / REJECT / cancel: ")
                if decision in ("ACCEPT", "REJECT"):
                    state.review(revision, decision == "ACCEPT")
            elif cmd == "share":
                if not state.paired():
                    raise ValueError("Pair a phone first")
                profile = profiles.load(host.folder / "draft.deckbridge")
                raw = profiles.encode(profile)
                print("Draft:", ascii(profile["name"]), "SHA-256:", hashlib.sha256(raw).hexdigest())
                print("Review draft.deckbridge before sharing. It may contain text actions.")
                if input("Allow the paired phone to download this snapshot? Type SHARE: ") == "SHARE":
                    host.share(raw)
            else:
                print("No change.")
        except (OSError, ValueError, RecursionError) as exc:
            print("Studio command unavailable:", type(exc).__name__)
        except (EOFError, KeyboardInterrupt):
            return


def check_tailnet(address: str, peer: str) -> None:
    output = subprocess.run(["tailscale", "status", "--json"], check=True, capture_output=True, timeout=5)
    status = json.loads(output.stdout)
    if status.get("BackendState") != "Running" or address not in status["Self"]["TailscaleIPs"]:
        raise ValueError("The selected IP is not on this device's active tailnet")
    if not any(peer in device.get("TailscaleIPs", []) and device.get("OS", "").lower() == "android"
               and device.get("Online") for device in (status.get("Peer") or {}).values()):
        raise ValueError("The requested Android peer is not online in this tailnet")


def serve(address, folder, peer, window, owner=None, *, test_sync=False):
    with StudioServer((address, 8768), folder, peer=peer, test_sync=test_sync) as host:
        worker = threading.Thread(target=host.serve_forever, daemon=True)
        worker.start()
        try:
            if window:
                from studio_window import show
                show(host, owner)
            else:
                console(host)
        finally:
            host.shutdown()
            worker.join()
            desktop.stop_telemetry()


def main(argv=None, *, window=False):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", required=True, help="Explicit local IPv4 address")
    parser.add_argument("--test-peer", help="Temporary echo-only host restricted to this Tailscale IPv4")
    parser.add_argument("--test-sync", action="store_true", help="Allow profile proposals during an isolated peer test")
    parser.add_argument("--window", action="store_true", help="Use the local QR and sharing window")
    args = parser.parse_args(argv)
    if args.test_sync and not args.test_peer:
        parser.error("--test-sync requires --test-peer")
    if args.test_peer is not None:
        check_tailnet(args.host, args.test_peer)
        with tempfile.TemporaryDirectory(prefix="deckbridge-studio-") as tmp:
            restrict_test_folder(Path(tmp))
            serve(args.host, Path(tmp), args.test_peer, window or args.window, test_sync=args.test_sync)
    else:
        serve(args.host, state_dir(), None, window or args.window)


if __name__ == "__main__":
    main()
