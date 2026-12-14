"""Shared pieces of the W2 Dot delivery experiment (coo:1513.6tb5).

Standard library only. Not product code: this is a probe for OpenAI MCP Events
(https://developers.openai.com/plugins/build/mcp-events) reached through Secure MCP
Tunnel. Secrets (webhook signing secrets, tunnel key) live only in the state
directory or the environment and are never printed.
"""

from __future__ import annotations

import base64
import datetime as _dt
import hashlib
import hmac
import http.client
import ipaddress
import json
import os
import secrets
import socket
import ssl
import tempfile
import threading
from pathlib import Path
from urllib.parse import urlsplit

EVENT_NAME = "attention.event"
TOOL_NAME = "get_attention_incident"
SERVER_NAME = "latch-w2-attention-probe"
SERVER_VERSION = "0.1.0"
SUBSCRIPTION_TTL_MS = 24 * 60 * 60 * 1000  # granted lifetime when ttlMs is omitted
MAX_BODY = 256 * 1024
VERIFY_CACHE_SECONDS = 15 * 60

REPO_ROOT = Path(__file__).resolve().parents[3]
STATE_DIR = Path(os.environ.get("W2_STATE_DIR", REPO_ROOT / ".overlord" / "tmp" / "w2-state"))

# Self-test only: lets callbacks target http://127.0.0.1. Never set for a live run.
ALLOW_LOOPBACK = os.environ.get("W2_SELFTEST_ALLOW_LOOPBACK_HTTP") == "1"

_lock = threading.Lock()


# --------------------------------------------------------------------------- time


def now_iso() -> str:
    return _dt.datetime.now(_dt.UTC).strftime("%Y-%m-%dT%H:%M:%S.%f")[:-3] + "Z"


# -------------------------------------------------------------------------- state


def _path(name: str) -> Path:
    STATE_DIR.mkdir(parents=True, exist_ok=True)
    os.chmod(STATE_DIR, 0o700)
    return STATE_DIR / name


def read_json(name: str, default):
    p = _path(name)
    if not p.exists():
        return default
    return json.loads(p.read_text())


def write_json(name: str, value) -> None:
    p = _path(name)
    fd, tmp = tempfile.mkstemp(dir=p.parent)
    with os.fdopen(fd, "w") as f:
        json.dump(value, f, indent=2, sort_keys=True)
    os.chmod(tmp, 0o600)
    os.replace(tmp, p)


def append_log(record: dict) -> None:
    """Append one record to runs.jsonl. Callers must never pass secrets."""
    record = {"at": now_iso(), **record}
    with _lock, open(_path("runs.jsonl"), "a") as f:
        f.write(json.dumps(record, sort_keys=True) + "\n")


def load_subscriptions() -> dict:
    return read_json("subscriptions.json", {})


def save_subscriptions(subs: dict) -> None:
    write_json("subscriptions.json", subs)


# -------------------------------------------------------------- synthetic incident


def synthetic_event(kind: str, n: int, revision: int, seq: int, event_id: str | None = None) -> dict:
    """A latch.attention.event/1 object for the fixed synthetic incident (matrix §6)."""
    t = now_iso()
    resolved = kind == "resolved"
    return {
        "schema": "latch.attention.event/1",
        "eventId": event_id or f"evt_synthetic_{n}",
        "type": kind,
        "incidentId": "inc_synthetic_0001",
        "sessionRef": "ses_synthetic",
        "revision": revision,
        "occurredAt": t,
        "emittedAt": t,
        "category": "needs_input",
        "urgency": "advisory" if resolved else "action_required",
        "humanAction": not resolved,
        "summary": "waiting_for_answer",
        "cursor": f"w2synthetic:{seq}",
        "synthetic": True,
    }


def incident_snapshot() -> dict:
    """What the read tool returns: the last synthetic event sent, or none."""
    last = read_json("incident.json", None)
    if last is None:
        return {"synthetic": True, "incident": None, "note": "No synthetic incident has been sent yet."}
    return {"synthetic": True, "incident": last}


# ----------------------------------------------------------------- MCP definitions

PAYLOAD_SCHEMA = {
    "type": "object",
    "properties": {
        "schema": {"type": "string", "const": "latch.attention.event/1"},
        "eventId": {"type": "string"},
        "type": {"type": "string", "enum": ["opened", "updated", "acknowledged", "resolved"]},
        "incidentId": {"type": "string"},
        "sessionRef": {"type": "string"},
        "revision": {"type": "integer"},
        "occurredAt": {"type": "string"},
        "emittedAt": {"type": "string"},
        "category": {"type": "string"},
        "urgency": {"type": "string"},
        "humanAction": {"type": "boolean"},
        "summary": {"type": "string"},
        "cursor": {"type": "string"},
        "synthetic": {"type": "boolean"},
    },
    "required": [
        "schema", "eventId", "type", "incidentId", "sessionRef", "revision", "occurredAt",
        "emittedAt", "category", "urgency", "humanAction", "summary", "cursor",
    ],
    "additionalProperties": False,
}

EVENT_DEFINITION = {
    "name": EVENT_NAME,
    "description": (
        "A Latch coding-agent session's attention incident opened, changed or resolved "
        "(for example: the session is waiting for the user's answer). Test server: every "
        "event is synthetic and carries synthetic=true."
    ),
    "delivery": ["webhook"],
    "inputSchema": {
        "type": "object",
        "properties": {
            "session_ref": {
                "type": "string",
                "description": "Only incidents for this Latch session reference (ses_...). Omit for all sessions.",
            }
        },
        "additionalProperties": False,
    },
    "payloadSchema": PAYLOAD_SCHEMA,
}

TOOL_DEFINITION = {
    "name": TOOL_NAME,
    "title": "Get Latch attention incident",
    "description": (
        "Use this to read the current state of the synthetic Latch attention incident "
        "(whether a session is waiting for the user). Read-only; returns synthetic test data."
    ),
    "inputSchema": {"type": "object", "properties": {}, "additionalProperties": False},
    "annotations": {"readOnlyHint": True, "destructiveHint": False, "openWorldHint": False},
}

SERVER_INSTRUCTIONS = (
    "Latch W2 test server. It reports synthetic attention incidents from Latch coding-agent "
    "sessions through the attention.event event and the get_attention_incident read tool. "
    "All data is synthetic test data."
)


# ---------------------------------------------------------- subscription identity


def canonical(obj) -> str:
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def subscription_id(principal: str, url: str, name: str, arguments: dict) -> str:
    h = hashlib.sha256("\x1f".join([principal, url, name, canonical(arguments)]).encode()).hexdigest()
    return "sub_" + h[:32]


def decode_secret(secret: str) -> bytes:
    if not isinstance(secret, str) or not secret.startswith("whsec_"):
        raise ValueError("secret must start with whsec_")
    key = base64.b64decode(secret.removeprefix("whsec_"), validate=True)
    if not 24 <= len(key) <= 64:
        raise ValueError("secret must decode to 24-64 bytes")
    return key


# ------------------------------------------------------------------- signing


def sign(secret: str, msg_id: str, timestamp: int, body: bytes) -> str:
    key = decode_secret(secret)
    mac = hmac.digest(key, f"{msg_id}.{timestamp}.".encode() + body, hashlib.sha256)
    return "v1," + base64.b64encode(mac).decode("ascii")


def verify_signature(secret: str, headers: dict, body: bytes) -> bool:
    """Receiver side, used by the self-test's fake callback."""
    expected = sign(secret, headers["webhook-id"], int(headers["webhook-timestamp"]), body).split(",", 1)[1]
    for part in headers["webhook-signature"].split(" "):
        version, _, sig = part.partition(",")
        if version == "v1" and hmac.compare_digest(sig, expected):
            return True
    return False


# ------------------------------------------------------------------ transport


class CallbackError(Exception):
    def __init__(self, reason: str, detail: str = ""):
        super().__init__(f"{reason}: {detail}")
        self.reason = reason


def _public(ip: str) -> bool:
    a = ipaddress.ip_address(ip)
    if getattr(a, "ipv4_mapped", None):
        a = a.ipv4_mapped
    return a.is_global and not a.is_multicast


def validate_callback_url(url: str):
    parts = urlsplit(url)
    if parts.username or parts.password or parts.fragment or not parts.hostname:
        raise CallbackError("invalid_url", "credentials, fragment or no host")
    if parts.scheme == "https":
        return parts
    if parts.scheme == "http" and ALLOW_LOOPBACK and parts.hostname in ("127.0.0.1", "localhost"):
        return parts
    raise CallbackError("invalid_url", "callback must be https")


def post(url: str, body: bytes, headers: dict, timeout: float = 10.0) -> tuple[int, bytes]:
    """POST to a callback: resolve once, require public addresses, dial the checked IP,
    keep the hostname for TLS, never follow redirects."""
    parts = validate_callback_url(url)
    host, port = parts.hostname, parts.port or (443 if parts.scheme == "https" else 80)
    path = (parts.path or "/") + (f"?{parts.query}" if parts.query else "")
    try:
        infos = socket.getaddrinfo(host, port, type=socket.SOCK_STREAM)
    except OSError as e:
        raise CallbackError("dns_failed", str(e)) from e
    ips = [i[4][0] for i in infos]
    loopback_ok = parts.scheme == "http"  # only reachable when ALLOW_LOOPBACK
    if not ips or not all(loopback_ok or _public(ip) for ip in ips):
        raise CallbackError("non_public_address", host)
    last: Exception | None = None
    for ip in ips:
        try:
            raw = socket.create_connection((ip, port), timeout=timeout)
            if parts.scheme == "https":
                raw = ssl.create_default_context().wrap_socket(raw, server_hostname=host)
            conn = http.client.HTTPConnection(host, port, timeout=timeout)
            conn.sock = raw
            conn.request("POST", path, body=body, headers={**headers, "Host": parts.netloc})
            resp = conn.getresponse()
            data = resp.read(64 * 1024)
            conn.close()
            if 300 <= resp.status < 400:
                raise CallbackError("redirect", str(resp.status))
            return resp.status, data
        except CallbackError:
            raise
        except (OSError, http.client.HTTPException) as e:
            last = e
    if isinstance(last, (TimeoutError, socket.timeout)):
        raise CallbackError("timeout", str(last))
    raise CallbackError("connect_failed", str(last))


def signed_post(sub: dict, msg_id: str, payload: dict) -> tuple[int, bytes, dict]:
    body = json.dumps(payload, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode()
    if len(body) > MAX_BODY:
        raise ValueError("payload exceeds 256 KiB")
    ts = int(_dt.datetime.now(_dt.UTC).timestamp())
    headers = {
        "Content-Type": "application/json",
        "webhook-id": msg_id,
        "webhook-timestamp": str(ts),
        "webhook-signature": sign(sub["secret"], msg_id, ts, body),
        "X-MCP-Subscription-Id": sub["id"],
    }
    status, data = post(sub["url"], body, headers)
    shown = {k: ("<redacted>" if k == "webhook-signature" else v) for k, v in headers.items()}
    return status, data, shown


def verify_callback(sub: dict) -> None:
    """Send the single-use verification challenge and require it echoed back."""
    challenge = secrets.token_urlsafe(24)
    msg_id = "msg_verification_" + secrets.token_hex(8)
    status, data, _ = signed_post(sub, msg_id, {"type": "verification", "challenge": challenge})
    append_log({"kind": "verification", "subscription": sub["id"], "status": status})
    if not 200 <= status < 300:
        raise CallbackError("challenge_failed", f"HTTP {status}")
    try:
        echoed = json.loads(data).get("challenge", "")
    except (ValueError, AttributeError):
        echoed = ""
    if not hmac.compare_digest(str(echoed), challenge):
        raise CallbackError("challenge_failed", "challenge not echoed")
