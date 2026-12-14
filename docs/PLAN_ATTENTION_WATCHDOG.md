# Implementation plan — Latch session watchdog and shared attention inbox

**Date:** 2026-12-14 · **Mission:** coo:1513 · **Status:** plan; implementation in progress on this branch. · **Revision 2 (2026-12-14):** the owner decided all ten open decisions (§15); assistant scope is now Dot only (§11); pruning and a clear command are specified (§6, §7); a headless push forwarder was added as objective W8b (§2, §12, §13); objective ids are in §16.
Companion artifacts on this mission: "Product spec — Latch session watchdog", "Code trace, gaps and trust-prompt proof", "Feasibility matrix — proactive delivery to Dot, Muse and Grok Bot". Gap numbers (G1…G19) refer to the code trace.

## 1. Shape of the solution

Four layers, each with one owner:

1. **Observation** (new, `crates/latch/src/watchdog/`) — reads each session passively and produces *observations*: "this screen shows a trust prompt", "the connector has a pending permission request", "the child exited with signal 9".
2. **Incident engine + store** (new, `crates/latch/src/attention/`) — turns observations into *incidents* with one identity per blocker, applies timing policy, and keeps a durable local record and an ordered event journal.
3. **Query surfaces** — gateway routes, `latch attention` CLI, MCP tools. All read the same store.
4. **Delivery** — per-destination subscribers of the journal: phone push (existing path), Desktop notifications, local streams, webhooks, assistant adapters.

The existing `AttentionWatcher` (`crates/latch/src/cli/serve/attention.rs`) becomes one delivery subscriber (phone push) fed by incidents instead of raw phase transitions. Its "finished working" completion alert is kept as a non-incident notification.

## 2. Ownership

| Component | Owner | Notes |
|---|---|---|
| PTY, screen model, exit status | `latchd` (unchanged authority) | One additive `Stat` field only (§4.3) |
| Screen rules per agent | `crates/latch/src/watchdog/rules/{claude,codex}.rs` | Pure functions over rendered rows; agent-specific text stays here, mirroring the connector boundary |
| Watch loop, coverage, capacity | `watchdog::Runtime`, hosted by the **gateway owner process** | The process that holds `GatewayLock` (`conversation/cache.rs:54-87`): `latch serve` or `latch-remote --gateway-serve`. It must be the Hub owner because structured requests come from the Hub. |
| Structured evidence | Conversation Hub (unchanged) | Watchdog subscribes; it never parses transcripts |
| Incidents, journal, preferences, destinations | `attention::Store` under `~/.latch/attention/` (0700, files 0600) | Single writer = gateway owner; readers go through the gateway or the CLI |
| Phone push | existing spool → forwarder → control plane → APNs | Payload version bump only; cloud stays content-blind. Forwarder is Desktop's `AttentionForwarder` when Desktop runs with Remote Access on; otherwise a Rust forwarder run by the headless owner (W8b). Exactly one forwards at a time. |
| Desktop notifications, inbox | `apps/LatchDesktop` | Reads via `latch attention … --json` |
| Mobile inbox | `apps/LatchMobile` | Reads via gateway `/v2/attention` |
| MCP server | `latch mcp` (stdio) + loopback streamable HTTP in the gateway | Loopback only; remote reach is by vendor tunnel |
| Subscription delivery | `attention::delivery` in the gateway owner | Outbound HTTPS only (`reqwest` already a dependency) |

**Keeping the watcher alive (G3).** `latch create` must ensure a gateway owner is running; if none holds the lock it starts a headless owner (attention + Hub only, no remote link) that exits when no sessions are running. **Decided (D1, 2026-12-14): yes.** Reason: Overlord launches sessions with `latch create` and no viewer; without this they have an owner only when Desktop runs with Remote Access on (`RemoteAccessController.swift:99-102`).

**Push without Desktop (W8b).** The headless owner detects blockers but, as the code stands, only Desktop forwards pushes. W8b adds a Rust forwarder for the headless owner, designed so the Linux host service planned in `docs/PLAN_LINUX_REMOTE_HOST.md` (coo:1255, `host/attention.rs`) can reuse it. W8b starts with a decision record on how the forwarder obtains the host credential, which today sits in the macOS Keychain under Desktop.

## 3. Contracts (versioned, schema-first)

New schema set `schemas/attention/v1/`, generated into Rust, TypeScript and Swift by the existing generators, CI-checked like `remote-access/v2`.

### 3.1 Incident (`attention-incident.schema.json`)
`incidentId` (stable, `inc_<hash>`), `sessionRef` (scoped session id), `category` (`needs_input` | `sign_in_required` | `connection_problem` | `rate_limited` | `agent_stopped` | `possibly_stalled`), `kind` (e.g. `workspace_trust`, `permission`, `choice`, `confirmation`), `urgency` (`action_required` | `waiting` | `advisory`), `humanAction` (bool), `status` (`open` | `resolved`), `observation` (`live` | `unknown`), `revision` (monotonic per incident), `openedAt`, `updatedAt`, `resolvedAt?`, `resolution?` (`answered` | `resumed` | `superseded` | `session_exited` | `expired`), `retryAt?`, `sources` (subset of `structured`, `screen`, `lifecycle`), `summaryCode` (enum → localized safe text, e.g. `waiting_for_directory_trust`), `suggestedAction` (`open_terminal` | `open_conversation` | `wait` | `sign_in`), `acknowledgements[]` (`actorKind` person|agent, `actorRef`, `at`, `note?` ≤ 140 chars), `muted` (bool, derived), `coverage` (`full` | `limited` | `unavailable`).

No screen text, directory, command, URL or transcript content ever enters an incident. The summary is a code, not captured text.

### 3.2 Event (`attention-event.schema.json`)
`schema: "latch.attention.event/1"`, `eventId` (unique, `evt_<seq>_<epoch>`), `type` (`opened` | `updated` | `acknowledged` | `resolved`), `incidentId`, `sessionRef`, `revision`, `occurredAt`, `emittedAt`, `category`, `urgency`, `humanAction`, `summary` (safe text from `summaryCode`), `cursor` (opaque `"<storeEpoch>:<seq>"`).

### 3.3 Query (`attention-list`, `attention-history`, `attention-snapshot`)
- List: filters `status`, `category`, `urgency`, `sessionRef`; returns incidents + `asOf` cursor + `coverage[]` per session + `capacity {watched, limit, dropped}`.
- History: resolved incidents, bounded (§8), paged.
- Events since cursor: returns events or `{"gap": true, "snapshot": …}` when the cursor is older than retention or from another store epoch. Clients recover from a snapshot, then resume.

### 3.4 Subscription / destination (`attention-destination.schema.json`)
`destinationId`, `kind` (`local_stream` | `webhook` | `mcp_events` | `grok_bot_routine` | `apns_device` | `desktop`), `filters` (sessions, categories, urgency, event types), `grants` (independent booleans: `observeIncidents`, `inspectTerminal`, `manageIncidents`, `controlSession` — only the first and third are implemented in this mission; the others are reserved and always false), `state` (`active` | `paused` | `revoked` | `failing`), `lastDelivery`, `failureCount`.

### 3.5 Compatibility
- Additive only within v1; unknown fields ignored; unknown `category`/`kind` render as a generic "Needs attention".
- `remote-access/v2` gets additive fields only: session list rows gain `attention {incidentId, category, summaryCode, since}`; gateway capabilities advertise `attention: 1`.
- Sealed push payload goes from `v:1` to `v:2` adding `i` (incident id), `c` (category), `x` (expiry). Old phones ignore unknown keys and keep working; old hosts keep sending v1.
- `latch remote-access attention-events` stays for the Desktop forwarder until Desktop ships the new reader.
- A new decision record is required because `scripts/check-boundaries.sh` bans public event cursors and `docs/ARCHITECTURE_RULES.md` says state is queried, not stored. The record must state: incidents are a *derived local log*, never an authority for session state, and the cursor ban remains for conversations.

## 4. Observation design

### 4.1 Evidence sources, in priority order
1. **Structured** — Hub `pending_request`, request kind, `TurnOutcome::Error` notices, phase. Authoritative where it exists.
2. **Screen** — latchd `Snapshot` (text rows + cursor + alt-screen flag, zero scrollback) evaluated by deterministic rules for the session's agent.
3. **Lifecycle** — latchd `Stat`/`ChildExited` (`exit.status`, `exit.signal`), foreground-process probe, `stop` requests recorded by Latch.

### 4.2 Watch loop (per session, one task)
- Subscribe to latchd events. Never `Attach`, `Resize`, `Write`, `Key`, `Paste`, `Submit`, `Signal`.
- Triggers for a screen evaluation: `OutputQuiet`, `AltScreen`, `ChildExited`, a Hub state change, and a bounded timer — 2 s while a candidate or open incident exists, backing off to 10 s when the screen hash and `Stat.bytes_from_child` are unchanged.
- A candidate becomes an observation only after two identical evaluations ≥ 500 ms apart (kills redraw flicker).
- Each request to latchd has a 250 ms timeout; a timeout or socket error sets `observation: unknown` and never resolves or opens anything.
- Start: at session creation (hook in `engine::create` notifies the owner) and by scanning running sessions at owner start and every 10 s. Resume: on wake or owner restart the loop **rechecks before notifying**; an incident found already open in the store is not re-announced.

### 4.3 Agent identity and sessions that are "just a shell"
- Direct launches: `meta.harness` (existing).
- Agent started inside a Latch shell (G4): add an optional `foreground` object to latchd `Stat` — the PTY's foreground process group id from `tcgetpgrp` on the master, and whether it equals the leader. The `latch` side resolves the group leader's executable name (libproc on macOS, `/proc` on Linux). A session counts as an agent session only when the foreground executable is a known agent **and** the screen matches that agent's signature rule. Shell output alone never establishes this.
- Explicit watch: `latch attention watch-session <id> --agent claude|codex` for ambiguous cases; `--off` to stop.
- Coverage shown per session: `full` (known agent, supported version), `limited` (agent known but version/language outside the published matrix, or screen-only), `unavailable` (no gateway owner, capacity exceeded, observation lost).

### 4.4 Screen rules
- Each rule: id + version, agent, supported agent versions, languages (English only at first), required structural evidence, category/kind, and fixtures (positive and negative).
- Structural evidence is mandatory: a selection pointer on an option row, numbered sibling options, a confirm footer, and the dialog being the last content on the primary screen. Text alone never matches. This is what rejects history, quoted examples, source code and stale errors (proved for the trust dialog; see the code trace §3).
- Initial rule set: Claude Code — workspace trust, permission dialog, choice/confirmation, login required, API retry countdown, rate-limit wait; Codex — project trust, approval prompt, sign-in screen, retry/stream-error banner, rate limit.
- A published support matrix (`docs/WATCHDOG_COVERAGE.md`, generated from rule metadata) lists agent versions, prompts and languages.

### 4.5 Category policy

| Category | Opens when | Notifies | Resolves when |
|---|---|---|---|
| Needs your input | structured pending request **or** confirmed screen rule | immediately (target ≤ 5 s from static screen) | request resolved/dismissed, or rule no longer matches on two reads **and** output resumed or composer returned |
| Sign-in required | structured `sign_in` or login-screen rule | immediately | rule clears / request closes |
| Connection problem | retry banner or repeated `api_error` notices | local status at once; alert after 60 s continuously unresolved; at once if retries exhausted | first successful progress evidence |
| Rate limited | explicit limit notice or screen rule; parse `retryAt` when shown | alert if wait > 5 min or manual action needed; otherwise status only | retry time passed and progress evidence, or turn restarted |
| Agent stopped unexpectedly | during confirmed work: leader exit by signal or non-zero status, or foreground agent vanished with an error footer; excluding stops Latch itself requested and clean exits | once | terminal state; kept in history |
| Possibly stalled (opt-in, default 15 min) | previously confirmed `Working`, no evidence of progress, not in a known wait, no known long-running tool | advisory only | any progress evidence |

"Progress evidence" = transcript growth, a Hub state change, or screen content change outside the spinner/status row. A spinner or redraw alone is not progress.

Exit classification (G5): `exit.signal` set → crash unless Latch sent the signal (`engine::stop`); status 0 → clean; status ≠ 0 while phase was Working → unexpected; foreground returns to the shell while the leader lives → "agent returned to shell" (alert only if it happened during confirmed work with an error on screen).

## 5. Incident state machine

```
(none) ──observation──▶ candidate ──confirmed──▶ OPEN ──resolution evidence──▶ RESOLVED
                           │ (not confirmed)        │  ▲
                           ▼                        │  └─ updated (revision+1): new source merged,
                         dropped                    │     retryAt changed, urgency escalated
                                                    ├─ acknowledged (flag; status stays OPEN)
                                                    ├─ muted (flag; status stays OPEN, no notifications)
                                                    └─ observation: live ⇄ unknown (status frozen)
```

- **Identity.** `incidentId = hash(sessionId, category, blockerKey, occurrence)`. `blockerKey` is the structured request id when one exists, otherwise the rule id. `occurrence` increments only after the previous incident with the same key resolved — so redraws, resizes, reconnects and owner restarts map to the same incident, and a later recurrence is a new one.
- **Merging.** A screen observation and a structured request for the same session and category within the same open window merge into one incident; `sources` lists both and the structured action wins for `suggestedAction`.
- **Priority.** While an actionable incident is open on a session, `possibly_stalled` cannot open; an open stall is superseded by any actionable incident.
- **Acknowledge ≠ resolve.** An acknowledgement records who is looking (person or agent) and never changes `status`, never suppresses human delivery unless the *human's own* preference says so, and never approves anything.
- **Superseding.** Session exit resolves all its open incidents with `session_exited` (except `agent_stopped`, which is terminal by nature).
- **Unknown.** Lost observation freezes the incident and sets `observation: unknown`; clients show "status unknown", no new notification is sent, and the first successful recheck either confirms or resolves it.

## 6. Durable store, replay and retry

- `~/.latch/attention/state.json` — open incidents, per-session occurrence counters, preferences, destinations. Atomic write (temp + rename + fsync).
- `~/.latch/attention/events.jsonl` — append-only journal with a monotonic `seq`; `storeEpoch` is a random id regenerated only if the journal is lost or corrupted.
- Per destination: an outbox cursor and attempt record (`outbox/<destinationId>.json`).
- **Delivery loop per destination** (independent tasks; one failing subscriber cannot delay another or the detector): read next event → check destination state and grants → **recheck the incident's current state** → drop the event if it is stale (see below) → send → on failure retry with backoff 1 s, 5 s, 30 s, 2 min, 10 min, then mark `failing` after 24 h or 20 attempts and surface it.
- **Stale delivery prevention.** Before any send or retry: if the incident is already resolved, a pending `opened`/`updated` is replaced by a single `resolved` (or dropped entirely if `opened` was never delivered). Push payloads carry an expiry; the phone drops expired ones.
- **Deduplication.** `eventId` is the idempotency key (webhook header `webhook-id`); APNs keeps `apns-collapse-id = incidentId` so updates replace the banner.
- **Gaps.** A subscriber whose cursor fell out of retention receives a snapshot of open incidents and a new cursor.
- **Revocation.** Revoking a destination deletes its outbox, cancels in-flight retries and invalidates its token for reads at once.
- **Retention bounds.** 200 open incidents; history of 500 incidents or 30 days; journal of 5,000 events or 30 days. These numbers are plan defaults, not from the spec.
- **Pruning (decided 2026-12-14).** The gateway owner is the only writer and the only pruner. It prunes at startup, after every 100 journal appends, and once an hour while it runs (the hourly pass enforces the age limit on a quiet, long-lived owner). Pruning rewrites the journal atomically, never renumbers sequences, and keeps an event an active destination has not yet been sent, up to the hard caps. When a session ends its open incidents resolve, so they age out as history.
- **Clear (decided 2026-12-14).** `clear_history` removes resolved incidents and their events and keeps open incidents. `clear_all` also removes open incidents, outboxes and cursors and starts a new `storeEpoch`, so every client resyncs from a snapshot.
- **Containment.** Everything attention writes stays inside `~/.latch/attention/`, so the uninstall path (mission coo:1521) needs no special case.

## 7. Surfaces

- **Gateway (loopback, existing grant model):** `GET /v2/attention`, `GET /v2/attention/{id}`, `GET /v2/attention/history`, `GET /v2/attention/events?after=<cursor>` (long-poll/WS), `POST /v2/attention/{id}/acknowledge` (Interact grant), `PUT /v2/attention/preferences` and `POST /v2/attention/clear` (Control grant). Observe-only devices can read and never get actions.
- **CLI:** `latch attention list|show|history|ack|watch|mute|unmute|prefs|clear --history\|--all|destinations …` with `--json`. `clear` asks for confirmation unless `--yes` is given. `watch --json` emits NDJSON events, accepts `--after <cursor>`, prints a `gap` record then a snapshot when needed. Output carries `"schema"` and `protocolVersion`.
- **MCP:** tools `list_attention`, `get_attention`, `get_attention_history`, `get_attention_events` (cursor reads with the gap snapshot, for clients that poll), `list_sessions`, and `acknowledge_attention` (only when the destination holds `manageIncidents`). Answers use incident metadata only. MCP Events (`events/list|subscribe|unsubscribe`) for hosts that support them (W13; built: subscriptions are stored on the `mcp_events` destination and delivered by the W12 engine; setup and limits in `docs/ASSISTANT_DELIVERY.md`). Built in W11: `latch mcp` (stdio) and a token-authenticated loopback Streamable HTTP endpoint in the owner, MCP revision `2025-11-25`; see `docs/INTEGRATIONS.md`.
- **Desktop:** cross-session inbox, row status line ("Waiting for directory trust · 3 min · Open terminal"), local notifications, deep link to the session, mute and category preferences.
- **Mobile:** inbox tab, row status, push open flow that refreshes state and shows "cleared" or "unavailable" instead of a stale action.
- **Subscriptions:** local stream, generic webhook (Standard Webhooks HMAC-SHA256 signature, timestamp tolerance 5 min, replay rejected by `webhook-id`), assistant adapters; each with test, pause, revoke and visible failures.

## 8. Privacy and resource limits

- Screen text is held in memory only for the duration of one rule evaluation; never logged, never persisted. Logs record rule ids and hashes only.
- Push text stays generic; category detail travels only inside the HPKE-sealed blob. The control plane continues to store nothing but opaque ids.
- External destinations are off by default. Each needs an explicit grant per destination and per session filter. Summaries sent externally are fixed strings selected by code.
- Limits (constants, surfaced in `capacity`): 64 watched sessions; 1 snapshot per session per 2 s at most; 250 ms request timeout; 200 open incidents; history 500 incidents or 30 days; journal 5,000 events or 30 days; 16 destinations; webhook body ≤ 16 KiB; outbound 60 events/min per destination with coalescing (Grok Bot adapter: ≤ 100/hour).
- When a limit is hit the excess sessions report `coverage: unavailable (capacity)`; nothing is dropped silently.
- Budget to verify: watcher adds < 1% of one core at 32 idle sessions and no measurable change to terminal keystroke latency (it holds no kernel locks beyond a snapshot query).

## 9. Supported agent matrix (initial targets, to be confirmed by fixtures)

| Agent | Structured | Screen rules | Lifecycle | Notes |
|---|---|---|---|---|
| Claude Code ≥ 2.1.330 (direct launch) | permission, question, elicitation, sign-in notice, API error notices | trust, permission, choice, login, retry, rate limit | leader exit | English UI only |
| Claude Code inside a Latch shell | none (no hooks) | same rules | foreground probe | coverage `limited` |
| Codex ≥ 0.177.3 (direct launch) | app-server approvals, user input, elicitation | project trust, sign-in, approval, retry, rate limit | leader = supervisor; app-server exit | English UI only |
| Codex inside a Latch shell | none | same rules | foreground probe | coverage `limited` |
| Cursor agent, Muse Code, others | existing connector only | none | leader exit | coverage `limited`; explicit watch not offered |

## 10. Fixtures

- **VT fixtures** (`fixtures/vt/…`, existing format): one positive per rule and agent version, plus negatives — quoted prompt in assistant output, prompt text in a file being viewed, stale scrollback above a composer, idle shell, quiet build (`cargo build` with no output), spinner-only redraw, resized dialog (80×24, 100×30, 200×50), dialog during alt-screen.
- **Timeline fixtures** (new, `fixtures/watchdog/…`): scripted sequences of observations with timestamps and the expected incident events — short outage vs. sustained retry loop, exhausted retries, expired login, short vs. long rate limit, crash vs. clean exit vs. user stop vs. return to shell, redraw/resize/detach/observer restart during one permission prompt followed by a second distinct request.
- All fixtures are sanitized: no real paths, account names, tokens or URLs. `scripts/capture-vt.py` gains a scrub step.

## 11. Assistant delivery (from the feasibility matrix)

| Assistant | Route to build | Fallback | Status |
|---|---|---|---|
| Dot (OpenAI dots) | MCP Events from the Latch MCP server, reached through OpenAI Secure MCP Tunnel (D6 decided: tunnel, not a Latch-run relay) | scheduled check (read tool, 5-minute minimum); email works only when the user sends it | **In scope.** W2 (2026-12-14) confirmed all four stages live in 3/3 runs, also with the tunnel down; build in W13. Results: `docs/experiments/assistant-delivery/RESULTS.md`. Needs an OpenAI Platform organization and API key in addition to the Dot account. |
| Grok Bot (xAI) | routine webhook with bearer key, coalesced | Bot email trigger; 5-min scheduled check | **Deferred.** The owner has no Grok Bot account. Not tested, not built. The generic signed webhook (W12) is the base for a later adapter. |
| Muse (Meta) | none in product (D7 decided) | MCP read tools + Muse scheduled task (documented as a scheduled check) | **Not supported.** W2 may run one optional check of the scheduled-task fallback with the owner's Muse account. Gadget SDK is not used. |

**What the tunnel asks of each user.** OpenAI's tunnel is created in a Platform organization and associated with the user's ChatGPT workspace; `tunnel-client` runs next to the private MCP server and authenticates to OpenAI's tunnel control plane with a runtime API key. Latch's MCP server runs on each user's own machine, so each user needs their own tunnel, and therefore their own Platform organization (a personal one works) and runtime key. The key identifies the tunnel client; it is not a Latch credential and Latch never needs to see it. If that setup burden is too high for general users, the alternative is the Latch-operated relay rejected in D6; revisit after W2 measures the setup.

Scope decision (D8, 2026-12-14): the owner confirmed the three product identities and has Dot and Muse accounts only. This mission supports Dot only.

Every adapter reports four stages separately — transport accepted, in intended context, turn initiated, human notified — and Latch can only ever confirm the first on its own. The UI must say so.

## 12. Rollout and rollback

1. **Shadow.** Watchdog and store run behind `attention.watchdog = "shadow"`: incidents are recorded and visible in `latch attention list`, no notifications. Collect false/missed alerts on real sessions.
2. **Local.** Desktop and CLI surfaces on; phone push still from the legacy transitions.
3. **Push cutover.** Phone push fed by incidents (payload v2); legacy transitions kept for `completion` only.
4. **Inbox + MCP + subscriptions**, external destinations still off by default.
5. **Push without Desktop** (W8b): the headless owner forwards pushes when Desktop is not forwarding.
6. **Dot adapter** (W13), only if W2 validated the route.

Rollback: set `attention.watchdog = "off"` (returns to today's behaviour exactly); the store is derived data and can be deleted; schema additions are additive so older clients are unaffected; the latchd `Stat` field is optional and ignored by old CLIs. The control plane needs no migration for stages 1–4.

## 13. Acceptance scenarios → verification → objective

Objective labels W1–W14 and W8b are the follow-up objectives on this mission, in order (ids in §16).

| # | Spec scenario | Verification | Objectives |
|---|---|---|---|
| 1 | Static trust prompt, no transcript or viewer; ≤ 5 s; one phone alert; navigation; clears everywhere | VT fixture + e2e test with real `latchd` and a fake agent printing the dialog (timed); live Mac run with real Claude Code and Codex; physical phone, app backgrounded | W3, W5, W6, W8, W8b, W10, W14 |
| 2 | Permission prompt seen by connector and screen; redraw, resize, detach, restart; one alert; second distinct request | Timeline fixture + e2e with observer restart; live run | W3, W5, W6, W14 |
| 3 | Short outage vs. sustained retry; recovery clears; exhausted retries; expired login; short vs. long rate limit | Timeline fixtures with a fake clock; live run where reproducible, else marked simulated | W3, W6, W14 |
| 4 | Crash, clean exit, user stop, return to shell; no duplicate completion alert | latchd integration tests (signal, status) + foreground probe tests + timeline fixtures | W4, W5, W6, W14 |
| 5 | Quoted prompts, stale scrollback, idle shells, quiet builds, active work without progress | Negative VT fixtures; stall timeline with opt-in on/off | W3, W6, W14 |
| 6 | Mute, revoked access, observe-only, stale taps, host sleep, reconnect, capacity; payload/log inspection | Gateway authorization tests; delivery tests; app UI tests; log scan for forbidden fields; sleep/wake live test | W6, W7, W8, W8b, W9, W10, W14 |
| 7 | Both agents, fixtures and live; latency, missed/false alerts, idle cost, responsiveness; simulated vs. live Mac vs. phone reported separately | Benchmark harness + live matrix in the verification report | W3, W5, W14 |
| 8 | One incident consistent across inboxes, JSON CLI, MCP, subscriptions; metadata-only agent acknowledges with a separate grant, cannot inspect or control | Cross-surface e2e test comparing ids/revisions; MCP grant tests | W6, W7, W9, W10, W11, W12, W14 |
| 9 | Filtered delivery, duplicates, out-of-order, subscriber outage, replay, recovery before retry, revocation with queued events; others unaffected | Delivery engine tests with a fake webhook server and fake clock | W12, W14 |
| 10 | Per assistant: synthetic blocker, no prompt; destination, stage, latency, recovery; unsupported paths recorded; fallback tested | Synthetic event test (feasibility matrix §6) run live with owner authorization, for Dot only; Muse and Grok Bot recorded as not supported | W2, W13, W14 |

## 14. Live validation plan

- **Simulated:** all fixture and e2e tests in CI.
- **Live Mac:** real Claude Code and Codex at the versions in §9, in a fresh untrusted folder, with the terminal window closed; measure time from dialog paint to incident open (target ≤ 5 s, report p50/p95 over 20 runs each).
- **Physical phone:** app backgrounded and device locked; record push arrival, tap navigation, clearance after answering on the Mac. Requires APNs to be configured in the control plane (`docs/REMOTE_ACCESS_FIELD_VERIFICATION.md:215-226` records that it was not).
- **Host sleep:** confirm no delivery while asleep and a recheck-before-notify on wake.
- The verification report lists every case as simulated / live Mac / physical phone / untested.

## 15. Decisions (all decided by the owner on 2026-12-14)

| # | Decision | Outcome |
|---|---|---|
| D1 | Who keeps the watcher alive when neither Desktop nor `latch serve` is running? | **Accepted:** `latch create` starts a headless gateway owner that exits with the last session. Needed so sessions launched by Overlord have an owner. |
| D2 | Add the foreground-process field to latchd `Stat`, or ship screen-signature detection only? | **Accepted:** add the field (W4, with the latchd security review). |
| D3 | Keep "finished working" completion alerts as they are, or fold them into the inbox history? | **Accepted:** keep as a notification; inbox history entry is later work outside this mission. |
| D4 | Allow a durable local incident log despite the "state is queried, not stored" rule? | **Accepted** as derived data with a decision record, with the pruning schedule, the clear command and the containment rule in §6. |
| D5 | Is forwarder parity outside the Desktop app in scope? | **Revised.** First accepted as out of scope, then reversed the same day: a Rust forwarder for the headless owner is in scope as W8b, because Overlord-launched sessions with Desktop closed would otherwise never reach the phone. The rest of Linux host parity (pairing, enrollment, relay supervision) stays with `docs/PLAN_LINUX_REMOTE_HOST.md`. |
| D6 | Dot transport: OpenAI Secure MCP Tunnel or a public HTTPS relay operated by Latch? | **Accepted:** tunnel. |
| D7 | Ship any Muse path? | **Accepted:** no product path. |
| D8 | Product identities and accounts | **Confirmed:** Dot = OpenAI dots, Muse = Meta Muse, Grok Bot = xAI Grok Bot. The owner has Dot and Muse accounts only; the mission supports Dot only. |
| D9 | Stall default (15 min, opt-in) and the 60 s / 5 min thresholds | **Accepted:** keep spec defaults; tune after shadow mode. |
| D10 | UI languages beyond English for screen rules | **Accepted:** English only at launch; publish the limit. |

Still open: how the headless forwarder obtains the host credential on macOS. W8b wrote the decision record with a recommendation (`docs/DECISION_HEADLESS_ATTENTION_FORWARDER.md`, option B: a narrow forwarding credential Desktop provisions) and built everything else; the macOS backend waits on the owner's answer.

## 16. Objectives and related work

| Label | Objective |
|---|---|
| W1 | coo:1513.yz0n — Attention contracts and decision records (also two small doc corrections) |
| W2 | coo:1513.6tb5 — Validate proactive delivery to Dot with a synthetic event |
| W3 | coo:1513.5d1c — Screen rules and fixture corpus |
| W4 | coo:1513.ra5f — Foreground-process field in the latchd stat reply |
| W5 | coo:1513.6pxk — Watchdog runtime |
| W6 | coo:1513.3wdn — Incident engine, timing policy and durable store |
| W7 | coo:1513.0y72 — Attention query routes and the `latch attention` CLI |
| W8 | coo:1513.6n1r — Phone push driven by incidents |
| W8b | coo:1513.69rs — Phone push without the Desktop app |
| W9 | coo:1513.ww5r — Desktop attention inbox |
| W10 | coo:1513.5qkf — Mobile attention inbox |
| W11 | coo:1513.97n7 — Latch MCP server for attention |
| W12 | coo:1513.3j15 — Subscriptions and durable delivery engine |
| W13 | coo:1513.rv9s — Dot delivery adapter |
| W14 | coo:1513.ckv5 — Release verification |

Related mission: coo:1521 "Uninstall path for the Latch CLI and Desktop app" (planning objective coo:1521.aj40). Latch has no uninstall path today.
