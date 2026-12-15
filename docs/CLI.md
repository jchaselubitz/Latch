# Latch CLI

`latch` is the durable session provider. It stores session metadata under
`~/.latch`, while each session's process is owned by its selected kernel. No
account or network connection is required for ordinary local sessions.

Run `latch --help` for the command surface installed on a machine and
`latch COMMAND --help` for flags. The following describes the current public
surface.

## Create, attach, and inspect

```bash
latch                              # persistent interactive shell, attached
latch shell --name notes --title "Release notes"
latch run --name migration -- ./migrate-db
latch list
latch inspect migration
latch attach migration
latch attach migration --retry
```

`latch attach` with no session selects the most recently active session.
Attaching is exclusive: it takes the single terminal surface from any prior
viewer. `--retry` retries transient transport loss only; it does not retry a
deliberate steal.

`latch open SESSION --with iterm [--as window|tab]` asks iTerm on macOS to
open an attachment. The default shape is a new window; set
`open.behavior` to `new-window` or `new-tab` to change it:

```bash
latch config open.behavior new-tab
latch config open.behavior
latch config                         # print all non-secret preferences
```

Add `--background` to open the viewer without bringing iTerm to the front
(Latch never sends `activate`, and returns focus to the application that was
frontmost). `--foreground` forces the opposite. With neither flag,
`open.background` (`true` or `false`) decides, and the default is foreground:

```bash
latch open SESSION --with iterm --background
latch config open.background true
```

## Manage sessions

```bash
latch rename SESSION useful-name
latch resize SESSION --cols 120 --rows 40
latch resize SESSION --cols 120 --rows 40 --pin
latch stop SESSION
latch stop --all --yes
latch remove SESSION                 # removes an exited/lost record
latch remove SESSION --force         # stops a live session, then removes it
latch prune --dry-run
latch prune
latch prune --all                    # reclaim exited sessions now
```

`stop` ends the session process but preserves its retained screen and
metadata. `remove` deletes that retained record. `resize --pin` keeps the
explicit size against controller-driven changes.

## Machine-readable output and capability discovery

Commands that report session state accept `--json`, including `create`,
`list`, `inspect`, `stop`, `remove`, `rename`, `resize`, `prune`, `doctor`,
`config`, `update`, and `capabilities`. Use it instead of parsing terminal
output.

```bash
latch capabilities --json
latch list --json
latch inspect SESSION --json
latch doctor --json
```

`latch capabilities --json` reports the product version, protocol version,
and flags such as `create`, `openViewer`, `localAttach`, and `selfUpdate`,
plus `extensions` such as `agent-launch`, `create-request-id` (`latch create
--request-id`, which starts at most one session per id) and `attention` (the
`latch attention` commands).
An integration should check it before relying on a feature. The session
creation document and integration flow are in [Integrations](INTEGRATIONS.md).

## Attention inbox

`latch attention` reads and manages the incidents the session watchdog records
when an agent is blocked and nobody has been told: a trust prompt, a
permission request, a sign-in, a rate limit, a dropped connection, a stopped
agent, or a session that may be stalled. Every command takes `--json`.

```bash
latch attention list                      # open incidents, most urgent first
latch attention show INCIDENT             # one incident, open or resolved
latch attention history [--page TOKEN] [--limit N]
latch attention ack INCIDENT [--note investigating|will_handle|waiting_on_someone|deferred]
latch attention watch [--after CURSOR] [--timeout SECONDS]
latch attention mute SESSION              # stop notifying about one session
latch attention unmute SESSION
latch attention prefs get
latch attention prefs set [--mute-category C] [--unmute-category C] [--stall on|off] [--stall-after SECONDS] [--file PATH|-]
latch attention watch-session SESSION --agent claude|codex   # or --off
latch attention clear (--history | --all) [--yes]
latch attention destinations list | show ID | test ID | pause ID | resume ID | revoke ID
latch attention destinations add --kind mcp [--observe] [--manage] (--all-sessions | --session SESSION...) [--category C]... [--urgency U]... [--event-type T]...
latch attention destinations add --kind webhook --url URL [--allow-local-testing] --observe (--all-sessions | --session SESSION...) [--category C]... [--urgency U]... [--event-type T]...
latch attention destinations add --kind local_stream --observe (--all-sessions | --session SESSION...) [--category C]... [--urgency U]... [--event-type T]...
latch attention watch --destination ID [--timeout SECONDS]   # read a local stream
latch mcp --destination ID                # MCP server on stdio for an assistant
```

`destinations add --kind mcp` creates the record an MCP client acts as and
prints its bearer token once. `--category`, `--urgency` and `--event-type`
(repeatable) set the events the destination receives; a list left out gets the
default (every category, `action_required` and `advisory`, `opened` and
`resolved`) when the assistant first subscribes, and a list given is kept. An
MCP destination has no URL of its own, so `--url` and `--allow-local-testing`
are refused with `invalid_request`. `latch mcp` and the loopback MCP endpoint
(`attention.mcp_http_port`) are described in
[Attention for assistants](INTEGRATIONS.md#attention-for-assistants-mcp).
`destinations add --kind webhook` and `--kind local_stream` create
subscriptions: the gateway owner sends a webhook each journal event its filters
select, signed (Standard Webhooks), with retries, coalescing, a rate of 60 a
minute and a `failing` state after 20 failed attempts or 24 hours; a local
stream is read with `watch --destination`. Without `--category`, `--urgency`
or `--event-type`, a subscription takes every category, `action_required` and
`advisory`, and every event type. The URL must be HTTPS to a public address;
`--allow-local-testing` allows plain HTTP and loopback or private addresses for
testing. The webhook's signing secret is printed once. `test` sends a synthetic
event (`synthetic: true`) and exits 1 if the receiver did not accept it. `show`
prints the filters, the endpoint (without query), the last delivery with its
error class, failed attempts and the next retry; never the secret or a
response body. Webhooks are sent only while `attention.watchdog` is `on`. The
request shape, what a receiver must check and every delivery rule are in
[Attention subscriptions](INTEGRATIONS.md#attention-subscriptions-webhooks-and-local-streams).
An MCP destination receives events once the assistant subscribes over MCP
Events (Dot: [Assistant delivery](ASSISTANT_DELIVERY.md)); `show` then prints
the subscription (id, status `active`, `lapsed`, `gone` or `unsubscribed`, the
refresh deadline and the callback host) and `test` sends the synthetic event to
it. For a webhook or MCP destination `show` lists the four delivery stages
separately: "accepted by transport" is the only one Latch can confirm; "in the
intended chat", "turn started" and "person notified" are shown as not
observable by Latch, with a link to the guide for checking them by hand.

At most 16 destinations that are not revoked exist at once. A revoked record
stays readable in `list` and `show` but holds no slot; the 16 most recently
revoked are kept and older revoked records are dropped.

Under `--json`, `add` prints `latch.attention.destination-created/1`
(`destination`, and `token` for an MCP client, or `secret` and `endpoint` for a
webhook), `list` prints `latch.attention.destinations/1`, `show`, `pause`,
`resume` and `revoke` print `latch.attention.destination/1` (`show` adds
`endpoint`, `localTesting` and `nextAttemptAt` for a webhook, `subscription`
for an MCP destination, and `stages` — `transportAcceptedAt`,
`transportAcceptedEvent`, `notObservable`, `guide` — for both), and `test`
prints `latch.attention.destination-test/1` (`destinationId`, the synthetic
`event`, `outcome` `accepted` or `queued`, `stage`, `httpStatus`); a failed test
prints the error document with code `delivery_failed`. Each `destination` is
valid against `attention-destination.schema.json`.

`list` prints one row per incident (reason, how long it has waited, what to\ndo), then warnings for missing coverage, full capacity or a missing owner:

```text
Waiting for directory trust · 3 min · Open terminal
warning: no watchdog owner is running; these are the incidents as last recorded
```

An acknowledgement, a mute and a preference change never resolve an incident
and never answer the agent. A muted session's incidents stay open and listed;
only notifications stop. `watch-session --off` removes the explicit setting, so
the session goes back to automatic detection.

### JSON documents and exit codes

`list`, `history`, `prefs get|set`, `mute`, `unmute` and `watch-session` print
the `schemas/attention/v1` documents themselves (`latch.attention.list/1`,
`.history/1`, `.preferences/1`), each with `schema` and `protocolVersion`.
Three documents are CLI-only and are defined in `crates/latch/src/cli/json.rs`:

| Schema | Printed by |
| --- | --- |
| `latch.attention.incident/1` | `show`, `ack`: `{schema, protocolVersion, incident}`, the incident valid against `attention-incident.schema.json` |
| `latch.attention.clear/1` | `clear`: `scope`, `removed` (`openIncidents`, `resolvedIncidents`, `events`, `outboxCursors`), `openRemaining`, `epochChanged`, `asOf` |
| `latch.attention.error/1` | any failure under `--json`: `{schema, protocolVersion, error: {code, message}}` |

`watch --json` prints one JSON object per line: each journal event
(`latch.attention.event/1`, with its `cursor`) as it happens. A `cursor` from
the last line, or `asOf` from `list`, resumes with `--after`. Without `--after`
watching starts now. When the cursor is from another store epoch or older than
retention, `watch` prints one `latch.attention.snapshot/1` document with
`gap: true`, a `gapReason`, and a `snapshot` of the open incidents, then
carries on from that snapshot. Treat it as "forget what you hold and take this
snapshot". `--timeout` ends the watch after that many seconds.

Exit status is 0 on success, 2 for a usage error (`usage`,
`confirmation_required`) and 1 for anything else. Error codes include
`not_found`, `already_resolved`, `invalid_request`, `invalid_cursor`,
`store_error`, `watchdog_off`, `owner_unavailable`, `destination_not_found` and
`destination_revoked`.

### Where the commands read

While an owner runs (`latch serve`, Latch Desktop's gateway, or the headless
owner) the command asks it over `~/.latch/watchdog/attention.sock` (owner-only,
same user). With no owner it takes the gateway lock for the length of the
command, reads or clears the store, and lets go; `watch` reopens the store each
poll without holding the lock between polls. With `attention.watchdog = "off"`
the commands fail with `watchdog_off` and write nothing.

### Clearing

`clear` needs exactly one flag; with neither it prints usage and changes
nothing.

- `--history` removes resolved incidents and their journal events. Open
  incidents stay. Readers holding an older cursor get a gap and a snapshot.
- `--all` also removes open incidents, outboxes and destination cursors and
  starts a new store epoch, so every watcher resyncs from a snapshot. Mute
  settings and other preferences stay. **A blocker that is still on screen
  appears again as a new incident** (new id), because the watchdog sees it
  still there.

It asks for confirmation on a terminal. Without a terminal, or with `--json`,
it refuses unless `--yes` is given. The report counts what was removed. Through
a gateway the same operation is `POST /v2/attention/clear` and needs Control
access; a device with less gets `403`.

Integrations should use `watch --json` or the gateway routes in
[Integrations](INTEGRATIONS.md) rather than reading files under
`~/.latch/attention/`.

## Repair and update

```bash
latch doctor
latch update --check
latch update
latch update --force
```

An update replaces and verifies the entire three-binary payload (`latch`,
`latch-remote`, and `latchd`). If the binary
belongs to a package manager, Latch refuses to replace it; update it through
that package manager instead.

## Local gateway and remote access

`latch serve` provides a local HTTP/WebSocket gateway for clients. It listens
on `127.0.0.1:4610` by default and uses a bearer token. It only binds loopback;
a non-loopback `--bind` is refused. Remote devices use Remote Link
(`latch remote-access`), or reach the loopback port through an SSH tunnel.

```bash
latch serve token                    # mint or rotate the bearer token
latch serve                          # loopback gateway
latch serve --bind 127.0.0.1:0 --ready-file /tmp/latch-ready.json
```

The paired remote-access service is separate from that gateway. It encrypts
and authenticates its transport, supervises an ephemeral loopback gateway, and
never exposes `latch serve` publicly:

```bash
latch remote-access enable
latch remote-access status --json
latch remote-access devices --json
latch remote-access grant DEVICE_ID control
latch remote-access revoke DEVICE_ID
latch remote-access audit --json
latch remote-access disable
```

The host owner can give one paired Control device read access to a specific
directory. Use the device ID from `devices --json` and an absolute path.

```bash
latch remote-access share-root DEVICE_ID /absolute/path/to/project
latch remote-access shared-roots --json
latch remote-access revoke-root ROOT_ID
```

The share persists across gateway restarts. Repeating the same share for the
same directory and pairing returns its existing ID. Revoking the share or
changing the device grant invalidates the ID. Sharing again creates a new ID.
See [the shared Files contract](REMOTE_SDK.md#shared-files).

Permissions form a ladder: `observe`, `interact`, then `control`. Opening a
terminal requires `control` and takes the session's exclusive terminal
surface. Enrollment, relay admission, WSS, authenticated LAN discovery, and
link supervision belong to `latch-remote`; Latch Desktop normally supervises
that helper for you. The ordinary `latch` process never opens an internet
listener and accepts only authenticated logical streams at its fixed loopback
adapter. See
[Desktop](DESKTOP.md) for the supported user flow and
[REMOTE_ACCESS_DESKTOP.md](REMOTE_ACCESS_DESKTOP.md) for its security boundary.
