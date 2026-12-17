"""Opt-in Studio HTTPS listener. Never starts the legacy server or discovery."""
from __future__ import annotations

import argparse
import hashlib
import ipaddress
import json
import logging
import ssl
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import studio_desktop as desktop
import studio_profiles as profiles
from studio_state import StudioState, identity, state_dir

BASE = "/studio/v1"
TAILNET = ipaddress.ip_network("100.64.0.0/10")


class StudioServer(ThreadingHTTPServer):
    def __init__(self, address, folder: Path, *, peer=None):
        ip = ipaddress.IPv4Address(address[0])
        if not (ip.is_loopback or ip in TAILNET or any(ip in ipaddress.ip_network(block)
                for block in ("10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"))):
            raise ValueError("Use a specific LAN or Tailscale IP")
        if peer is not None and (ip not in TAILNET or ipaddress.IPv4Address(peer) not in TAILNET or peer == address[0]):
            raise ValueError("Integration requires distinct Tailscale addresses")
        self.peer = peer
        self.folder = folder
        self.context, host_id = identity(folder, address[0])
        self.state = StudioState(folder, host_id)
        self.catalog = {} if peer else desktop.policy(folder)
        self.slots = threading.BoundedSemaphore(16)
        super().__init__(address, StudioHandler)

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
        with self.state.lock:
            if not self.state.paired():
                raise ValueError("Pair a phone first")
            self.state.config = raw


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
        return len(headers) == 1 and self.server.state.authorized(headers[0])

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
        self.reply(200, {"ok": True, "protocol": 1, "host_id": state.host_id, **snapshot})

    def do_POST(self):
        state = self.server.state
        if self.path not in (BASE + "/action", BASE + "/pair"):
            return self.reply(404, {"ok": False, "error": "not_found"}, close=True)
        try:
            if "Transfer-Encoding" in self.headers or len(self.headers.get_all("Content-Length", [])) != 1:
                raise ValueError
            length = int(self.headers["Content-Length"])
            if not 0 < length <= 32768:
                raise ValueError
            data = json.loads(self.rfile.read(length).decode("utf-8"))
            if not isinstance(data, dict):
                raise ValueError
        except (ValueError, RecursionError):
            return self.reply(400, {"ok": False, "error": "invalid_body"}, close=True)
        if self.path == BASE + "/pair":
            token = state.pair(data)
            if token is None:
                return self.reply(403, {"ok": False, "error": "invalid_invite"})
            return self.reply(200, {"ok": True, "token": token, "host_id": state.host_id})
        with state.lock:
            if not self.authenticated():
                return self.reply(401, {"ok": False, "error": "unauthorized"})
            result = state.perform("phone", data.get("id"), data.get("action"), self.server.dispatch)
        self.reply(*result)


def console(host: StudioServer) -> None:
    from pairing_console_qr import print_pairing_qr_to_stdout

    state = host.state
    print(f"Studio HTTPS {host.server_address} | Host SHA-256: {state.host_id}")
    print("pair | forget | share | withdraw | quit")
    while True:
        try:
            cmd = input("Studio> ").strip()
            if cmd == "quit":
                return
            if cmd == "pair":
                uri = state.invite(*host.server_address)
                if not print_pairing_qr_to_stdout(uri):
                    state.invitation = None
                    raise ValueError("QR unavailable")
            elif cmd == "forget" and input("Revoke the phone? Type REVOKE: ") == "REVOKE":
                state.forget()
            elif cmd == "withdraw":
                with state.lock:
                    state.config = None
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


def serve(address, folder, peer, window):
    with StudioServer((address, 8768), folder, peer=peer) as host:
        worker = threading.Thread(target=host.serve_forever, daemon=True)
        worker.start()
        try:
            if window:
                from studio_window import show
                show(host)
            else:
                console(host)
        finally:
            host.shutdown()
            worker.join()


def main(argv=None, *, window=False):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", required=True, help="Explicit local IPv4 address")
    parser.add_argument("--test-peer", help="Temporary echo-only host restricted to this Tailscale IPv4")
    parser.add_argument("--window", action="store_true", help="Use the local QR and sharing window")
    args = parser.parse_args(argv)
    if args.test_peer is not None:
        check_tailnet(args.host, args.test_peer)
        with tempfile.TemporaryDirectory(prefix="deckbridge-studio-") as tmp:
            serve(args.host, Path(tmp), args.test_peer, window or args.window)
    else:
        serve(args.host, state_dir(), None, window or args.window)


if __name__ == "__main__":
    main()
