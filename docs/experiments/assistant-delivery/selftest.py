#!/usr/bin/env python3
"""Offline self-test: server + sender against a fake loopback callback. No network.

    python3 selftest.py

Plays ChatGPT's part locally: initialize, tools, events/list, events/subscribe with a
whsec_ secret and a callback that verifies Standard Webhooks signatures, then the
opened / resolved / duplicate sends, then unsubscribe. Uses a temporary state dir.
"""

from __future__ import annotations

import base64
import json
import os
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
STATE = tempfile.mkdtemp(prefix="w2-selftest-")
ENV = {**os.environ, "W2_STATE_DIR": STATE, "W2_SELFTEST_ALLOW_LOOPBACK_HTTP": "1"}
os.environ.update({"W2_STATE_DIR": STATE, "W2_SELFTEST_ALLOW_LOOPBACK_HTTP": "1"})
sys.path.insert(0, str(HERE))
import common as c  # noqa: E402

SECRET = "whsec_" + base64.b64encode(secrets.token_bytes(32)).decode()
received: list[dict] = []
failures: list[str] = []


def check(cond, what):
    print(("ok   " if cond else "FAIL ") + what)
    if not cond:
        failures.append(what)


def independent_signature_ok(headers, body):
    """Recompute the Standard Webhooks v1 signature without common.sign."""
    import hashlib
    import hmac
    key = base64.b64decode(SECRET[len("whsec_"):])
    signed = f"{headers['webhook-id']}.{headers['webhook-timestamp']}.".encode() + body
    want = base64.b64encode(hmac.new(key, signed, hashlib.sha256).digest()).decode()
    return f"v1,{want}" in headers["webhook-signature"].split(" ")


class Callback(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def do_POST(self):
        body = self.rfile.read(int(self.headers["Content-Length"]))
        headers = {k.lower(): v for k, v in self.headers.items()}
        good = c.verify_signature(SECRET, headers, body) and independent_signature_ok(headers, body)
        payload = json.loads(body)
        received.append({"headers": headers, "payload": payload, "signatureOk": good})
        if not good:
            self.send_response(401)
            self.end_headers()
            return
        out = json.dumps({"challenge": payload["challenge"]} if payload.get("type") == "verification" else {}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(out)))
        self.end_headers()
        self.wfile.write(out)


def free_port():
    s = socket.socket()
    s.bind(("127.0.0.1", 0))
    p = s.getsockname()[1]
    s.close()
    return p


def rpc(port, method, params=None, mid=1):
    msg = {"jsonrpc": "2.0", "method": method, **({"id": mid} if mid is not None else {})}
    if params is not None:
        msg["params"] = params
    req = urllib.request.Request(f"http://127.0.0.1:{port}/mcp", json.dumps(msg).encode(),
                                 {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"})
    with urllib.request.urlopen(req) as r:
        raw = r.read()
        return r.status, (json.loads(raw) if raw else None)


def send(kind):
    return subprocess.run([sys.executable, str(HERE / "send.py"), "send", kind, "--live", "--run", "0"],
                          env=ENV, capture_output=True, text=True, check=True).stdout


def main():
    cb = ThreadingHTTPServer(("127.0.0.1", 0), Callback)
    threading.Thread(target=cb.serve_forever, daemon=True).start()
    cb_url = f"http://127.0.0.1:{cb.server_address[1]}/mcp-events/callback_selftest"

    port = free_port()
    srv = subprocess.Popen([sys.executable, str(HERE / "server.py"), "--port", str(port)], env=ENV,
                           stdout=subprocess.DEVNULL)
    try:
        for _ in range(50):
            try:
                rpc(port, "ping")
                break
            except OSError:
                time.sleep(0.1)

        _, r = rpc(port, "initialize", {"protocolVersion": "2025-06-18", "capabilities": {},
                                        "clientInfo": {"name": "selftest", "version": "0"}})
        check(r["result"]["capabilities"].get("events") == {}, "initialize advertises events")
        check(r["result"]["protocolVersion"] == "2025-06-18", "initialize echoes a supported protocol version")
        st, body = rpc(port, "notifications/initialized", mid=None)
        check(st == 202 and body is None, "notification gets 202 with no body")

        _, r = rpc(port, "tools/list")
        tool = r["result"]["tools"][0]
        check(tool["annotations"]["readOnlyHint"] is True, "one read-only tool listed")
        _, r = rpc(port, "tools/call", {"name": c.TOOL_NAME, "arguments": {}})
        check(r["result"]["structuredContent"]["incident"] is None, "read tool reports no incident before any send")

        _, r = rpc(port, "events/list")
        ev = r["result"]["events"][0]
        check(ev["name"] == c.EVENT_NAME and ev["delivery"] == ["webhook"], "events/list returns the event")

        sub_params = {"name": c.EVENT_NAME, "arguments": {},
                      "delivery": {"mode": "webhook", "url": cb_url, "secret": SECRET}, "cursor": None}
        _, r = rpc(port, "events/subscribe", sub_params)
        sid = r["result"]["id"]
        check(sid.startswith("sub_") and r["result"]["cursor"] is None, "subscribe returns an id and null cursor")
        check(len(received) == 1 and received[0]["payload"]["type"] == "verification"
              and received[0]["signatureOk"], "callback verified with a signed challenge")
        check(received[0]["headers"]["x-mcp-subscription-id"] == sid, "verification carries X-MCP-Subscription-Id")

        _, r = rpc(port, "events/subscribe", {**sub_params, "arguments": {}})
        check(r["result"]["id"] == sid and len(received) == 1, "repeat subscribe is idempotent and uses the verification cache")

        bad = json.loads(json.dumps(sub_params))
        bad["delivery"]["secret"] = "whsec_" + base64.b64encode(b"short").decode()
        _, r = rpc(port, "events/subscribe", bad)
        check(r.get("error", {}).get("code") == -32602, "short signing secret rejected")
        bad["delivery"].update(secret=SECRET, url="https://10.0.0.1/cb")
        _, r = rpc(port, "events/subscribe", bad)
        check(r.get("error", {}).get("data", {}).get("reason") == "non_public_address",
              "private callback address rejected")
        _, r = rpc(port, "events/subscribe", {**sub_params, "name": "nope"})
        check("error" in r, "unknown event rejected")

        out = send("opened")
        check("status=200" in out, "opened delivered with 2xx")
        ev1 = received[-1]
        check(ev1["signatureOk"] and ev1["headers"]["webhook-id"] == ev1["payload"]["eventId"],
              "event signed; webhook-id equals eventId")
        d = ev1["payload"]["data"]
        check(set(ev1["payload"]) == {"eventId", "name", "timestamp", "data", "cursor"} and "type" not in ev1["payload"],
              "envelope has eventId/name/timestamp/data/cursor and no top-level type")
        check(d["schema"] == "latch.attention.event/1" and d["synthetic"] is True and d["type"] == "opened",
              "data is a synthetic latch.attention.event/1 opened event")
        _, r = rpc(port, "tools/call", {"name": c.TOOL_NAME, "arguments": {}})
        check(r["result"]["structuredContent"]["incident"]["eventId"] == d["eventId"], "read tool reflects the sent event")

        send("resolved")
        check(received[-1]["payload"]["data"]["type"] == "resolved"
              and received[-1]["payload"]["data"]["revision"] == 2, "resolved delivered as revision 2")
        send("duplicate")
        dup = received[-1]
        check(dup["payload"] == ev1["payload"] and dup["headers"]["webhook-id"] == ev1["headers"]["webhook-id"],
              "duplicate re-sends the same opened body and eventId")
        _, r = rpc(port, "tools/call", {"name": c.TOOL_NAME, "arguments": {}})
        check(r["result"]["structuredContent"]["incident"]["type"] == "resolved", "duplicate does not change read state")

        _, r = rpc(port, "events/unsubscribe", {"name": c.EVENT_NAME, "arguments": {},
                                                "delivery": {"mode": "webhook", "url": cb_url}})
        check(r["result"] == {}, "unsubscribe returns {}")
        dry = subprocess.run([sys.executable, str(HERE / "send.py"), "send", "opened"], env=ENV,
                             capture_output=True, text=True).stdout
        check("0 active subscription" in dry, "no active subscription after unsubscribe")

        log = Path(STATE, "runs.jsonl").read_text()
        check(SECRET not in log and SECRET.removeprefix("whsec_") not in log, "signing secret never written to runs.jsonl")
        check("callback_selftest" not in log, "callback path never written to runs.jsonl")
    finally:
        srv.terminate()
        cb.shutdown()
    print(f"\n{len(failures)} failure(s); state in {STATE}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
