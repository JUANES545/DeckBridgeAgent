"""Local Studio identity, one-time invitations and durable action receipts."""
from __future__ import annotations

import hashlib
import hmac
import ipaddress
import json
import logging
import os
import secrets
import sqlite3
import ssl
import threading
import time
import uuid
from contextlib import closing
from datetime import datetime, timedelta, timezone
from pathlib import Path
from urllib.parse import urlencode

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec

import studio_profiles


def state_dir() -> Path:
    return Path(os.environ.get("DECKBRIDGE_STATE_DIR", Path.home() / ".deckbridge")).expanduser() / "studio"


def identity(folder: Path, address: str) -> tuple[ssl.SSLContext, str]:
    folder.mkdir(mode=0o700, parents=True, exist_ok=True)
    path = folder / "identity.pem"
    if not path.exists():
        key = ec.generate_private_key(ec.SECP256R1())
        name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "DeckBridge Studio")])
        now = datetime.now(timezone.utc)
        cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name)
                .public_key(key.public_key()).serial_number(x509.random_serial_number())
                .not_valid_before(now - timedelta(minutes=5)).not_valid_after(now + timedelta(days=3650))
                .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ipaddress.ip_address(address))]), False)
                .sign(key, hashes.SHA256()))
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, "O_BINARY", 0)
        with os.fdopen(os.open(path, flags, 0o600), "wb") as f:
            f.write(cert.public_bytes(serialization.Encoding.PEM))
            f.write(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                      serialization.NoEncryption()))
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.minimum_version = ssl.TLSVersion.TLSv1_2
    context.load_cert_chain(path)
    cert = x509.load_pem_x509_certificate(path.read_bytes())
    addresses = cert.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
    saved = addresses.get_values_for_type(x509.IPAddress)
    if ipaddress.ip_address(address) not in saved:
        raise ValueError(f"La identidad de Studio corresponde a {saved[0] if saved else 'otra IP'}. "
                         "Usa la dirección original o un directorio de estado distinto.")
    return context, cert.fingerprint(hashes.SHA256()).hex()


def digest(value: str) -> bytes:
    return hashlib.sha256(value.encode("utf-8")).digest()


class StudioState:
    def __init__(self, folder: Path, host_id: str):
        folder.mkdir(mode=0o700, parents=True, exist_ok=True)
        self.host_id = host_id
        self.database = folder / "studio.sqlite3"
        self.lock = threading.RLock()
        self.invitation = None
        self.config: bytes | None = None
        self.proposal: dict | None = None
        self.pending: bytes | None = None
        self.revision: str | None = None
        self.last_contact = None
        with closing(sqlite3.connect(self.database)) as db:
            db.executescript("""
                CREATE TABLE IF NOT EXISTS phone (host TEXT PRIMARY KEY, verifier BLOB NOT NULL);
                CREATE TABLE IF NOT EXISTS receipts (
                    source TEXT, id TEXT, request BLOB NOT NULL, status INTEGER, error TEXT,
                    PRIMARY KEY (source, id));
            """)

    def paired(self) -> bool:
        with closing(sqlite3.connect(self.database)) as db:
            return db.execute("SELECT 1 FROM phone WHERE host=?", (self.host_id,)).fetchone() is not None

    def invite(self, address: str, port: int) -> str:
        with self.lock:
            if self.paired():
                raise ValueError("Forget the current phone before pairing a new one.")
            secret = secrets.token_urlsafe(32)
            self.invitation = (digest(secret), time.monotonic() + 120)
            return "deckbridge://studio?" + urlencode({
                "v": 1, "h": address, "p": port, "fp": self.host_id, "invite": secret,
            })

    def pair(self, data: dict) -> str | None:
        with self.lock:
            if not self.invitation or time.monotonic() >= self.invitation[1]:
                return None
            if not all(isinstance(data.get(k), str) and 0 < len(data[k].strip()) <= 256
                       for k in ("invite", "mobile_device_id", "mobile_display_name")):
                return None
            if not hmac.compare_digest(digest(data["invite"]), self.invitation[0]):
                return None
            self.invitation = None
            token = secrets.token_urlsafe(32)
            with closing(sqlite3.connect(self.database)) as db, db:
                inserted = db.execute("INSERT OR IGNORE INTO phone VALUES (?,?)",
                                      (self.host_id, digest(token))).rowcount
            return token if inserted else None

    def forget(self) -> None:
        with self.lock, closing(sqlite3.connect(self.database)) as db, db:
            db.execute("DELETE FROM phone WHERE host=?", (self.host_id,))
            self.invitation = self.config = self.revision = None
            self.pending = self.proposal = self.last_contact = None

    def publish(self, raw: bytes | None):
        with self.lock:
            if raw is not None and not self.paired():
                raise ValueError("Pair a phone first")
            if self.pending is not None:
                self.proposal["status"] = "conflict"
                self.pending = None
            self.config = raw
            self.revision = hashlib.sha256(raw).hexdigest() if raw is not None else None

    def propose(self, base, raw: bytes) -> tuple[int, dict]:
        with self.lock:
            if base != self.revision:
                return 409, {"ok": False, "error": "revision_conflict"}
            if self.pending is not None and raw != self.pending:
                return 409, {"ok": False, "error": "pending_review"}
            revision = hashlib.sha256(raw).hexdigest()
            self.proposal = {"revision": revision, "status": "pending"}
            self.pending = raw
            return 202, {"ok": True, "pending": True, "revision": revision}

    def review(self, revision: str, accept: bool):
        with self.lock:
            if self.pending is None or self.proposal["revision"] != revision or not self.paired():
                raise ValueError("Proposal has changed")
            if accept:
                path = self.database.parent / f"received-{revision}.deckbridge"
                if not path.exists():
                    studio_profiles.write(path, self.pending)
                elif path.read_bytes() != self.pending:
                    raise ValueError("Received file already exists with different contents")
                self.config, self.revision = self.pending, revision
            self.pending = None
            self.proposal["status"] = "accepted" if accept else "rejected"

    def authorized(self, header: str) -> bool:
        if not header.startswith("Bearer "):
            return False
        with closing(sqlite3.connect(self.database)) as db:
            row = db.execute("SELECT verifier FROM phone WHERE host=?", (self.host_id,)).fetchone()
        return row is not None and hmac.compare_digest(row[0], digest(header[7:]))

    def perform(self, source: str, request_id: str, action: dict, dispatch) -> tuple[int, dict]:
        if not isinstance(request_id, str) or len(request_id) != 36 or not isinstance(action, dict):
            return 400, {"ok": False, "error": "invalid_request"}
        try:
            key = str(uuid.UUID(request_id))
        except ValueError:
            return 400, {"ok": False, "error": "invalid_id"}
        fingerprint = digest(json.dumps(action, sort_keys=True, separators=(",", ":")))
        with self.lock, closing(sqlite3.connect(self.database)) as db:
            # Commit before dispatch: after a crash, never repeat an uncertain action.
            with db:
                inserted = db.execute("INSERT OR IGNORE INTO receipts VALUES (?,?,?,NULL,NULL)",
                                      (source, key, fingerprint)).rowcount
            if not inserted:
                previous, status, error = db.execute(
                    "SELECT request,status,error FROM receipts WHERE source=? AND id=?", (source, key)
                ).fetchone()
                if previous != fingerprint:
                    status, error = 409, "id_conflict"
                elif status is None:
                    status, error = 409, "outcome_unknown"
            else:
                try:
                    dispatch(action)
                    status, error = 200, None
                except ValueError:
                    status, error = 400, "invalid_action"
                except PermissionError:
                    status, error = 403, "not_allowed"
                except Exception as exc:
                    logging.error("Studio action failed (%s)", type(exc).__name__)
                    status, error = 500, "execution_failed"
                with db:
                    db.execute("UPDATE receipts SET status=?,error=? WHERE source=? AND id=?",
                               (status, error, source, key))
        result = {"id": request_id, "ok": status == 200}
        if error:
            result["error"] = error
        return status, result
