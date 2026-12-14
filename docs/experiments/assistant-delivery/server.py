#!/usr/bin/env python3
"""Minimal loopback MCP server with one read tool and MCP Events (W2, coo:1513.6tb5).

Streamable HTTP, JSON responses only (no SSE stream), stateless. Listens on
127.0.0.1 only; Secure MCP Tunnel's tunnel-client forwards ChatGPT's JSON-RPC to it.

    python3 server.py [--port 8787]

Methods: initialize, ping, tools/list, tools/call, events/list, events/subscribe,
events/unsubscribe. Every request is logged to $W2_STATE_DIR/runs.jsonl with the
signing secret removed and callback URLs reduced to their host.
"""

from __future__ import annotations

import argparse
import json
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

import common as c

SUPPORTED_VERSIONS = ["2025-11-25", "2025-06-18", "2025-03-26"]
PRINCIPAL = "anonymous"  # the plugin is added with "No authentication"
_verified: dict[tuple[str, str], float] = {}


class RpcError(Exception):
    def __init__(self, code: int, message: str, data=None):
        super().__init__(message)
        self.code, self.message, self.data = code, message, data


def scrub(params):
    """Copy of request params that is safe to log."""
    if not isinstance(params, dict):
        return params
    out = json.loads(json.dumps(params))
    d = out.get("delivery")
    if isinstance(d, dict):
        if "secret" in d:
            d["secret"] = "<redacted whsec_>"
        if isinstance(d.get("url"), str):
            p = urlsplit(d["url"])
            d["url"] = f"{p.scheme}://{p.hostname}/<path redacted>"
    return out


def handle_initialize(params):
    asked = (params or {}).get("protocolVersion")
    return {
        "protocolVersion": asked if asked in SUPPORTED_VERSIONS else SUPPORTED_VERSIONS[1],
        "capabilities": {"tools": {"listChanged": False}, "events": {}},
        "serverInfo": {"name": c.SERVER_NAME, "version": c.SERVER_VERSION},
        "instructions": c.SERVER_INSTRUCTIONS,
    }


def handle_tools_call(params):
    if (params or {}).get("name") != c.TOOL_NAME:
        raise RpcError(-32602, "unknown tool")
    snap = c.incident_snapshot()
    c.append_log({"kind": "tool_call", "tool": c.TOOL_NAME})
    return {
        "content": [{"type": "text", "text": json.dumps(snap)}],
        "structuredContent": snap,
        "isError": False,
    }


def check_args(params):
    if params.get("name") != c.EVENT_NAME:
        raise RpcError(-32602, "unknown event", {"name": params.get("name")})
    args = params.get("arguments") or {}
    if not isinstance(args, dict) or set(args) - {"session_ref"}:
        raise RpcError(-32602, "invalid arguments")
    if "session_ref" in args and not isinstance(args["session_ref"], str):
        raise RpcError(-32602, "session_ref must be a string")
    return args


def handle_subscribe(params):
    params = params or {}
    args = check_args(params)
    delivery = params.get("delivery") or {}
    if delivery.get("mode") != "webhook":
        raise RpcError(-32602, "only webhook delivery is supported")
    url, secret = delivery.get("url"), delivery.get("secret")
    try:
        c.decode_secret(secret)
        c.validate_callback_url(url)
    except (ValueError, TypeError, c.CallbackError) as e:
        raise RpcError(-32602, "invalid delivery", {"reason": str(e).split(":")[0]}) from e

    ttl = params.get("ttlMs", c.SUBSCRIPTION_TTL_MS)
    ttl = c.SUBSCRIPTION_TTL_MS if ttl is None else max(60_000, min(int(ttl), c.SUBSCRIPTION_TTL_MS))
    sid = c.subscription_id(PRINCIPAL, url, c.EVENT_NAME, args)
    sub = {
        "id": sid,
        "principal": PRINCIPAL,
        "name": c.EVENT_NAME,
        "arguments": args,
        "url": url,
        "secret": secret,
        "expiresAt": time.time() + ttl / 1000,
    }

    key = (PRINCIPAL, url)
    if time.time() - _verified.get(key, 0) > c.VERIFY_CACHE_SECONDS:
        try:
            c.verify_callback(sub)
        except c.CallbackError as e:
            raise RpcError(-32015, "CallbackEndpointError", {"reason": e.reason}) from e
        _verified[key] = time.time()

    subs = c.load_subscriptions()
    existed = sid in subs
    subs[sid] = sub
    c.save_subscriptions(subs)
    refresh = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(sub["expiresAt"]))
    c.append_log({"kind": "subscribed", "subscription": sid, "refresh": existed, "refreshBefore": refresh})
    return {"id": sid, "refreshBefore": refresh, "cursor": None, "truncated": False}


def handle_unsubscribe(params):
    params = params or {}
    args = check_args(params)
    url = (params.get("delivery") or {}).get("url")
    sid = c.subscription_id(PRINCIPAL, url or "", c.EVENT_NAME, args)
    subs = c.load_subscriptions()
    removed = subs.pop(sid, None) is not None
    c.save_subscriptions(subs)
    c.append_log({"kind": "unsubscribed", "subscription": sid, "existed": removed})
    return {}


METHODS = {
    "initialize": handle_initialize,
    "ping": lambda p: {},
    "tools/list": lambda p: {"tools": [c.TOOL_DEFINITION]},
    "tools/call": handle_tools_call,
    "events/list": lambda p: {"events": [c.EVENT_DEFINITION]},
    "events/subscribe": handle_subscribe,
    "events/unsubscribe": handle_unsubscribe,
}


def dispatch(msg: dict):
    method, mid, params = msg.get("method"), msg.get("id"), msg.get("params")
    c.append_log({"kind": "rpc", "method": method, "params": scrub(params), "notification": "id" not in msg})
    if "id" not in msg:
        return None  # notification, e.g. notifications/initialized
    try:
        if method not in METHODS:
            raise RpcError(-32601, "method not found")
        return {"jsonrpc": "2.0", "id": mid, "result": METHODS[method](params)}
    except RpcError as e:
        err = {"code": e.code, "message": e.message}
        if e.data is not None:
            err["data"] = e.data
        c.append_log({"kind": "rpc_error", "method": method, "error": err})
        return {"jsonrpc": "2.0", "id": mid, "error": err}


class Handler(BaseHTTPRequestHandler):
    server_version = "latch-w2/0.1"

    def log_message(self, fmt, *args):  # keep stdout quiet; runs.jsonl has the record
        pass

    def _send(self, status: int, body: bytes | None = None):
        self.send_response(status)
        if body is not None:
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
        else:
            self.send_header("Content-Length", "0")
        self.end_headers()
        if body:
            self.wfile.write(body)

    def do_GET(self):
        # GET /mcp: no server-initiated SSE stream. Anything else, including OAuth
        # discovery under /.well-known/, is 404: this server has no authentication.
        path = urlsplit(self.path).path
        c.append_log({"kind": "http_get", "path": path})
        if path == "/mcp":
            return self._send(405)
        self._send(404, json.dumps({"error": "not_found"}).encode())

    def do_DELETE(self):
        self._send(405)

    def do_POST(self):
        if urlsplit(self.path).path != "/mcp":
            return self._send(404)
        # Header names only, so W13 learns what the tunnel forwards.
        c.append_log({"kind": "http", "headerNames": sorted(h.lower() for h in self.headers.keys())})
        try:
            raw = self.rfile.read(int(self.headers.get("Content-Length", "0")))
            msg = json.loads(raw)
        except ValueError:
            return self._send(400, json.dumps({"jsonrpc": "2.0", "id": None,
                                               "error": {"code": -32700, "message": "parse error"}}).encode())
        if isinstance(msg, list):
            out = [r for r in (dispatch(m) for m in msg) if r is not None]
            return self._send(200, json.dumps(out).encode()) if out else self._send(202)
        res = dispatch(msg)
        return self._send(202) if res is None else self._send(200, json.dumps(res).encode())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=8787)
    a = ap.parse_args()
    srv = ThreadingHTTPServer(("127.0.0.1", a.port), Handler)
    c.append_log({"kind": "server_start", "port": a.port})
    print(f"listening on http://127.0.0.1:{a.port}/mcp  state={c.STATE_DIR}", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
