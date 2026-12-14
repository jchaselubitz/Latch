#!/usr/bin/env python3
"""Send one synthetic attention event to every active MCP Events subscription (W2).

    python3 send.py list
    python3 send.py send opened            # dry run: prints the request shape only
    python3 send.py send opened --live     # really POSTs (ask the owner first)
    python3 send.py send resolved --live
    python3 send.py send duplicate --live  # re-sends the last `opened` with the same eventId
    python3 send.py state opened           # change what the read tool reports; sends nothing
    python3 send.py mark visible --run 1 --note "in the dot chat"   # record an observed stage

Records every attempt (status, timestamps, no secrets) in $W2_STATE_DIR/runs.jsonl.
"""

from __future__ import annotations

import argparse
import json
import time

import common as c

STAGES = ["transport", "visible", "turn_started", "phone_notified", "recovery", "offline"]


def active_subs():
    now = time.time()
    return [s for s in c.load_subscriptions().values() if s["expiresAt"] > now and s["name"] == c.EVENT_NAME]


def build(kind: str):
    st = c.read_json("sender.json", {"n": 0, "revision": 0, "seq": 0, "lastOpened": None})
    if kind == "duplicate":
        if not st["lastOpened"]:
            raise SystemExit("no opened event to duplicate yet")
        return st, st["lastOpened"]
    st["n"] += 1
    st["seq"] += 1
    st["revision"] = 1 if kind == "opened" else st["revision"] + 1
    data = c.synthetic_event(kind, st["n"], st["revision"], st["seq"])
    envelope = {"eventId": data["eventId"], "name": c.EVENT_NAME, "timestamp": data["occurredAt"],
                "data": data, "cursor": None}
    if kind == "opened":
        st["lastOpened"] = envelope
    return st, envelope


def deliver(sub, envelope, run):
    for attempt in range(1, 4):
        t0 = time.time()
        try:
            status, body, headers = c.signed_post(sub, envelope["eventId"], envelope)
            err = None
        except c.CallbackError as e:
            status, body, headers, err = None, b"", {}, e.reason
        ms = round((time.time() - t0) * 1000)
        c.append_log({"kind": "delivery", "run": run, "subscription": sub["id"], "eventId": envelope["eventId"],
                      "type": envelope["data"]["type"], "attempt": attempt, "status": status, "error": err,
                      "elapsedMs": ms, "responseBody": body[:500].decode("utf-8", "replace")})
        print(f"  {sub['id']} attempt {attempt}: status={status} error={err} {ms} ms")
        if status is not None and status < 500:  # success, or a 4xx such as 410/413: no retry
            return status
        time.sleep(2 ** attempt)
    return status


def main():
    ap = argparse.ArgumentParser()
    sp = ap.add_subparsers(dest="cmd", required=True)
    sp.add_parser("list")
    s = sp.add_parser("send")
    s.add_argument("kind", choices=["opened", "resolved", "duplicate"])
    s.add_argument("--live", action="store_true", help="actually POST; without it, dry run")
    s.add_argument("--run", type=int, default=0, help="run number (1-3) for the results table")
    stp = sp.add_parser("state", help="set what the read tool reports, without sending any event")
    stp.add_argument("kind", choices=["opened", "resolved"])
    m = sp.add_parser("mark")
    m.add_argument("stage", choices=STAGES)
    m.add_argument("--run", type=int, default=0)
    m.add_argument("--result", choices=["confirmed", "failed", "not_tested"], default="confirmed")
    m.add_argument("--at", help="observed time (ISO); default now")
    m.add_argument("--note", default="")
    a = ap.parse_args()

    if a.cmd == "list":
        for sub in c.load_subscriptions().values():
            host = c.urlsplit(sub["url"]).hostname
            print(json.dumps({"id": sub["id"], "name": sub["name"], "arguments": sub["arguments"],
                              "callbackHost": host, "active": sub["expiresAt"] > time.time(),
                              "expiresAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(sub["expiresAt"]))}))
        return

    if a.cmd == "mark":
        c.append_log({"kind": "observed", "stage": a.stage, "run": a.run, "result": a.result,
                      "observedAt": a.at or c.now_iso(), "note": a.note})
        print("recorded")
        return

    if a.cmd == "state":
        st, envelope = build(a.kind)  # advances the counters like a send, so ids stay unique
        c.write_json("sender.json", st)
        c.write_json("incident.json", envelope["data"])
        c.append_log({"kind": "state_set", "eventId": envelope["eventId"], "type": a.kind, "pushed": False})
        print(f"read tool now reports {a.kind} ({envelope['eventId']}); no event sent")
        return

    st, envelope = build(a.kind)
    print(json.dumps(envelope, indent=2))
    subs = active_subs()
    if not a.live:
        print(f"dry run: {len(subs)} active subscription(s); nothing sent, state unchanged")
        return
    if not subs:
        raise SystemExit("no active subscription: ask the dot to subscribe first")
    c.write_json("sender.json", st)
    c.append_log({"kind": "send_start", "run": a.run, "eventId": envelope["eventId"], "type": envelope["data"]["type"],
                  "duplicate": a.kind == "duplicate"})
    print(f"sent at {c.now_iso()}")
    ok = False
    for sub in subs:
        status = deliver(sub, envelope, a.run)
        ok = ok or (status is not None and 200 <= status < 300)
    if ok and a.kind != "duplicate":
        c.write_json("incident.json", envelope["data"])


if __name__ == "__main__":
    main()
