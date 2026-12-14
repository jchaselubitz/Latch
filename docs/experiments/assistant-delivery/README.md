# Assistant delivery probe (Dot, MCP Events over Secure MCP Tunnel)

Harness used on 2026-12-14 for coo:1513.6tb5 (W2) to send synthetic attention events
to the owner's OpenAI dot. Findings: [`RESULTS.md`](RESULTS.md). Not product code.
Python 3 standard library only.

| File | What it does |
|---|---|
| `server.py` | Loopback-only MCP server (`127.0.0.1:8787/mcp`, Streamable HTTP, JSON responses, stateless). One read tool `get_attention_incident` (`readOnlyHint`), one event `attention.event`, and `events/list`, `events/subscribe`, `events/unsubscribe`. Verifies the callback with a signed single-use challenge before storing a subscription. |
| `send.py` | Sends one signed event (`opened`, `resolved`, or `duplicate` = the last `opened` again with the same `eventId`) to every active subscription. Dry run unless `--live`. `state` changes what the read tool reports without sending anything; `mark` records an observed stage. |
| `common.py` | Event and tool definitions, the synthetic `latch.attention.event/1` payload, Standard Webhooks signing, the callback transport (HTTPS only, public addresses only, resolved once, no redirects). |
| `tunnel.py` | Runs `tunnel-client doctor` or `run` against the server. Reads only `OPEN_AI_ORGANIZATION`, `OPEN_AI_TUNNEL_ID`, `OPEN_AI_TUNNEL_KEY` from the environment or the git-ignored `.env` (parsed, not executed) and redacts their values from everything it prints or logs. |
| `selftest.py` | Offline test of the whole loop against a fake loopback callback: 25 checks, no network. |

State (subscriptions with their signing secrets, the run log, the tunnel log) lives in
`.overlord/tmp/w2-state/` (git-ignored, mode 0700/0600) or `$W2_STATE_DIR`. The run log
`runs.jsonl` never holds a signing secret or a callback path; `selftest.py` checks that.

## Run it

```bash
cd docs/experiments/assistant-delivery
python3 selftest.py                      # offline, expect "0 failure(s)"

# tunnel-client: latest release from https://github.com/openai/tunnel-client/releases/latest,
# checked against SHA256SUMS.txt. v0.0.23 darwin-arm64 is not Apple-signed (Gatekeeper
# rejects it; a curl download has no quarantine flag, so it runs).
export TUNNEL_CLIENT=$PWD/../../../.overlord/tmp/w2-tools/bin/tunnel-client

python3 server.py &                      # terminal 1
python3 tunnel.py doctor                 # expect RESULT ok
python3 tunnel.py run                    # terminal 2, keep running
```

Then, in a desktop browser: chatgpt.com/plugins → **+** → **Add custom MCP server** →
Connection **Tunnel** (pick the tunnel) → authentication **No authentication** → accept
the risk warning → **Create as a plugin** → install. The plugin page shows one event and
one tool. In the dot's conversation: *"Subscribe to the Latch W2 test plugin's
attention.event. When an event arrives, tell me in this chat which session needs me and
whether I should act, and notify me. These are synthetic test events."* The server log
shows `events/subscribe`, a `verification` with status 200, and `subscribed`.

```bash
python3 send.py list                     # the active subscription
python3 send.py send opened              # dry run: prints the exact body
python3 send.py send opened --live       # only with the account owner's yes
python3 send.py send resolved --live
python3 send.py send duplicate --live
python3 send.py mark phone_notified --run 1 --note "..."
```

Only send to an assistant whose owner has said yes to that send. Events are synthetic
(`synthetic: true`, `inc_synthetic_0001`, `ses_synthetic`); never put real session data in.
To stop: tell the dot to stop monitoring (expect `events/unsubscribe`), then remove the
plugin at chatgpt.com/plugins and stop both processes.
