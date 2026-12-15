# Assistant delivery: telling an AI assistant that a session needs you

**Status (2026-12-14, mission coo:1513, objective W13).** Dot (OpenAI dots) is
the one supported assistant. The adapter is built and tested against local
fakes of the shapes W2 recorded on the wire; it has **not yet been checked
live** against a real dot (that is the owner's step, listed under
[Live check](#live-check-owners-step-w14)). Muse and Grok Bot are **not
supported**.

| Assistant | Route | Status |
| --- | --- | --- |
| **Dot** (OpenAI dots) | MCP Events from the Latch MCP server; ChatGPT reaches the server through OpenAI Secure MCP Tunnel | **Supported.** Implemented and tested with local fakes; live check pending |
| Dot, fallback | Dot scheduled check calling the Latch read tools | Documented below; ~5-minute floor |
| Muse (Meta) | none | **Not supported** |
| Grok Bot (xAI) | none | **Not supported** |

Nothing is shared by default. An assistant sees attention metadata only after
you create a destination for it, give it the observe grant and connect it;
it receives events only after it subscribes. An assistant acknowledging an
incident never approves, answers or resolves anything: only you can answer a
prompt in the terminal.

## How the Dot route works

```text
            ChatGPT (your dot)                         OpenAI connectors
                 │  JSON-RPC: events/list,                    ▲
                 │  events/subscribe, tools/call              │ HTTPS POST, signed
                 ▼                                            │ (Standard Webhooks)
       OpenAI Secure MCP Tunnel                               │
                 │  (outbound connection from your Mac)       │
                 ▼                                            │
   tunnel-client on your Mac ──► http://127.0.0.1:PORT/mcp    │
                                 Latch gateway owner ─────────┘
                                 (loopback only)
```

1. The Latch gateway owner on your Mac serves MCP on a **loopback** port
   (`attention.mcp_http_port`). Latch opens no LAN or internet listener.
2. OpenAI's `tunnel-client`, also on your Mac, connects **out** to OpenAI and
   forwards ChatGPT's JSON-RPC requests to that loopback URL.
3. When you ask your dot to watch Latch, ChatGPT calls `events/subscribe`
   with a callback URL on `connectors.api.openai.com` and a signing secret.
   Latch POSTs a signed single-use challenge to the callback and stores the
   subscription only if the challenge comes back.
4. From then on the owner's durable delivery engine POSTs each matching
   attention event **directly** to the callback over HTTPS (W2 showed
   deliveries do not use the tunnel: with `tunnel-client` stopped, events still
   arrived). Retries keep the same `eventId`; OpenAI drops a repeated
   `eventId`.

What a delivery carries, in `data`, is the `latch.attention.event/1` document
and nothing else: event and incident ids, the opaque session id (`ses_…`),
category, urgency, a summary code, timestamps and a cursor. No session names,
no screen text, no directories, no commands, no free text and no instructions
to the model. Each body is a few hundred bytes (Latch's bound is 16 KiB;
OpenAI's is 256 KiB).

## Setup

### What you supply from OpenAI

You need, in addition to a ChatGPT plan that has dots:

| Value | Where it comes from | Name in your local environment |
| --- | --- | --- |
| An OpenAI **Platform organization** (a personal one works) | platform.openai.com | `OPEN_AI_ORGANIZATION` (its `org-…` id) |
| A **tunnel** in that organization's tunnel settings, associated with the organization **and** with your ChatGPT workspace | Platform → tunnels | `OPEN_AI_TUNNEL_ID` |
| A **runtime API key** whose principal has *Tunnels: Read* and *Use* | Platform → API keys | `OPEN_AI_TUNNEL_KEY` |

These three values identify *your* tunnel client to OpenAI. They are not
Latch credentials: Latch never reads them, stores them or logs them, and they
must never be committed to a repository. Keep them in your shell environment
or a git-ignored `.env` that only `tunnel-client` reads.

### 1. Turn the watchdog on and create the destination

```bash
latch config attention.watchdog on
latch attention destinations add --kind mcp --observe --all-sessions
#   or: --session ses_… (repeatable) to share only some sessions
#   add --manage only if the dot may record "investigating" acknowledgements
latch config attention.mcp_http_port 4620
```

`destinations add` prints the destination id (`dst_…`) and a bearer token
(`lmcp_…`) **once**. Restart the gateway owner (`latch serve`, or let the
background owner restart with your next session) and check that
`~/.latch/watchdog/mcp-http.json` names `http://127.0.0.1:4620/mcp`.

### 2. Authentication through the tunnel

The loopback endpoint requires `Authorization: Bearer lmcp_…` by default. W2
connected ChatGPT to its test server with **No authentication**, and it is not
yet confirmed whether ChatGPT's tunnel connection or `tunnel-client` can send a
static bearer token to the loopback server (open risk, see
[Open questions](#open-questions)). Two configurations exist:

- **Token (preferred).** If your ChatGPT connection or `tunnel-client` can add
  `Authorization: Bearer <token>` to the requests it forwards, use the token
  printed in step 1. Nothing else changes.
- **Token-less tunnel destination (opt-in).** If it cannot:

  ```bash
  latch config attention.mcp_http_tunnel_destination dst_…
  ```

  The owner then admits a request that carries **no** `Authorization` header
  as that one destination. Its grants, session filter, pause and revoke still
  apply; a request that does present a token is still checked; and an
  `events/subscribe` made this way may only name an `https` callback under
  `.openai.com`. The cost: **any process on your Mac, under any user, can then
  call the endpoint as that destination** (read the attention metadata it may
  see, subscribe a callback on an OpenAI host, and acknowledge incidents if it
  has `--manage`). Leave it unset unless you need it, give that destination
  `--observe` only, and remove the setting (`latch config
  attention.mcp_http_tunnel_destination ""`) when you stop using Dot.

Latch answers `404` to OAuth discovery requests, so a client set to "No
authentication" does not try OAuth. It answers the MCP 2.0 `server/discover`
probe with "method not found", which makes ChatGPT and `tunnel-client` fall
back to `initialize` (as W2 observed), even when the probe carries
`MCP-Protocol-Version: 2026-07-28`.

### 3. Run tunnel-client

Download the latest release from
<https://github.com/openai/tunnel-client/releases/latest> and check it against
the release's `SHA256SUMS.txt` (v0.0.23 for darwin-arm64 was not Apple-signed).
With the three values in your environment:

```bash
export CONTROL_PLANE_TUNNEL_ID="$OPEN_AI_TUNNEL_ID"
export CONTROL_PLANE_ORGANIZATION_ID="$OPEN_AI_ORGANIZATION"
tunnel-client doctor --explain \
  --control-plane.api-key env:OPEN_AI_TUNNEL_KEY \
  --mcp.server-url http://127.0.0.1:4620/mcp \
  --health.listen-addr 127.0.0.1:8790
tunnel-client run \
  --control-plane.api-key env:OPEN_AI_TUNNEL_KEY \
  --mcp.server-url http://127.0.0.1:4620/mcp \
  --health.listen-addr 127.0.0.1:8790
```

These are the flags W2 used (`docs/experiments/assistant-delivery/tunnel.py`);
check `tunnel-client --help` for your version. `doctor` must pass before you
continue. Never paste the key on a command line or into a chat.

### 4. Add the plugin in ChatGPT and subscribe

In a desktop browser: chatgpt.com/plugins → **+** → **Add custom MCP server** →
Connection **Tunnel** (pick your tunnel) → the authentication that matches
step 2 → accept the risk warning → **Create as a plugin** → install. The
plugin page should show one event (`attention.event`) and the read tools.

Then tell your dot, in its conversation, something like: *"Subscribe to the
Latch plugin's attention.event. When an event arrives, tell me in this chat
which session needs me and whether I should act, and notify me."* The
instruction belongs to you and your dot; Latch's payload carries none.

`latch attention destinations show dst_…` should now print `subscription:
sub_… active, refresh due before …, callback host connectors.api.openai.com`.
`latch attention destinations test dst_…` sends one synthetic event
(`synthetic: true`) to the subscription.

## Subscription lifetime

- **Granted lifetime.** 24 hours when the subscriber asks for none (W2's
  subscribe carried no `ttlMs`); a shorter `ttlMs` is honoured down to one
  minute.
- **Refresh.** ChatGPT refreshes by calling `events/subscribe` again with the
  same callback, secret and arguments before `refreshBefore`. Latch recognises
  it by the deterministic subscription id, moves the deadline and does not
  send a new challenge. A changed callback or secret is a new subscription and
  is verified first.
- **Lapse.** If `refreshBefore` passes without a refresh, the delivery engine
  marks the subscription `lapsed`, stops sending, and deletes the callback URL
  and secret from disk. `destinations show` reports it as lapsed as soon as the
  deadline passes. The destination's outbox cursor is kept: when the dot
  subscribes again (ask it to), it receives the events it missed, minus the
  ones made stale since (an incident that resolved and that it was never told
  about is dropped entirely; an `opened` for an incident that has since
  resolved is replaced by its `resolved`).
- **Gone.** A callback answering `410 Gone` marks the subscription `gone`; it
  is not retried. A `413` skips that one event; it is not retried either.
- **Unsubscribe.** `events/unsubscribe` ends it; a later subscribe starts at
  the end of the journal (no replay).
- **Your Mac asleep.** Your Mac is the sender. While it sleeps nothing is
  sent, and ChatGPT cannot reach the server to refresh. Events recorded before
  it slept are sent when it wakes if the subscription is still live;
  otherwise they wait for the next subscribe as described under *Lapse*. This
  was not tested in W2 or here.

## Permissions and privacy

- The destination's grants decide everything: `observeIncidents` is required
  for `events/list` to offer the event and for `events/subscribe`;
  `manageIncidents` only adds `acknowledge_attention`.
- The destination's session filter applies to every event; a subscription's
  `session_ref` argument can narrow it, never widen it.
- Pausing a destination stops its delivery at once (an in-flight request is
  abandoned); resuming continues from the cursor. Revoking deletes the token
  digest, the subscription (callback and secret), the outbox and the retry
  state at once and for good.
- Default events for a destination created with `--kind mcp`: every
  category, urgencies `action_required` and `advisory`, and only `opened` and
  `resolved` (filled in at the first subscribe). `updated` and `acknowledged`
  are left out so the dot is not woken for bookkeeping. `--category`,
  `--urgency` and `--event-type` choose the events instead: a list given is
  stored and kept, and only a list left out gets its default at the first
  subscribe. `--url` and `--allow-local-testing` are refused with
  `invalid_request`: an MCP destination has no URL of its own.
- The signing secret is stored only in
  `~/.latch/attention/delivery/<dst>.mcp-events.json` (directory `0700`, file
  `0600`) while the subscription is live; it is never printed, logged or
  returned. Delivery log lines name the destination, event and subscription
  ids only; `destinations show` adds the callback host, never its path.

## Hosting

Each user runs their own Latch MCP server on their own Mac, reached through
their own tunnel. There is no Latch-operated relay (decision D6). A tunnel is
therefore per user and needs that user's own Platform organization and runtime
key. A shared, multi-user server would need OAuth to bind a subscription to a
user (`events/subscribe` carries no user identity); Latch does not offer one.

## Latency, limits and cost (measured in W2)

| | Value |
| --- | --- |
| Transport (POST to OpenAI's callback) | median 666 ms, 421–1,069 ms, n=9 |
| Reply in the dot's chat, turn started, locked-phone notification | each < ~5 s, 3/3 runs |
| Phone offline | delivered when it reconnects, stamped with the original time |
| Tunnel down | no effect on delivery (only on subscribe, refresh and tool calls) |
| Scheduled-check fallback | ~5 minutes (dot scheduler minimum), worst case ~6 minutes |

Limits: Latch sends at most 60 events a minute per destination, coalesces
pending updates, and retries after 1 s, 5 s, 30 s, 2 min, then every 10 min
(`failing` after 20 attempts or 24 hours). OpenAI documents an event body of at
most 256 KiB and, for the tunnel, 600 requests a minute, a 120-second deadline,
a 10 MiB envelope and 1,000 pending requests.

Cost: none observed in W2. Dot conversations do not count toward usage limits
on Pro and Business Premium (OpenAI's documentation); tunnel use has no
documented price; deliveries are plain HTTPS POSTs.

## Checking the stages Latch cannot see

A delivery has four stages. Latch reports them separately
(`latch attention destinations show`):

| Stage | Who can confirm it |
| --- | --- |
| Accepted by transport (the callback answered 2xx) | **Latch** — shown with its time and event id |
| Shown in the intended chat | not observable by Latch: look at the dot's conversation |
| A turn started without a prompt | not observable by Latch: the dot posted on its own |
| You were notified | not observable by Latch: your phone, locked, app in the background, the dot's chat not open on another device (W2 saw notifications suppressed while the chat was focused elsewhere) |

To check them: `latch attention destinations test dst_…`, then confirm each
of the three by hand and note the times. A dot acknowledging or replying never
changes the incident.

## Live check (owner's step, W14)

Not done in this objective: no live message was sent to a real assistant,
tunnel or OpenAI endpoint from the build container. On your Mac:

1. Build this branch; `latch config attention.watchdog on`;
   `latch attention destinations add --kind mcp --observe --all-sessions`;
   `latch config attention.mcp_http_port 4620`; restart the owner.
2. Try the token first: configure ChatGPT / `tunnel-client` to send
   `Authorization: Bearer lmcp_…` if either offers it. Record whether it does.
   If neither does, set `attention.mcp_http_tunnel_destination` to the
   destination id and record that.
3. Run `tunnel-client doctor` (must pass) and `tunnel-client run` as in
   step 3 of Setup.
4. Add the plugin (step 4). Confirm `events/list` shows `attention.event`.
5. Ask the dot to subscribe. `destinations show` must print an active
   subscription with callback host `connectors.api.openai.com`.
6. `latch attention destinations test dst_…`: record stages 1–4 and times.
7. Real incident: start a session that shows the workspace-trust prompt (or
   another needs-input blocker). Record stages 1–4, then answer it and record
   the `resolved` delivery.
8. Restart the gateway owner while an incident is open, then resolve it:
   exactly one `resolved` must arrive.
9. `latch attention destinations pause dst_…`, open a blocker: nothing must
   arrive. Resume: it arrives.
10. Refresh: leave it subscribed for more than 24 hours with the Mac awake;
    `destinations show` must still say active with a later deadline (ChatGPT
    refreshed). If it says lapsed, record when, and ask the dot to subscribe
    again: the still-open incidents must arrive.
11. Mac asleep across the deadline: record what `destinations show` says on
    waking and whether ChatGPT re-subscribes on its own.
12. `latch attention destinations revoke dst_…`: nothing more must arrive, and
    the plugin's tool calls must fail.

## Fallbacks

**Scheduled check (supported, documented).** If push does not work for you,
ask your dot to run a recurring task every 5 minutes (the shortest interval
its scheduler allows) that calls the Latch plugin's `list_attention` tool and
messages you only when an incident is open. This is polling, not push: label
it "scheduled check". Latency is up to ~6 minutes, and it needs the tunnel up,
because tool calls travel through it. It uses the same destination, grants
and filters.

**Email to the dot's address.** A dot answers mail sent to its
`@dotmail.com` address (W2: ~30 s). Latch does not send mail on your behalf
and has no mail sender; this is not a Latch route.

## Not supported

**Muse (Meta).** Not supported (owner decision D7). The feasibility matrix
found no supported way for a third party to start a Muse turn: the Gadget SDK
can send a message from a paired local service, but pairing also lets Muse run
shell commands as the installing account, macOS support is unofficial, and the
SDK terms are for personal, non-commercial use. Custom connectors appear to be
pull-only. To add it, Meta would need a documented inbound event or webhook
for third-party apps (or a gadget mode without shell access, on macOS, under
terms that allow a product to ship it), and a live test of all four stages.
A Muse scheduled task polling the Latch read tools would also need a public
HTTPS MCP endpoint with OAuth, which Latch does not offer.

**Grok Bot (xAI).** Not supported: the owner has no account and nothing was
tested. The documentation snippets describe a per-routine webhook trigger
(a URL plus a bearer key; 200 means a run started), capped at 200 runs an hour
per routine with no retries over the cap. To add it: confirm the primary
documentation, run the four-stage synthetic test, and build an adapter on the
generic signed webhook delivery from W12 (`--kind webhook`), adding the bearer
key as host-private configuration and coalescing to stay under the run cap.

## Open questions

- **Bearer token through the tunnel.** Unresolved. Whether ChatGPT's tunnel
  connection or `tunnel-client` can present `Authorization: Bearer` to the
  loopback server is not known; the token-less tunnel destination is the
  opt-in answer if not. Settled by live-check step 2.
- **Refresh in practice.** W2 never saw a refresh (its subscription was
  granted 24 hours and the runs were shorter). Latch handles a refresh and a
  lapse as described above; whether ChatGPT refreshes on time, and whether it
  re-subscribes on its own after a lapse, is settled by live-check steps
  10–11.
- **Mac asleep.** Not tested (W2 or here).
