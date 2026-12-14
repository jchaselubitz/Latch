# Decision: the attention inbox keeps a derived local incident log

**Status:** decided. The contracts and the store with its incident engine
are implemented (`crates/latch/src/attention/`). The gateway routes and
`latch attention` (objective coo:1513.0y72) read and manage it.
**Date:** 2026-12-14
**Mission:** coo:1513.yz0n
**Scope:** `schemas/attention/v1/`, the future `~/.latch/attention/` store and
its readers. Detection is in
[`DECISION_SESSION_WATCHDOG.md`](DECISION_SESSION_WATCHDOG.md).

## Policy

Latch keeps a durable, bounded, local log of **incidents**: one record per
blocker on one session, with an ordered journal of its changes. Desktop, Mobile,
CLI, MCP and subscriptions read the same records.

The log is derived data. latchd stays the only authority for whether a session
is running, and the Conversation Hub for what is pending. Nothing reads the log
to decide session state. After a restart or a wake the watcher rechecks an open
incident before it notifies anyone, and losing observation marks the incident
`unknown` instead of resolving it. Deleting the whole directory loses history
and nothing else.

## Why stored state is allowed here

[`ARCHITECTURE_RULES.md`](ARCHITECTURE_RULES.md) says session state is queried,
never stored. That rule stands. "What happened while I was away?" cannot be
answered by a query, because a blocker that has cleared leaves nothing to ask
about, and one-alert-per-blocker needs an identity that survives a restart.

## Event cursors, for attention only

A journal position (`<storeEpoch>:<seq>`) is a public, opaque cursor. A reader
resumes after it; when it has fallen out of retention, or the epoch changed, the
answer is `gap: true` with a snapshot of the open incidents, so no reader has to
rebuild state from events it no longer has.

This does not reopen the conversation contract. Conversation clients still take
server-first state and keep no cursor. `scripts/check-boundaries.sh` enforces
that by refusing the retired v1 conversation sources, `subscribeEvents` and the
string `/v1/` in `packages/client/src`. The script is unchanged: attention
routes belong to the `/v2/` gateway, and the generated TypeScript does not spell
out the schema directory.

## Retention, pruning and clearing (D4, accepted 2026-12-14)

A durable local incident log is allowed as derived data, on these conditions.

| Bound | Value |
| --- | --- |
| Open incidents | 200 |
| Resolved history | 500 incidents or 30 days |
| Journal | 5,000 events or 30 days |

The numbers are plan defaults to tune, not product requirements.

- The gateway owner is the only writer and the only pruner. It prunes at owner
  startup, after every 100 journal appends, and once an hour.
- Pruning rewrites the journal atomically, never renumbers a sequence, and keeps
  an event an active destination has not been sent, up to the hard limits.
- `latch attention clear --history` removes resolved incidents and their events
  and keeps open ones. `latch attention clear --all` also removes open
  incidents, outboxes and cursors and starts a new store epoch.
- The store stays entirely inside `~/.latch/attention/` (directory `0700`,
  files `0600`), so removing Latch needs no special case.

### How D4 is implemented

- The gateway owner (`latch serve` or the headless owner) starts the engine
  next to the watchdog runtime (`watchdog::owner::start_in_owner`) unless
  `attention.watchdog = "off"`; it is the only writer.
- `state.json` is the commit point: a change is written there with the
  events it produced listed as pending, then appended to `events.jsonl`.
  Opening the store appends a pending event the journal lacks, drops a torn
  final line, and deletes a temporary file a crash left before its rename.
  An unreadable `state.json`, or a journal that is lost or corrupt in the
  middle, starts a new store epoch, so every reader resyncs.
- Blocker keys (rule ids, Hub request ids) are kept only as digests in the
  occurrence counters; incidents and journal lines are contract records.
- Pruning keeps an event past the age bound while an `active` or `failing`
  destination's outbox cursor has not passed it; the 5,000-event count is a
  hard cap. A reader whose cursor is before any removed event gets a gap.
- `clear_history` also answers older cursors with a gap, because the events
  it removed may include the `resolved` of an incident a reader holds open.
- An `agent_stopped` incident of a session that ended stays open as its
  terminal state and resolves as `expired` after 24 hours; every other open
  incident of an ending session resolves as `session_exited`.

## Completion alerts (D3, accepted 2026-12-14)

"Finished working" alerts stay a notification on the existing attention path.
They are not incidents. Adding them to inbox history as a non-incident entry is
later work, outside mission coo:1513.

## Contract rules

- **No captured content.** No document has a field for screen text, a
  directory, a command, a URL or transcript content. A summary is a code that
  the reader turns into its own fixed sentence. An acknowledgement note is a
  code too, not free text.
- **Strict writers, tolerant readers.** The schemas are closed: a writer of
  version 1 may emit only what they list. A reader ignores a field it does not
  know and shows an unknown category, kind, summary code or suggested action as
  a generic "Needs attention". Changes within version 1 are additive.
- **Endpoints are not records.** A destination record carries its filters,
  grants and health. Its address and secret are host-private configuration and
  are never returned in this contract.
- **Grants.** `observeIncidents` and `manageIncidents` exist.
  `inspectTerminal` and `controlSession` are reserved and always `false`.
- **Test data says so.** `synthetic: true` marks an incident or event that no
  session produced.
- **Gateway additions.** `remote-access/v2` gains only an optional `attention`
  object on session list rows and an optional `features.attention` major
  version. The gateway advertises neither until the routes exist.

The Rust and TypeScript types come from `scripts/generate-attention-types.py`
and the Swift types from `apps/LatchMobile/Tools/generate-contract.py`.

## Sealed push payload, version 2 keys

An incident alert adds three keys to the sealed object described in
`crates/latch/src/cli/serve/attention/seal.rs`:

| Key | Type | Meaning |
| --- | --- | --- |
| `i` | string | Incident id (`inc_…`). Also the APNs collapse id. |
| `c` | string | Incident category code. |
| `x` | integer | Expiry, Unix seconds. A phone drops an alert past it. |

**Version byte (W8), decided 2026-12-14.** The phone shipped before incident
alerts (`apps/LatchMobile/Sources/LatchNotificationKit/AttentionPayload.swift`)
refuses any `v` other than `1` and any `k` other than `approval` or
`completion`, and ignores keys it does not know. W8 first kept `"v": 1` so
those phones would open incident alerts and show a generic "Needs your input",
and recorded that the byte must not move without the owner. On 2026-12-14 the
owner decided: "Let's just go to two. We will be updating the app immediately
anyway." Now every payload the Mac seals, incident alerts and plain approval
and completion alerts alike, says `"v": 2` (`seal::PAYLOAD_VERSION`). Incident
alerts still say `"k": "approval"` plus `i`, `c` and `x`, under the unchanged
HPKE `info` `latch-attention/v1` (the cipher suite and purpose did not change).
A current phone accepts `v` 1 and 2, words the alert from `c` and honours `x`.

Consequence: phone app builds from before the incident keys do not open any
alert sealed by the new Mac build. Update the phone app with or before the Mac.
The shared interop vectors in `seal::interop` are still version 1 plaintext;
they prove a current phone keeps opening version 1. The longest incident
payload stays within the phone's 2,048 hex character limit
(`seal::tests::the_largest_incident_alert_fits_the_phone_limit`).

Only the incident id leaves the Mac in the clear, as `incidentId` on
`POST /v1/attention`; the control plane uses it as `apns-collapse-id` and
stores and logs nothing new. The category, session name and title travel
only inside the sealed blob.
