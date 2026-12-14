# Decision: a passive watchdog finds blockers the agent cannot report

**Status:** decided; the screen rules, the observation runtime
(`crates/latch/src/watchdog/`) and the incident engine
(`crates/latch/src/attention/`) are implemented.
**Date:** 2026-12-14
**Mission:** coo:1513.yz0n
**Scope:** session observation for attention incidents. Storage and contracts
are in [`DECISION_ATTENTION_INBOX.md`](DECISION_ATTENTION_INBOX.md). The owner
made every decision recorded here on 2026-12-14.

## Policy

An agent can be blocked before it can say so: a directory-trust prompt appears
before any hook, transcript or event exists. Latch reads the session instead.

**Observation is passive.** The watcher uses latchd `Stat`, `Snapshot` and
`Subscribe`. It never sends `Attach`, `Resize`, `Write`, `Key`, `Paste`,
`Submit` or `Signal`, so it takes no surface, changes no size and answers
nothing. Screen text is held only for one rule evaluation and is never logged or
stored. A request that times out means "unknown", never "resolved".

**Screen rules are structural.** A rule matches the shape of a live prompt: a
selection pointer on an option row, numbered sibling options, a confirm footer,
and the dialog being the last content on the primary screen. Text alone never
matches, which is what rejects history, quoted examples, source code and stale
errors. A candidate counts only after two identical reads at least 500 ms apart.
Rules are deterministic, per agent, and involve no model call. Structured
requests from the Conversation Hub take precedence where they exist.

## Who keeps the watcher running (D1, accepted)

The watcher lives in the process that holds the gateway lock. When no process
holds it, `latch create` starts a **headless owner** that serves attention and
the Hub only, opens no remote link, and exits after the last session ends.

Reason: sessions that Overlord launches through `latch create` with no viewer
otherwise have no owner unless Desktop runs with Remote Access on.

### How D1 is implemented

- `latch create`, `latch shell`, `latch run` and bare `latch` call
  `watchdog::owner::ensure_owner` after creating the session. When no process
  holds `~/.latch/conversation-gateway.lock`, it starts
  `latch __watchdog-owner` detached (`setsid`, no stdio but an owner-only log
  at `~/.latch/watchdog/headless.log`), so `latch create --json` returns at
  once.
- The headless owner takes the lock by building the Conversation Hub, writes
  `~/.latch/watchdog/headless.pid`, and runs the existing attention watcher
  and the watchdog runtime. It exits 10 s after the last running session
  ended (30 s grace after it starts) or on `SIGTERM`.
- `latch serve` (Desktop's gateway included) hosts the same runtime. When it
  finds a headless owner holding the lock (marker pid equals the lock-file
  pid), it sends that owner `SIGTERM` and takes the lock within 5 s.
- Every session creation (`engine::create`) sends the session id in one
  datagram to `~/.latch/watchdog/owner.sock`, so watching starts at creation;
  the runtime also rescans every 10 s.
- `latch stop` (`engine::stop`) sends `stop <session id>` on the same socket
  before it signals the session, so an exit Latch asked for is never reported
  as a crash.
- `attention.watchdog` in `~/.latch/config.toml`: `off` turns the runtime, the
  incident engine and the headless owner off and writes nothing; `shadow`
  (the default) records incidents without notifying; `on` also offers each
  incident's first alertable moment to notifiers.
- **Owner decision 2026-12-14: hand off on shutdown.** When `latch serve`
  shuts down cleanly (signal or parent loss) while sessions are running and
  the watchdog is not `off`, it starts the headless owner as its last act.
  Lock ordering: `serve()` drops the Conversation Hub (and with it the gateway
  lock) when the async runtime shuts down, waits for that to finish
  (`shutdown_timeout`), and only then calls `watchdog::owner::hand_off`. The
  new `latch __watchdog-owner` therefore starts after the lock is released,
  and in any case retries the lock for up to 3 s (`LOCK_WAIT`), so it never
  loses to a process that is still letting go. A serve restarting at once
  finds that owner holding the lock and takes it over exactly as before
  (marker pid equals lock-file pid, `SIGTERM`, within 5 s). No hand-off
  happens with no running session or with `attention.watchdog = "off"`.
- **Owner decision 2026-12-14: owner check on every command.** Every
  user-run `latch` command calls `watchdog::owner::ensure_owner_for_command`
  (before it, or after it for `resume` and `config`, which may change what the
  check sees). It returns at once in an owner process (`latch serve`, the
  headless owner), when the watchdog is `off`, or when a process holds the
  lock (one non-blocking `flock` probe, no delay for `latch list`). Only
  then does it ask whether any session is running (one `Stat` per session,
  at most 256) and start the headless owner, debounced by 3 s
  (`watchdog/headless.spawned`) so a burst of commands starts one. `__`
  internal commands and `latch serve` never run the check; `latch attention`
  runs it after it released the lock itself.

## latchd foreground field (D2, accepted)

The latchd `Stat` reply gains a read-only, optional field describing the PTY's
foreground process group, so an agent started inside a Latch shell can be
recognised. It is the only kernel change this mission makes for detection, and
it goes through the latchd security review. A session counts as an agent only
when the foreground executable is a known agent **and** the screen matches that
agent. Shell output alone never establishes it.

## Push without Desktop (D5, revised)

D5 was first accepted as out of scope, then reversed the same day. A Rust push
forwarder that the headless owner runs when Desktop is not forwarding **is in
scope** (objective coo:1513.69rs), because sessions launched by Overlord with
Desktop closed would otherwise never reach the phone. Exactly one forwarder runs
at a time. How it obtains the host credential is decided in that objective, not
here: see [`DECISION_HEADLESS_ATTENTION_FORWARDER.md`](DECISION_HEADLESS_ATTENTION_FORWARDER.md)
(lease, crate and not-enrolled behaviour implemented; macOS credential access
awaiting the owner).

The rest of Linux host parity (pairing, enrollment, relay supervision) stays
with [`PLAN_LINUX_REMOTE_HOST.md`](PLAN_LINUX_REMOTE_HOST.md).

## Timing thresholds (D9, accepted)

| Condition | Default |
| --- | --- |
| Connection problem becomes alertable | 60 s unresolved (at once if retries are exhausted) |
| Rate limit becomes alertable | a wait longer than 5 minutes (or manual action needed) |
| Possibly stalled advisory | off; 15 minutes when the owner turns it on |

Tune them after running in shadow mode, where incidents are recorded and nothing
is notified. They are `attention::Timing` fields. Urgency carries
alertability: a connection retry or a short rate limit opens at once as
`waiting` (status only) and is escalated to `action_required` by an `updated`
revision when its threshold passes; retries exhausted, a rate limit with no
reset time, and every other category open alertable. The timeline fixtures in
`fixtures/watchdog/` pin each threshold on a fake clock.

## Language (D10, accepted)

Screen rules are **English only** at launch. The coverage document must publish
that limit, with the supported agent versions and prompts, and a session outside
it reports `limited` coverage rather than looking watched.

## Assistants

- **D6, accepted:** Dot is reached through OpenAI Secure MCP Tunnel, not a
  Latch-operated relay.
- **D7, accepted:** there is no Muse product path.
- **D8, confirmed:** Dot is OpenAI dots, Muse is Meta's Muse agent and Grok Bot
  is xAI's Grok Bot. The owner has Dot and Muse accounts only. **Dot is the only
  assistant supported** in this mission. Muse and Grok Bot are not supported for
  now, and no destination kind names Grok Bot.

## Screen rule scope (owner decisions, 2026-12-14)

- **Alternate screen.** A Claude Code dialog on the alternate screen counts as a
  live prompt. The recorded Claude Code 2.1.221 runs its whole interface there,
  so a primary-screen-only rule would miss its permission, choice and usage-limit
  dialogs. Only the workspace-trust rules (both agents) and the Codex sign-in
  rule require the primary screen. A rule still needs structural evidence, and
  the runtime trusts it only when the foreground process is the agent.
- **Expired login.** A Claude turn that ended with "Login expired · Please run
  /login" is a sign-in blocker.

## Out of scope

Automatic approvals, retries, restarts, credential handling and terminals Latch
does not own. The watchdog cannot promise to find an invisible hang or to
deliver while the host sleeps.
