# Building a Latch integration

Latch is a persistent-session provider, not an agent lifecycle manager. An
integration chooses a command, working directory, environment, and optional
viewer; Latch creates and owns the PTY session. The integrating product keeps
ownership of its job, workspace, credentials, and domain protocol.

Overlord is the reference shape: it creates a Latch session for an agent, may
open an iTerm viewer, and continues to use `ovld protocol` for mission and
objective lifecycle. It does not proxy terminal bytes, parse Latch's private
state, or import Latch code.

## Separate the worker from the viewer

Session creation and presentation are independent operations:

```text
Integration: resolve command, cwd, environment, and external run id
Latch:       create a persistent PTY session
Viewer:      optionally attach one human terminal surface
```

Creation can succeed when opening a viewer fails or is skipped. A viewer can
also be closed and reopened without changing the worker. The terminal surface
is exclusive: a later `latch attach` or remote terminal connection takes it
from the previous viewer.

Before relying on a feature, inspect the installed binary:

```bash
latch capabilities --json
```

Require the reported protocol version and flags your integration needs rather
than inferring capability from an executable name or local files.

## Create a session from a manifest

Use `latch create --manifest-file - --json` for programmatic creation. The
manifest goes over standard input so secrets do not appear in process arguments
or persisted session metadata. Its current format is version 1:

```json
{
  "format_version": 1,
  "launch": {
    "argv": ["codex", "exec", "Implement the task"],
    "cwd": "/absolute/path/to/worktree",
    "env": {"TASK_ID": "task_123"},
    "inherit_env": true,
    "size": {"cols": 120, "rows": 40},
    "term": "xterm-256color"
  },
  "display": {
    "name": "task-123",
    "title": "Implement the task",
    "command_label": "codex exec",
    "source": {"kind": "example-provider", "external_run_id": "task_123"}
  }
}
```

`launch.argv` must contain a program, `launch.cwd` must be absolute, and both
terminal dimensions must be non-zero. `env` is applied only to the child;
display metadata is sanitized and retained. Treat `command_label` and the
display fields as safe-to-show text, never as a place for a secret.

### Launch a hosted agent

Latch identifies a Claude Code or Codex session from the launch itself. It
records the session's harness marker, which selects its conversation
connector for the session list, the Conversation Hub, and mobile Chat. It
also prepares the agent's conversation observer, such as Claude's hook plugin.
It never looks inside shell text, so `["/bin/zsh", "-lc", "claude"]` is a
plain shell session with no connector.

To start an agent the way a terminal would, with the owner's login-shell
PATH, declare it and let Latch build the shell wrapper:

```json
{
  "format_version": 1,
  "launch": {
    "argv": ["claude", "--model", "opus"],
    "agent": "claude",
    "login_shell": {"path": "/bin/zsh", "prelude": "export TASK_ID=task_123"},
    "cwd": "/absolute/path/to/worktree",
    "size": {"cols": 120, "rows": 40}
  }
}
```

- `agent` is `claude`, `codex`, or `cursor`. `argv[0]` must be the corresponding
  executable, as a bare name or a path; Cursor uses `agent` (also accepts
  `cursor-agent`). Anything else is rejected with `launch.agent`.
- `login_shell.path` must be absolute. After recording the identity and adding
  the observer arguments to `argv`, Latch runs
  `[path, "-ilc", "<prelude>\nexec \"$@\"", "latch", argv...]`. The program and
  its arguments reach the shell as positional parameters, never as text.
  `prelude` is optional launcher-authored shell that runs first. Latch never
  interprets it.
- Require the `agent-launch` entry in `latch capabilities --json`
  `capabilities.extensions` before sending these fields. Older builds ignore
  them and would run the agent argv directly, with no identity.

Latch can host the private app server for a structured interactive Codex
launch. Pass the opening prompt as one argument after the options. Use
`--` before a single-word prompt or one beginning with a dash. The Codex
terminal submits that prompt once. Use `-m`, `-a` and `-s` for model, approval
policy and sandbox mode. The terminal sends these choices when starting the
thread. Server-wide `config/read` can therefore show different defaults.
Inspect the rollout's `turn_context` for the effective choices.

Codex still accepts `developer_instructions` and `model_reasoning_effort`
as legacy overrides. Latch forwards explicit `-c` and `--config` settings to
both processes after checking them with the installed Codex CLI. Unknown
fields, including nested ones, stop the hosted launch with a terminal error.
Use a dedicated flag or `config.toml` for newer settings.
The installed Codex version must qualify before the host holds busy messages.

Unsupported Codex arguments use the existing direct launch path. Check the
`codex.hosting` phase in `latch inspect --json <session>` for the reason.
Latch can fall back if its app server fails before the terminal starts. After
the terminal starts, a server crash ends the hosted session without replaying
the prompt. Shell-only manifests and externally managed Codex sessions retain
their existing launch paths.

### Saved freeform chat resume

Latch registers Claude Code and Codex agent sessions launched by Desktop, the
CLI, Overlord, or a paired device. Existing terminals can recover a saved chat
from an exact native conversation ID and transcript path in their stored
conversation binding. Plain shells have no saved chat.

- The launch observer must capture the exact native ID and transcript path.
  A terminal that reports a second identity or transcript is ambiguous.
  Codex's plain rollout and its same-path `.zst` sibling identify the same
  transcript.
- Resume uses adapter-owned arguments and the original working directory.
  The original path must exist, resolve to itself and be a directory. A
  directory recreated at the same path is valid. A symlink redirecting that
  path, missing history or unknown identity makes resume unavailable.
- The close-and-resume fixture verifies the native ID after the old terminal
  is removed, checks that the Hub restores earlier messages, and observes a
  follow-up response.

A paired client discovers `endpoints.savedChatResume`. With a control grant,
`GET /v2/saved-chats/{chatId}/resume` returns the original target and current
terminal. `canResume` requires a confirmed stopped terminal, recoverable
history and a supported installed harness version. For sessions created by the
gateway, the chat ID is the original create request ID. Other chat IDs are
assigned by the host and available in the catalog.

`POST /v2/saved-chats/{chatId}/resume` accepts a UUID `requestId` for the
operation. Any paired device with a control grant can read status and resume
any saved chat on that host. Use the same operation ID after a lost response.
Latch persists acceptance before launch and refuses a second launch while an
accepted outcome is unresolved. The launch observer verifies the replacement
terminal against the original native ID and transcript. Overlord Compose
checks that identity against its saved target and waits for restored Hub
history before showing the replacement terminal as the same chat.

Latch Desktop and the host CLI discover stopped chats across launchers, even
after registered terminals are removed. Run `latch saved-chats` to find a chat
ID, then `latch resume <chat-id>` to resume it and attach. For automation,
`--json` returns the verified replacement terminal and `--request-id <uuid>`
lets the caller recover the same operation.

A paired client that discovers `endpoints.savedChats` can use
`GET /v2/saved-chats` to list the host's stopped saved chats with a control
grant. The catalog includes display metadata and availability. The status
endpoint exposes the original native ID and working directory to the same
grant. The transcript path is kept on the host. Latch Mobile asks before
restarting a saved chat.

#### Claude Code

Supported on Claude Code 2.1.330 and newer, subject to a blocklist for known
broken versions. Latch compares numeric version components. The launch-scoped
observer supplies the SessionStart native ID and transcript path, and the
adapter invokes `claude --resume <session-id>`.

The live fixture passed with Claude Code 2.1.346 for a phone-created session
and an Overlord launch manifest. It recreated the working directory at the
same path, restarted the gateway, resumed through a second control pairing,
and verified the original conversation and a follow-up through the Hub.

#### Codex CLI

Supported on Codex CLI 0.177.3 and newer, subject to a blocklist for known
broken versions. Latch reopens the exact thread with `codex resume <thread-id>`
using its private app-server observer to bind the new terminal and replay
its Conversation Hub history. On a graceful stop, Latch waits for the private server
to exit and release the thread's writer lock.

Latch checks the original `rollout-*.jsonl` first. If it is missing, Latch
reads the same-path `.jsonl.zst` sibling in memory. It checks up to 8 MiB of
decoded history for the original thread ID and a prior user turn. This check
leaves the archive intact. In live testing, Codex itself restored the
original `.jsonl` and removed the compressed file during resume, before the
follow-up turn. [Codex rollout compression source](https://github.com/openai/codex/blob/rust-v0.177.3/codex-rs/rollout/src/compression.rs)

Live Codex 0.177.3 qualification used plain and compressed history. Both
cases verified the same native thread ID after a gateway restart, restored
earlier Hub messages, and received a follow-up reply through the Hub.

#### Cursor

Unavailable through the paired gateway. Cursor 2026.09.23-86fc751 accepts
`agent --resume=<chat-id>`; Latch observes locally launched Cursor terminals.
The paired gateway has no Cursor launch path or close-and-resume evidence.

#### Antigravity

Unavailable through the paired gateway. Antigravity 1.0.4 exposes
`agy --conversation <conversation-id>` in its CLI help. Latch has no paired
launch path or Conversation Hub observer for this harness.

#### Other harnesses

Pi, OpenCode and Codex app-server have no paired Latch freeform launch
adapter. Their independent integration capabilities do not qualify resume.

Run the installed-harness fixture with Node 22 or newer and an authenticated
agent. It uses an empty scratch checkout and two short model requests.

```sh
cargo build -p latch -p latchd
node scripts/verify-saved-chat-resume.mjs claude target/debug/latch "$OVERLORD_TMPDIR"
node scripts/verify-saved-chat-resume.mjs codex target/debug/latch "$OVERLORD_TMPDIR" mobile plain
node scripts/verify-saved-chat-resume.mjs codex target/debug/latch "$OVERLORD_TMPDIR" mobile compressed
```

Choose `overlord` or `desktop` in the launcher argument to exercise a host
launch manifest. The compressed case requires Node 22.15 or newer with zstd
support. The Codex fixture uses an isolated Codex home and copies file-based
authentication when present. [Node.js zstd API](https://nodejs.org/download/release/latest-jod/docs/api/zlib.html#zlibzstdcompresssyncbuffer-options)

### Create at most once: `--request-id`

A caller that retries after a crash, or after losing the report, can pass an
idempotency key so the retry never starts a second session:

```bash
latch create --manifest-file - --json --request-id 2f1c8a0e-6a1b-4f7e-9d2c-5b8e7a6c4d31 < manifest.json
```

- The id must be a hyphenated UUID; use a new one for each thing you mean to
  start, and the same one for every retry of it.
- Latch durably accepts the id before it launches anything, and the session's
  metadata records it (`source.request_id`) before the process starts. A repeat
  call with the same id and the same launch returns that session and launches
  nothing; the report is the usual one plus `"reused": true`. A call that
  started the session reports `"reused": false`. Without `--request-id` the
  report has no `reused` field and `create` behaves exactly as before.
- The id is bound to the launch: its directory, its program (by name, so an
  agent reinstalled at another path is still the same request) and everything
  else that changes what the program does (its arguments, which include the
  model and prompt, its `env`, `inherit_env`, `agent`, and `login_shell.prelude`).
  Terminal size and display fields do not bind it.
- When the id refuses the launch, nothing is started, the exit status is 65,
  and with `--json` standard output carries
  `{"protocolVersion": 2, "error": {"code": "...", "message": "..."}}`:
  - `request_id_conflict`: the id already names a different launch.
  - `request_id_session_removed`: the id already started a session
    (`error.sessionId`) that has since been removed; it is never started again.
  - `invalid_request_id`: the id is not a hyphenated UUID.
- Any other failure exits 1 (with `create_failed` under `--json`) and started
  nothing; the same id may be retried.
- `source.request_id` cannot be set from the manifest; only the flag sets it.
  Local ids and the phone's request ids are kept apart and never answer each
  other.
- Require the `create-request-id` entry in `latch capabilities --json`
  `capabilities.extensions` before passing the flag. An older build rejects it.

### Cursor chat

Launch Cursor with `latch run -- agent`, or use `"agent": "cursor"` and
`"argv": ["agent"]` in the launch manifest. Latch advertises the `cursor`
conversation connector to chat clients and injects a private native hook plugin
using `--plugin-dir`. This requires a Cursor CLI version with local plugin
support; live two-turn chat verified with `2026.09.23-86fc751`.

The connector reads only the transcript path reported by that session's hooks.
It projects user/assistant messages, observes tool activity and turn completion,
and submits chat messages only when the live Cursor composer is empty. Cursor
permission dialogs stay on the terminal surface. Existing sessions launched
without the observer must be relaunched for transcript-backed chat. User and
workspace Cursor settings are not modified.

References: [Cursor CLI parameters](https://cursor.com/docs/cli/reference/parameters),
[native hooks](https://cursor.com/docs/hooks), and
[plugin format](https://cursor.com/docs/reference/plugins).

A session's identity is fixed when it is created. Sessions started before a
launcher adopted this path keep no harness marker and must be recreated to
open in Chat.

The command returns a stable JSON report and does not attach the caller:

```json
{
  "protocolVersion": 2,
  "session": {
    "id": "ses_…",
    "name": "task-123",
    "state": "running",
    "createdAt": "2026-08-30T12:00:00Z"
  }
}
```

Pass the manifest through stdin from the integration's own process. Do not put
secrets in a temporary manifest unless that file is protected and removed by
the integration.

## Discover, manage, and show the session

Use the JSON interfaces for lifecycle observations:

```bash
latch list --json
latch inspect SESSION --json
latch stop SESSION --json
latch remove SESSION --json
```

To offer an iTerm window on macOS, call:

```bash
latch open SESSION --with iterm --as window --json
```

An integration that owns the viewer preference should pass `--as window` or
`--as tab` explicitly instead of depending on the user's `open.behavior`
setting. The same applies to focus: pass `--background` or `--foreground`
(0.2609181007.0 and later) rather than depending on `open.background`. The
JSON report echoes the result as `background`. `latch open` currently supports iTerm; Latch Desktop manages its own
terminal choices through its native UI.

Never read, write, or infer state from `~/.latch`. Do not use a private kernel
or tmux server as an integration API. Use the CLI's JSON output and process
exit status instead.

### Stopping from somewhere other than the Mac

`latch stop` is a CLI on the Mac that hosts the session, which is enough for a
desktop bridge running there. When the integration's process is somewhere
else — a hosted web app, a tunnel, or a phone — the same operation is served by
the gateway as `POST /v2/sessions/{id}/stop`, and `@latch/client` exposes it
as `stopSession`. It is the same graceful SIGTERM-then-SIGKILL stop, it answers
the same `StopReport` (`{ id, state, stopped }`), it requires the `control`
grant, and it is advertised as `endpoints.stopSession` in discovery. A
gateway that predates the route omits the key; the client refuses before
asking rather than mistaking a bare 404 for a session that is gone.

Stopping is not removing: the record and dead pane stay, and there is no
remote removal route. Erasing a session is a decision made at the Mac with
`latch remove`. Repeating a stop is safe, so a caller that never saw the
answer may simply ask again. The wire details, error codes, and the client's
contract are in [REMOTE_SDK.md](REMOTE_SDK.md).

## Remote and embedded clients

For a client that connects to a local or tunneled gateway, first query
`GET /v2/capabilities` and require protocol major 2. The terminal endpoint is
`WS /v2/sessions/{id}/terminal`, authenticated through the `latch.v2.*`
WebSocket subprotocol. It requires the `control` grant and takes the session's
only terminal surface. A client must supply a terminal size before the steal
commits and must not blindly reconnect after a `stolen` close: reconnecting
would take the session back from the person who just claimed it.

`POST /v2/sessions/{id}/stop` is the lifecycle verb the gateway serves beside
the terminal, so a remote client can end a session it can see without a shell
on the Mac; see the stop section above.

A client on the same Mac finds the gateway in one of two places. A standalone
`latch serve` binds `127.0.0.1:4610` and keeps its token in
`$LATCH_HOME/serve.token`. With Remote Access enabled, the Remote Link
supervisor runs the gateway instead, on an ephemeral loopback port: its address
is the `url` in
`$LATCH_HOME/remote-access/runtime/remote-link-gateway-ready.json` (schema
[`gateway-readiness.schema.json`](../schemas/remote-access/v2/gateway-readiness.schema.json))
and its token is in `remote-link-gateway.token` beside it. Only one gateway
holds the Conversation Hub at a time, so a client should try both and use the
one that serves the conversation endpoint. Overlord's runner depends on these
two file names to deliver answers; renaming them is a breaking change for it.

The private workspace packages `@latch/client` and `@latch/terminal-react`
provide the gateway and React terminal seams for repository development. Their
scope, limits, and v2 protocol details are in [REMOTE_SDK.md](REMOTE_SDK.md).
They are not published SDKs.

For scoped Git reads, check `endpoints.gitWorktreeReads` and use the
authenticated paired connection with Control access. Open the configured
absolute root using `GET /v2/git/worktree/open?path=`. A root alias can open
the same checkout, while a nested folder is refused. Pass the returned
`worktreeRef` to `GET /v2/git/worktree/status` and `/v2/git/worktree/diff`.
Diff requests also take `file`, `area` and an optional `cursor`. Continue a
diff using the same reference, file and area.

For list rows, check the separate `endpoints.gitWorktreeSummaries` capability
and call `GET /v2/git/worktree/summaries?worktreeRefs=` with one to eight
comma-separated references. Results match input order, including duplicates.
Each distinct reference is checked and scanned once per request, and repeat
positions receive the same outcome. A stale or unavailable checkout has its own
error result. A successful row includes branch, nullable ahead/behind counts
against the locally known upstream, and counts by change area. The gateway
tallies at most 1,000 status records from at most 256 KiB of Git output. When
`changesComplete` is false, the counts are lower bounds. Untracked directories
count as one entry and a tracked file can count in both staged and unstaged.
Each distinct reference has a five-second deadline. The scan performs no fetch
and leaves the host's recent repository list alone.
See the [summary schema](../schemas/remote-access/v2/git-worktree-summaries.schema.json).

References belong to the issuing Mac gateway instance and pairing grant
revision. They expire after 30 minutes or earlier eviction. Reopen on the
authenticated host after `stale_worktree_ref`, including after a checkout is
replaced, its source alias is retargeted or the gateway restarts. A revoked or
downgraded device loses access. Gateways without the capability still support
their existing path-based routes, which do not enforce exact-root identity.

For scoped previews, check `endpoints.gitWorktreePreviews` and the individual
branch, sync or push preview capability. Pass `worktreeRef` instead of `path`
to the same GET route. A scoped cursor is usable only with the original worktree
reference. Previews use local Git data and do not contact the remote.

For scoped writes, check `endpoints.gitWorktreeWrites`, `gitReceipts` and
the capability for the specific action. Submit through the existing mutation
route with `path` set to `worktree:<worktreeRef>`. The caller supplies the
preconditions from its review. The gateway checks the exact checkout and active
Control grant again under a host worktree lock before running Git. If the
previous gateway stopped but its Git process is still alive, it keeps the lock
and receipt readers see the operation as pending.

Persist the request ID and original worktree reference before sending.
Recover through `GET /v2/git/receipts/{requestId}?worktreeRef=...` on the same
authenticated pairing. Scope checks use the original reference even after
gateway restart. An accepted request replays the same receipt only with its
original arguments. Use the same query parameter on `POST /v2/git/push/reconcile`
to check an uncertain push on its remote. Missing and uncertain receipts do
not authorize a fresh submission. The Swift SDK exposes this flow through
`AppModel.beginScopedGitWrite()`, including saved pending references, receipt
lookup and acknowledgment of completed or rejected outcomes.

The conversation socket is a different integration: use the canonical schemas
under [`schemas/remote-access/v2/`](../schemas/remote-access/v2/) and let the
Conversation Hub own ordering, pending requests, and action durability. Do not
parse Codex or Claude transcripts, synthesize a second event stream, or send
terminal input to imitate conversation actions.

### Attention incidents

When a session needs a person (a trust or permission prompt, a sign-in, a rate
limit, a dropped connection, a stopped agent, a possible stall) the watchdog
records an incident. Check `features.attention` in `GET /v2/capabilities`
(major version `1`; absent when the watchdog is off) and the optional
`attention` object on `GET /v2/sessions` rows (the most urgent open incident of
that session). The contract is `schemas/attention/v1/`; the grants follow the
rest of the gateway.

| Route | Grant | Answer |
| --- | --- | --- |
| `GET /v2/attention` (`status`, `category`, `urgency`, `sessionRef`: comma-separated) | Observe | `attention-list` (`latch.attention.list/1`) |
| `GET /v2/attention/{id}` | Observe | `attention-incident` (the bare incident) |
| `GET /v2/attention/history` (`page`, `limit`) | Observe | `attention-history` |
| `GET /v2/attention/events` (`after`, `limit`, `wait`) | Observe | `attention-snapshot` schema: events after the cursor, or `gap: true` with a snapshot |
| `GET /v2/attention/preferences` | Observe | `attention-preferences` |
| `POST /v2/attention/{id}/acknowledge` (`{"note"?}`) | Interact | the incident; never resolves it |
| `PUT /v2/attention/preferences` | Control | the stored preferences |
| `PUT /v2/attention/preferences/completion-alerts` (`{"enabled": bool}`) | Control | the stored preferences |
| `PUT /v2/attention/sessions/{session}/mute` (`{"muted": bool}`) | Control | the stored preferences |
| `PUT /v2/attention/sessions/{session}/watch` (`{"agent": "claude"\|"codex"\|null}`) | Control | the stored preferences |
| `POST /v2/attention/clear` (`{"scope": "history"\|"all"}`) | Control | `latch.attention.clear/1` counts |

A device with a lower grant gets `403` and no body of the resource; a revoked
device is refused at the Remote Link proxy and an open event stream is closed
within a second. The routes answer `503 attention_unavailable` when the
watchdog is off.

Hosts that support completion alert settings report `completionAlertsEnabled`
in the preferences. Completion pushes to paired phones are on by default.
Disabling them leaves incident alerts and the Attention inbox available.
Full preference writes that omit the setting preserve its current value.

Events are read by cursor (`<storeEpoch>:<seq>`, opaque). Take `asOf` from a
list or `cursor` from an event, and ask for `events?after=<cursor>`. With
`wait=<seconds>` (at most 30) the request is a long poll that answers when an
event arrives, a gap is detected or the time is up. When the cursor is from
another epoch or older than retention the answer is `gap: true`,
`gapReason` (`epoch_changed` or `cursor_expired`) and a `snapshot` of the open
incidents: replace what you hold with it. This cursor is the one documented
exception to the rule that clients keep none; conversation clients still take
server-first state. The same reads exist offline as `latch attention` (see
[the CLI](CLI.md#attention-inbox)).

**What the store keeps.** Incidents and their journal live under
`~/.latch/attention/` (directory `0700`, files `0600`), written only by the
gateway owner. Open incidents are capped at 200; resolved history keeps 500
incidents or 30 days; the journal keeps 5,000 events or 30 days (an event an
active destination has not been sent is kept up to the hard caps). Records hold
codes and ids only: no screen text, directory, command or transcript content.
Remove it with `latch attention clear --history` (resolved incidents and their
events; open incidents stay) or `latch attention clear --all` (everything,
under a new store epoch; a blocker still on screen appears again as a new
incident). Both work with or without a running owner and, through a gateway,
need Control. Deleting `~/.latch/attention/` by hand while an owner runs is not
supported.

### Attention for assistants (MCP)

Latch serves the attention inbox to MCP clients, so an assistant can see that a
session is blocked and say so. It is metadata only: categories, codes,
timestamps and session ids. No tool returns screen text, directories, commands,
session names or transcript content, and no tool reads or drives a terminal.
The protocol revision is MCP `2025-11-25` (`2025-06-18` is also accepted at
`initialize`); the stateless `2026-07-28` revision is not implemented.

**1. Create a destination for the client.** Every MCP client is one
destination record, created explicitly. It starts with no grants; give only
what it needs, and limit it to the sessions it should see:

```bash
latch attention destinations add --kind mcp --observe --all-sessions
latch attention destinations add --kind mcp --observe --manage --session ses_0123abc
```

| Grant | Flag | Allows |
| --- | --- | --- |
| `observeIncidents` | `--observe` | `list_attention`, `get_attention`, `get_attention_history`, `get_attention_events`, `list_sessions` |
| `manageIncidents` | `--manage` | `acknowledge_attention` |
| `inspectTerminal`, `controlSession` | none | reserved, always `false`; no tool implements them |

The command prints the destination id (`dst_...`) and a bearer token. The token
is shown once; Latch keeps only its SHA-256 digest
(`~/.latch/attention/mcp/<id>.sha256`, `0600`). `latch attention destinations
list|show|pause|resume|revoke` manage the records. Pausing makes every request
fail with `destination_paused` until `resume`; revoking deletes the token and is
final. Both apply to the next request.

**2a. A local client (stdio).** Point the MCP host at `latch mcp`:

```json
{
  "mcpServers": {
    "latch-attention": {
      "command": "latch",
      "args": ["mcp", "--destination", "dst_..."]
    }
  }
}
```

The process runs as you, so it needs no token, but it still acts as that
destination: its grants and session filter apply. Each request reaches the
store the way `latch attention` does (the running owner's socket, or, with no
owner, the gateway lock for that one request), so it never holds the lock
while waiting.

**2b. A client over HTTP (loopback).** Set a port and restart the gateway owner
(`latch serve`, or the background owner `latch` starts while sessions run):

```bash
latch config attention.mcp_http_port 4620
```

The owner then serves Streamable HTTP on `http://127.0.0.1:4620/mcp` only (the
URL is also written to `~/.latch/watchdog/mcp-http.json`). Every request needs
`Authorization: Bearer <token>`; a missing, wrong or revoked token is `401`. A
browser `Origin` that is not loopback is `403`. Each POST carries one JSON-RPC
message and gets one `application/json` answer; there is no SSE stream, no
`GET` stream and no `MCP-Session-Id`. The endpoint lives as long as the owner:
the background owner exits a while after the last session ends, and the
endpoint with it.

To reach it from an assistant that runs elsewhere (Dot, through OpenAI Secure
MCP Tunnel), run the tunnel's client on this Mac pointed at that loopback URL.
Latch opens no listener beyond loopback. If the tunnel cannot send the bearer
token, `latch config attention.mcp_http_tunnel_destination dst_...` admits a
request that carries **no** `Authorization` header as that one destination
(its grants, filter and state still apply, and its event callbacks must be
`https` hosts under `.openai.com`). Any local process can then act as that
destination, so this is off unless you set it; see
[Assistant delivery](ASSISTANT_DELIVERY.md#authentication-through-the-tunnel).

**Tools.**

| Tool | Grant | Arguments | Answer (`structuredContent`, also as JSON text) |
| --- | --- | --- | --- |
| `list_attention` | observe | `status` (`open`\|`resolved`), `categories[]`, `urgencies[]`, `sessions[]` | `latch.attention.list/1` |
| `get_attention` | observe | `incidentId` | the incident (`attention-incident`) |
| `get_attention_history` | observe | `page`, `limit` (1–100) | `latch.attention.history/1` |
| `get_attention_events` | observe | `after` (a cursor), `limit` (1–100) | `attention-snapshot` schema: events after the cursor, or `gap: true` with a snapshot |
| `list_sessions` | observe | none | `latch.mcp.sessions/1`: per session `sessionRef`, `coverage`, `reason`, `openIncidents`, `attention` (the most urgent open incident) |
| `acknowledge_attention` | manage | `incidentId` | the incident; without observe, `latch.mcp.acknowledged/1` (`incidentId`, `acknowledged`) |

The read tools are annotated `readOnlyHint: true`. A tool whose grant the
destination lacks is not listed and is refused if called. An incident outside
the destination's session filter reads exactly like one that does not exist.

`acknowledge_attention` records the destination as an `agent` with the note
`investigating`. Every inbox shows it (`latch attention show`, the gateway,
Desktop, Mobile). It never resolves the incident, never answers or approves
the prompt, and never silences the person's own alerts: only the person can
answer a prompt in the terminal.

**Errors.** Access problems are JSON-RPC errors with code `-32001` and
`error.data.code`: `destination_not_found`, `destination_paused`,
`destination_revoked`, `grant_required` (with `error.data.grant`),
`rate_limited` (120 tool calls a minute per destination), `watchdog_off`
(`attention.watchdog = "off"`: nothing is read or written) and
`owner_unavailable`. Bad arguments and unknown incidents are tool results with
`isError: true` (`invalid_arguments`, `not_found`, `already_resolved`,
`invalid_cursor`). Messages are limited to 64 KiB; batches are refused.

**Events (MCP Events).** The server advertises `capabilities.events` and
offers one event, `attention.event`, to a destination with the observe grant:

| Method | Params | Result |
| --- | --- | --- |
| `events/list` | none | `{events: [definition]}` (empty without observe) |
| `events/subscribe` | `name`, `arguments` (`session_ref`, optional, narrows the destination's filter), `delivery: {mode: "webhook", url, secret}` (`whsec_`, 24–64 bytes), `ttlMs` (optional; 1 minute to 24 hours, default 24 hours) | `{id: "sub_…", refreshBefore, cursor: null, truncated: false}` |
| `events/unsubscribe` | `id`, or `name`, `arguments` and `delivery.url` | `{}` |

A subscribe first POSTs a signed `{"type":"verification","challenge":…}` to the
callback (`webhook-id: msg_verification_…`, `X-MCP-Subscription-Id`) and needs
`{"challenge": <same>}` back with a 2xx; otherwise it fails with JSON-RPC code
`-32015` (`CallbackEndpointError`, `error.data.reason`) and nothing is stored.
The id is derived from the destination, the callback, the event and the
arguments, so the same subscribe again is a refresh: it moves `refreshBefore`
and is not verified again. One destination holds one subscription; a different
one replaces it once verified. The first subscription fills an MCP
destination's empty filter lists (those `--category`, `--urgency` and `--event-type` did not set) with every category, `action_required` and
`advisory`, and the `opened` and `resolved` events; nothing recorded before it
is sent.

Each event is then POSTed to the callback directly (not through this endpoint
or a tunnel) by the delivery engine described below, with the same signing and
retries as a webhook plus `X-MCP-Subscription-Id`, in the MCP Events envelope:

```json
{"eventId":"evt_…","name":"attention.event","timestamp":"…","data":{ /* latch.attention.event/1 */ },"cursor":null}
```

`webhook-id` is the `eventId`, stable across retries. A `410` ends the
subscription (`gone`); a `413` skips that event; neither is retried. When
`refreshBefore` passes without a refresh the subscription is `lapsed`:
nothing is sent, the callback and secret are deleted, and the outbox cursor
stays where it was, so a new subscription receives what was missed minus what
has resolved since. The Dot setup is in [Assistant delivery](ASSISTANT_DELIVERY.md).

### Attention subscriptions (webhooks and local streams)

A subscription sends the attention journal's events to a destination as they
happen, without anyone polling: a **webhook** (signed HTTPS POSTs) or a
**local stream** (read by a local process). Nothing is shared by default: a
subscription exists only once created, receives events only with `--observe`,
and only for the sessions, categories, urgencies and event types it names.

```bash
latch attention destinations add --kind webhook --url https://hooks.example.com/latch \
  --observe --all-sessions [--category C]... [--urgency U]... [--event-type T]...
latch attention destinations add --kind local_stream --observe --session SESSION
latch attention destinations test ID      # a synthetic event, marked "synthetic": true
latch attention destinations show ID      # last delivery, failed attempts, last error class
latch attention watch --destination ID --json   # read a local stream
```

Without `--category`, `--urgency` or `--event-type` a subscription takes every
category, the urgencies `action_required` and `advisory` (`waiting` is status
only), and every event type. Delivery runs in the gateway owner (`latch serve`
or the background owner) and only while `attention.watchdog` is `on`: in
`shadow` mode nothing is notified, so webhooks wait.

**What is sent.** One request per event; the body is exactly one
`attention-event` document (`latch.attention.event/1`): ids, timestamps,
category, urgency, `humanAction`, a summary *code* and the journal cursor. No
screen text, directory, command, session name or transcript ever leaves the
host. When the destination's cursor can no longer be served (after `latch
attention clear --all`, or when the journal's 5,000-event cap removed events it
had not been sent) the body is instead a gap snapshot (`latch.attention.snapshot/1`,
`gap: true`) of the open incidents its filters select: replace what you hold
with it.

**Request shape.**

```http
POST /latch HTTP/1.1
content-type: application/json
user-agent: latch-attention/1
webhook-id: evt_41_5f1c9a0b7d3e4c21
webhook-timestamp: 1797264003
webhook-signature: v1,<base64 of the HMAC-SHA256>

{"schema":"latch.attention.event/1","eventId":"evt_41_5f1c9a0b7d3e4c21","type":"opened",...}
```

This is [Standard Webhooks](https://www.standardwebhooks.com). `webhook-id` is
the event id (for a snapshot, `evt_gap_<epoch>_<seq>`); `webhook-timestamp` is
the Unix time of this attempt in seconds. The signature is `v1,` followed by
the base64 of HMAC-SHA256 over `{webhook-id}.{webhook-timestamp}.{body}`, keyed
with the base64-decoded part of the secret after `whsec_`. Each retry is signed
again with a new timestamp and the same id. The secret is printed once by
`destinations add`; Latch keeps it in `~/.latch/attention/delivery/<id>.webhook.json`
(directory `0700`, file `0600`), never in the destination record, never in a
log, and deletes it on revoke.

**What a receiver must do.**

1. Reject a `webhook-timestamp` more than 5 minutes from your clock.
2. Recompute the signature over the raw body and compare it in constant time
   with each space-separated `v1,` value of `webhook-signature`; reject on
   mismatch.
3. Drop a `webhook-id` you have already processed (keep ids for at least the
   5-minute window plus your longest outage): delivery is at least once, and a
   request whose answer was lost is sent again with the same id.
4. Apply an event only if its `revision` is higher than the one you hold for
   its `incidentId`; revisions can skip (updates are coalesced) but never go
   back. A `resolved` ends the incident.
5. Answer `2xx` quickly. Anything else, a timeout (10 s) or a redirect is a
   failure; Latch never reads a response body and never follows a redirect.

**Delivery rules.**

- One task and one outbox cursor per destination; at most 16 destinations. A
  slow or failing destination delays neither another nor detection.
- At most 60 events a minute per destination. Consecutive `updated` events of
  one incident still waiting to be sent collapse to the latest.
- Before every send and every retry the incident's current state is read
  again. A pending `opened`, `updated` or `acknowledged` of an incident that
  has since resolved is replaced by its one `resolved` event, or, if the
  destination was never told about the incident, nothing about it is sent.
- On failure: retry after 1 s, 5 s, 30 s, 2 min, then every 10 min. After 20
  failed attempts in a row or 24 hours the destination is marked `failing`
  (shown by `list` and `show`); it keeps being retried every 10 minutes and
  becomes `active` again at the first success. `resume` retries at once.
- `pause` stops delivery at once (an in-flight request is abandoned); events
  that age out of the journal meanwhile are replaced by a snapshot on resume.
  `revoke` deletes the secret and the outbox, cancels retries and is final.
- `test` sends one synthetic event (`synthetic: true`, a made-up incident id)
  now, in any watchdog mode, outside the outbox and the retry schedule, and prints whether the
  receiver accepted it. Latch can only ever confirm `transport_accepted`:
  whether an assistant took the event into context, started a turn or told a
  person is beyond what it can see.

**Target rules.** The URL must be `https`, without a user name or password.
Every address the host resolves to must be public: loopback, private (RFC 1918,
unique local, carrier-grade NAT) and anything link-local, cloud-metadata
(`169.254.169.254`, `fd00:ec2::254`, `100.100.100.200`), unspecified,
multicast, documentation or reserved is refused, including IPv4-mapped and
NAT64 forms; one bad address in an answer refuses the whole answer. The
connection is pinned to the addresses that were checked, so a DNS answer that
changes afterwards cannot redirect it, and it bypasses any HTTP proxy. For
local testing only, `--allow-local-testing` allows loopback and private
addresses and plain `http` towards them; link-local and metadata addresses stay
refused, and plain `http` is never allowed towards a public address.

**Local streams.** `latch attention watch --destination ID --json` prints the
same NDJSON `latch attention watch --json` prints, cut to the destination's
filters, starting from the cursor the destination last acknowledged: the
reader acknowledges each page after printing it, so a reader that stops and
starts again resumes where it left off (at least once: deduplicate by
`eventId`). A gap prints the filtered snapshot record. A paused or revoked
stream is refused at once (`destination_paused`, `destination_revoked`).

## Overlord-specific notes

For Overlord, set `display.source.kind` to `overlord` and use the Overlord run
or objective id as `display.source.external_run_id`. Latch then supplies the
persistent terminal; Overlord remains responsible for its `ovld protocol
attach`, `update`, and `deliver` lifecycle.

Use `latch attach` as the terminal fallback. Do not route terminal bytes
through the Overlord backend. The "End terminal session" action in a mission
panel is `latch stop SESSION --json` when Overlord's desktop bridge is on the
Mac and `stopSession` through the gateway when it is not; both answer the same
report, and Latch Mobile ends the same session the same way. The historical
design and the exact ownership boundary are retained in
[planning/OVERLORD_INTEGRATION.md](../planning/OVERLORD_INTEGRATION.md).
