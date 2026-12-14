# W2 results — proactive delivery to Dot (OpenAI dots)

**Date:** 2026-12-14 (times UTC; the owner is in Berlin, UTC+1). **Objective:** coo:1513.6tb5.
**Harness:** this directory ([README](README.md)). **Assistant:** the owner's own dot,
reached through a custom MCP plugin on OpenAI Secure MCP Tunnel (`tunnel-client` v0.0.23),
loopback server on the owner's Mac. Every event was the synthetic incident
`inc_synthetic_0001` / `ses_synthetic` with `synthetic: true`; the owner approved each
live send in the conversation before it was made. Human-observed times are the owner's
reports ("within a few seconds" is recorded as < ~5 s); transport times are measured.

**Verdict for W13: build the Dot adapter (MCP Events through Secure MCP Tunnel).** All
four stages were confirmed in three of three runs, including with `tunnel-client`
stopped. Use the read tool plus a dot scheduled check as the documented fallback
(labelled "scheduled check", ~5 min floor). Email works but Latch cannot send it as the
user without mail access, so it is not a Latch fallback.

## 1. Results by route

Stage legend: **confirmed** · **failed** · **not tested**. Median latency is from the
send (or state change) to the observation.

| Route | 1 Transport accepted | 2 In intended chat | 3 Turn without prompt | 4 Locked-phone notification | 5 Recovery | 6 Offline | Median latency |
|---|---|---|---|---|---|---|---|
| **Push — MCP Events via Secure MCP Tunnel** (runs 1–3) | confirmed 9/9 (HTTP 200, empty body) | confirmed 3/3 | confirmed 3/3 | confirmed 3/3 for `opened` | confirmed 3/3 (`resolved` cleared it; duplicate `eventId` produced nothing) | tunnel down: confirmed (run 2); phone offline: confirmed, delivered on reconnect (run 3); Mac asleep: not tested; dot idle: confirmed (every run started from an idle dot) | transport 666 ms (421–1,069 ms, n=9); chat, turn and phone < ~5 s |
| **Email** to the dot's address, sent by the owner from their ChatGPT address | confirmed (owner's mail client) | confirmed (reply in the dot's ChatGPT chat, not by email) | confirmed | not tested (ChatGPT focused on the Mac) | not tested | not tested | ~30 s send → reply (n=1) |
| **Scheduled check** — dot recurring task calls `get_attention_incident` | confirmed: 4/4 scheduled `tools/call` through the tunnel (18:03:56.9, 18:09:11.5, 18:15:12.4, 18:19:11.1 — 0 to 76 s after each 5-minute slot) | confirmed | confirmed (messaged only for the check that found the incident open; the resolved checks before and after stayed silent) | confirmed | confirmed for one open→resolved cycle | not tested (with the tunnel down the tool call would fail) | ~5 min state change → notification (n=1), bounded by the interval |

### Per-run detail, push route

| Run | Conditions | `opened` (eventId, send, HTTP, ms) | Visible / turn / phone | `resolved` (send, HTTP, ms) | `resolved` phone | Duplicate `opened` (same eventId) |
|---|---|---|---|---|---|---|
| 1 | tunnel up, phone locked | `evt_synthetic_1`, 16:59:52.778, 200, 740 | < ~5 s / < ~5 s / < ~5 s | 17:02:25.978, 200, 565 | notified, < ~5 s | 17:04:18.104, 200, 540 — nothing shown, no notification |
| 2 | **`tunnel-client` stopped** (process gone, `/readyz` down) | `evt_synthetic_3`, 17:45:18.266, 200, 622 | < ~5 s / < ~5 s / < ~5 s (phone and computer) | 17:46:57.920, 200, 708 | not tested: the dot's chat was focused on the Mac | 17:48:49.225, 200, 1,069 — nothing |
| 3 | tunnel up; **phone in airplane mode** for `opened`, then locked and online | `evt_synthetic_5`, 17:50:44.969, 200, 666 | reply posted in the cloud; notification delivered right after the phone reconnected (~60 s), stamped with the original time | 17:53:44.914, 200, 726 | notified, within seconds | 17:56:20.569, 200, 421 — nothing |

Dot's replies (verbatim): `opened` run 1 — a "needs you" message; runs 2 and 3 — "Latch
test: ses_synthetic is waiting for input again. In the test scenario, open the session
and answer the pending prompt. No real session needs action." `resolved` — "Latch test:
The pending prompt in ses_synthetic is resolved. No action needed." Email — "Latch test:
Your email reports that ses_synthetic is waiting for input (inc_synthetic_0001)…".
Scheduled check — "Latch test poll: ses_synthetic is open and waiting for input…".
The dot never called the read tool when handling a pushed event or the email.

## 2. What this establishes, and limits met

- **Subscription over the tunnel works.** ChatGPT sent `events/list` at plugin creation
  and `events/subscribe` (no filter arguments, no `ttlMs`) through the tunnel when the
  owner asked the dot to subscribe; callback verification to
  `https://connectors.api.openai.com/…` returned 200 with the challenge echoed.
- **Deliveries do not use the tunnel.** The callback is a public OpenAI HTTPS URL that
  the Mac POSTs to directly; the tunnel only carries ChatGPT → server JSON-RPC
  (discovery, subscribe/refresh/unsubscribe, tool calls). With `tunnel-client` stopped,
  events still arrived and produced replies and notifications (run 2).
- **Duplicates are dropped by `eventId`, not by content.** Each run's `opened` had the
  same content with a new `eventId` and was announced ("waiting for input again"); each
  byte-identical resend with the same `eventId` produced nothing. Whether OpenAI or the
  dot drops it is not observable; W13 must keep `eventId` stable across retries and new
  per lifecycle change.
- **Notifications depend on focus, not on event type.** `resolved` notified in runs 1
  and 3. The two misses (run 2 `resolved`, email) happened while the dot's chat was open
  on the Mac. Latch can only ever confirm stage 1; stages 2–4 are the assistant's.
- **Offline phone:** the dot acts in the cloud; the push is delivered when the phone
  reconnects. **Mac asleep: not tested** — the Mac is the sender, so nothing is sent
  while it sleeps, and events whose subscription expires while it sleeps are lost
  (no replay: `cursor: null`).
- **Scheduler floor:** the dot refused a 1-minute schedule: "Five minutes is the
  shortest interval the scheduler allows." Checks fired 0–76 s after their slots (n=4), so worst-case scheduled latency is about 6 minutes.
- **Limits hit:** none. Documented limits that apply: event body ≤ 256 KiB; tunnel 600
  requests/min, 120 s request deadline, 10 MiB envelope, 1,000 pending requests.
- **Not tested:** subscription refresh before `refreshBefore` (24 h granted here),
  unsubscribe from ChatGPT, behaviour after the subscription expires, batching of
  bursts, a public HTTPS endpoint (the matrix asked for it separately; the owner's setup
  uses the tunnel only), Muse (skipped).

## 3. Setup steps and cost (as done by the owner)

1. OpenAI Platform organization (personal works), a tunnel in Platform tunnel settings
   associated with that organization **and** the ChatGPT workspace, and a runtime API
   key whose principal has Tunnels Read + Use. Done by the owner before W2; the tunnel
   appeared in ChatGPT's Tunnel picker first time.
2. Install `tunnel-client` (release zip, verify `SHA256SUMS.txt`; v0.0.23 darwin-arm64
   is not Apple-signed). Run the server, `tunnel-client doctor` (must pass; a no-auth
   server must answer 404 to OAuth discovery GETs), then `tunnel-client run`.
3. chatgpt.com/plugins → Add custom MCP server → Tunnel → No authentication → risk
   warning → Create as a plugin → install (desktop browser; minutes).
4. One instruction to the dot to subscribe and how to respond.

Cost: no charge observed. Dot conversations do not count toward usage limits on Pro and
Business Premium (documented); tunnel use has no documented price; the event deliveries
are plain HTTPS POSTs. The owner's plan tier was not recorded.

## 4. Shapes for W13's fake endpoint

Captured on the wire 2026-12-14; identifiers below are placeholders.

**ChatGPT → server, through the tunnel (JSON-RPC over Streamable HTTP POST `/mcp`).**
Both `tunnel-client` (health check) and ChatGPT first try MCP 2.0 discovery, then fall
back to `initialize` on `-32601`:

```json
{"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":{
  "io.modelcontextprotocol/protocolVersion":"2026-07-28",
  "io.modelcontextprotocol/clientInfo":{"name":"openai-mcp","version":"1.0.0"},
  "io.modelcontextprotocol/clientCapabilities":{"experimental":{"openai/visibility":{"enabled":true}},
    "extensions":{"io.modelcontextprotocol/ui":{"mimeTypes":["text/html;profile=mcp-app"]}}}}}}
{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2025-11-25",
  "clientInfo":{"name":"openai-mcp","version":"1.0.0"},
  "capabilities":{"experimental":{"openai/visibility":{"enabled":true}},
    "extensions":{"io.modelcontextprotocol/ui":{"mimeTypes":["text/html;profile=mcp-app"]}}}}}
```

Then `notifications/initialized` (expect 202, no body), `tools/list` (no params),
`events/list` (`{}`). Server's `initialize` result must include `"events": {}` in
`capabilities`. Subscribe, as received (secret and URL path redacted here only):

```json
{"jsonrpc":"2.0","id":3,"method":"events/subscribe","params":{"name":"attention.event",
  "arguments":{},"cursor":null,
  "delivery":{"mode":"webhook","url":"https://connectors.api.openai.com/<opaque path>",
              "secret":"whsec_<base64, 24-64 bytes>"}}}
→ {"jsonrpc":"2.0","id":3,"result":{"id":"sub_<deterministic>","refreshBefore":"2026-12-15T16:57:02Z",
   "cursor":null,"truncated":false}}
```

The subscribe request carried **no** user identity (no `_meta`, no `x-openai-subject`
header). Tool calls do: headers `x-openai-subject`, `x-openai-session`,
`x-request-id`, `traceparent`, `mcp-protocol-version`, and
`params._meta` with `openai/subject`, `openai/session`, `openai/organization` (opaque
`v1/…` values), `openai/request_id`, `openai/userLocation`, `progressToken`,
`sessionId`, `callId`. A shared (multi-user) server therefore needs OAuth to bind a
subscription to a user; a per-user local server does not.

```json
{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"get_attention_incident","arguments":{},
  "_meta":{"openai/subject":"v1/<opaque>","openai/session":"v1/<opaque>","progressToken":8,"...":"..."}}}
```

**Server → OpenAI callback (direct HTTPS POST, not through the tunnel).** Headers:
`Content-Type: application/json`, `webhook-id`, `webhook-timestamp` (Unix seconds),
`webhook-signature: v1,<base64 HMAC-SHA256 over "{id}.{ts}.{body}" with the decoded whsec key>`,
`X-MCP-Subscription-Id: sub_…`.

Verification (before the subscribe response), `webhook-id: msg_verification_<random>`:

```json
{"type":"verification","challenge":"<single-use random>"}
→ 200 {"challenge":"<same value>"}
```

Event (`webhook-id` = `eventId`); the Latch event sits in `data` — a top-level `type`
is reserved for protocol control messages:

```json
{"eventId":"evt_synthetic_1","name":"attention.event","timestamp":"2026-12-14T16:59:52.778Z",
 "data":{"schema":"latch.attention.event/1","eventId":"evt_synthetic_1","type":"opened",
   "incidentId":"inc_synthetic_0001","sessionRef":"ses_synthetic","revision":1,
   "occurredAt":"2026-12-14T16:59:52.778Z","emittedAt":"2026-12-14T16:59:52.778Z",
   "category":"needs_input","urgency":"action_required","humanAction":true,
   "summary":"waiting_for_answer","cursor":"w2synthetic:1","synthetic":true},
 "cursor":null}
→ 200, empty body (421–1,069 ms)
```

Retry on 5xx/transport errors with the same `eventId` and a fresh signature; do not
retry 410 or 413. The fake endpoint should also return 410 (subscription gone) and 413
(too large) on demand so W13 can test those paths.

## 5. Changes to the feasibility matrix (Dot rows)

See the revised matrix attached to the mission. In short: MCP Events via Secure MCP
Tunnel moves from D to **confirmed** on all four stages; email from D to confirmed for
stages 1–3; recurring task polling moves to confirmed with a 5-minute floor; the §6
payload is wrapped in `data` and uses the committed `latch.attention.event/1` fields.
