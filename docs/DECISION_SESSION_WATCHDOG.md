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
  dialogs. Only the Claude workspace-trust rule, the older Codex trust wording
  (`codex.project_trust`, "Do you trust the contents of this directory?") and
  the Codex sign-in rule require the primary screen. **W15:** Codex 0.177.3
  draws its startup views on the alternate screen (both captured live in W14),
  so the 0.177.3 trust wording (`codex.project_trust@2`, "Folder access / Trust
  this folder?") and the update prompt (`codex.update_prompt@1`) are read on
  either screen. A rule still needs structural evidence, and the runtime trusts
  it only when the foreground process is the agent.
- **Expired login.** A Claude turn that ended with "Login expired · Please run
  /login" is a sign-in blocker.

## Rule versions (W15)

A rule matches the bytes a live agent drew, not a description of them: W14's
D1 showed a rule written for an older Claude Code missing the current dialog.
Each rule carries a version (`<id>@<n>`, reported in every observation and in
`docs/WATCHDOG_COVERAGE.md`), bumped whenever what it accepts or reports
changes. A new version keeps accepting what the older one did, and the older
version's fixtures stay in the corpus as regression cases:
`claude.workspace_trust@2` (2.1.346 dialog; the earlier capture still
matches), `codex.project_trust@2` (0.177.3 "Folder access" dialog; the @1
synthetic fixtures still match), `claude.api_retry@2` and
`codex.stream_retry@2` (retries exhausted, below). W20 added
`codex.exit_error@1`. Claude Code 2.1.353 brought `claude.permission@2` and
`claude.choice@2` (dialogs held back by an unsent message),
`claude.login_required@2`, `claude.rate_limit@2` (result-row glyphs),
`claude.api_retry@3` (countdown in the activity row, give-up screen),
`claude.workspace_trust@3` ("Trust this folder?" heading) and
`claude.remote_control@1`, whose layout has not been captured. `scripts/synth-watchdog-vt.py`
keeps `RULE_VERSIONS` in step with the rules.

## Codex update prompt (W14 D6, W15)

Codex 0.177.3 can stop before the agent starts on a full-screen "Update
available … 1. Update now 2. Skip 3. Skip until next version" prompt that waits
for Enter or Esc. `codex.update_prompt@1` reads it as `needs_input`/`choice`, so
a session started from the phone or Desktop no longer sits on it silently.

Codex also has a supported setting that turns the check off:
`check_for_update_on_startup = false` in `~/.codex/config.toml`, or
`-c check_for_update_on_startup=false` on the command line. W14 recorded
`codex-trust-prompt-no-update-check` with that flag, and the update prompt did
not appear. **Recommendation, not implemented:** keep the rule either way (a
user's own config can leave the check on), and let the owner decide whether
Latch-hosted Codex sessions should pass the flag. That changes how Latch
launches agents, which W15 does not do; the cost is that a user who never runs
Codex outside Latch would not hear about updates.

## Progress evidence (W15)

The runtime reports `progress` (a `WatchChange`, not evidence of a blocker)
when any of these holds, at most once per 30 s per session
(`PROGRESS_INTERVAL`; the shortest stall threshold the preferences accept is
60 s):

- **Screen:** the screen changed outside the agent's own status row. The
  comparison is a hash of the visible rows with the status rows left out
  (Claude Code's spinner row "✻ … (… esc to interrupt)" and its ⎿ retry
  countdown; Codex's "• Working (… esc to interrupt)" row), so a spinner,
  elapsed-time counter or countdown redraw is not progress. A resize (new
  geometry) is not progress either.
- **Transcript:** the Conversation Hub's transcript gained or changed items (a
  count of item mutations; an overflow recovery counts as a change).
- **Foreground command:** in a session whose agent is declared, a process group
  other than the agent's holds the terminal's foreground on two reads in a row:
  a command the agent runs in the foreground, however quiet. Its name is never
  read beyond checking that it is not the agent itself.

Every signal is a hash comparison, a count or a process-group comparison; the
event carries only the signal's name. The engine feeds each to `progress()`,
which is what holds off the opt-in `possibly_stalled` advisory and resolves an
open one (`resumed`). Hub phase changes and cleared evidence remain progress
as before.

The return-to-shell rule (`agent_stopped`/`returned_to_shell`) is unchanged: it
still requires the Hub's `Working` phase at the moment the agent leaves the
foreground. Screen progress is **not** used as "confirmed work" there, because
the user typing `/exit` changes the screen too and would turn an ordinary quit
into an alert. "An error footer on screen" (plan §4) is read from W20 for
Codex, as its own observation rather than as "confirmed work" (below).

## Retries exhausted from the screen (W15)

`claude.api_retry@2` reports `retries_exhausted` when the countdown shows the
final attempt ("(attempt 10/10)"); `codex.stream_retry@2` when the status row
shows the final attempt ("Reconnecting… 5/5") or when Codex's last history cell
is its give-up error ("■ … exceeded retry limit, last status: 503 …"). The
engine already alerts on `retries_exhausted` at once. `claude.api_retry@3` reads
the same two states as captured from 2.1.353. **No live capture of
the older Claude form or the Codex screens exists:** the wording is the author's reading of each agent, the
fixtures are synthetic, and the coverage document marks them so. Claude Code's
error after the final attempt fails is still not told apart from an ordinary
failed turn on screen; Hub turn errors (below) cover that case where the Hub
observes the session.

## Conversation Hub turn errors (W15)

When the Hub reports that the newest turn ended in an error
(`TurnOutcome::Error`), the runtime reports structured evidence with key
`turn_error`. It carries only the error's class, from the connector's error
notice kind, in `request_kind`: `rate_limit` (shown as `rate_limited`/
`rate_limit` with no reset time, so action required), and `billing_error`,
`api_error` or `error` (shown as `connection_problem`/`retries_exhausted`: the
agent stopped trying). The error's message is never read. The evidence clears
when the next turn starts. No alert category was added.

## Codex error footer at return to shell (W20)

W15 left the error a shell-session Codex ended on unread: when it left the
foreground the watchdog reported only `Foreground { agent: None }`. From W20:

- **When.** Only when an agent the runtime identified in a shell session's
  foreground (executable plus screen signature) leaves it **and the shell's own
  process takes the terminal back**. The worker waits until `bytes_from_child`
  has been unchanged for 500 ms (the same distance as a confirming read), then
  reads the screen **once** with the agent's exit rule. If another job or the
  agent takes the foreground first, or 10 s pass, nothing is read. A shell
  session whose foreground never held a known agent is never read by it, so
  shell output alone still never marks a session as an agent.
- **What.** `codex.exit_error@1`, an exit rule (`RulePurpose::ExitError`,
  separate from the live blocker rules): on the primary screen, the last
  content row is the shell prompt at column 0; above it only blank rows and
  Codex's exit summary ("Token usage:", "To continue this session, run codex
  resume …"); above those, ending Codex's output, a ■ error cell at column 0
  (continuation rows indented) or a one-row `ERROR: ` line, with a blank row
  directly above (Codex separates cells by a blank row; a `cat` command line
  directly above does not match). An error cell with no known class, such as an
  interrupted turn, does not match; quoted text (indented inside an answer)
  and an error above a later successful turn do not either.
- **Evidence.** One screen observation, key `codex.exit_error`, with the rule,
  the agent and the error's class in `request_kind` only: `rate_limit` ("usage
  limit" or HTTP 429) → `rate_limited`/`rate_limit` with no reset time;
  `auth` (HTTP 401) → `sign_in_required`/`sign_in`; `retry_limit` ("exceeded
  retry limit"), `api_error` (another HTTP error status) and `fatal` (the
  `ERROR:` line) → `connection_problem`/`retries_exhausted`. No screen text and
  no screen hash. No category, kind or schema was added.
- **One failure, one incident.** The live screen evidence Codex showed before
  it ended (for example `codex.stream_retry` on the give-up cell) is held until
  the exit read and cleared after the exit evidence is reported, so the engine
  merges both into the incident already open instead of resolving it and
  opening a second. If the Hub reports a turn error (`turn_error`) for the
  session, the screen observation is not reported, and a turn error arriving
  later clears it: the Hub's structured class wins. (Today the Hub observes
  only sessions launched as an agent, which never return to a shell, so the
  two do not meet in practice.)
- **Clearing.** When an agent is identified in that session's foreground again,
  when the watch setting changes, when the session exits (`session_exited`)
  and when the runtime stops watching it.
- **Not read: the session's own exit.** When the agent is the session's own
  process (a launched Codex) and the session exits, the screen is not read: the
  engine resolves a session's evidence on exit, and the exit status already
  opens `agent_stopped`. Attaching a class to that incident would change the
  contract.
- **Unverified.** No Codex exit has been captured. The fixtures
  (`wd-codex-exit-error-*`) are synthetic, and the exit summary wording, the
  `ERROR:` line, the blank row above the error and the "unexpected status
  <code>" wording are the author's reading of Codex. To verify live: in a
  plain shell in Latch, run `codex`, end a turn on an error (no network, an
  invalid API key, or a used-up limit), quit with Ctrl+C, and record the screen
  after the shell prompt returns (`scripts/capture-vt.py`).

## Agent state reports (OSC 7501), evaluated in W15: future work

Codex 0.177.3 emits `OSC 7501 ; state=blocked:app=codex:kind=permission:id=startup/trust`
with its trust dialog and `…:kind=question:id=startup/update` with its update
prompt (both in the W14 captures). That is a structured "blocked" signal that
needs no screen text. Reading it is **not** implemented:

- `latch-term` already sees every OSC payload (`ModeState::apply_osc`, today
  used for the window title). Parsing 7501 there into a bounded, content-free
  value (state, `app`, `kind` from a closed set; `id` dropped or hashed) is a
  small change (about 50 lines) inside the crate.
- The watchdog reads a session only through latchd (`Stat`, text `Snapshot`).
  Getting the value to it needs a new public field on `latch-term`'s
  `ScreenModel` and an optional field on latchd's `Stat` reply (like the D2
  foreground field), each with protocol compatibility tests and the latchd
  security review. Both are outside W15's boundaries.
- Any program in the PTY can emit the sequence, so it would be paired with the
  agent identity exactly as screen rules are, and it must clear when the
  program leaves the state or exits.

Estimated cost: one objective, about 200 lines across `latch-term`, latchd's
protocol and the watchdog, plus the latchd security review.

## Out of scope

Automatic approvals, retries, restarts, credential handling and terminals Latch
does not own. The watchdog cannot promise to find an invisible hang or to
deliver while the host sleeps.
