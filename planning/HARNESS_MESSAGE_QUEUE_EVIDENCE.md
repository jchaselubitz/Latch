# Harness queue timing evidence

Captured 2026-12-15 for [the implementation plan](HARNESS_MESSAGE_QUEUE.md). The launch checkout was Latch `69eb956`. Provider trials used Claude Code `2.1.347` (Sonnet 5.5, low effort) and Codex CLI/app-server `0.177.3`. The bridge trial used the checkout's bridge source with its binary path set to local debug Latch CLI `0.2612151204.0` for the real inbox and sidecar verbs. Sibling reads were ChatKit `181fb10` and Overlord Mobile `e770e09`.

These extracts retain only test markers, payload shape, relative times, event type and aliased turns. The source observations were interactive PTY output, a development mod observing hooks, request indices and markers from `session.messages({as:"api"})`, provider transcript, Latch bridge sidecar, and Codex JSON-RPC. Model-authored tool commands and final replies are evidence of consumption. Row appends and acknowledgments have separate meanings. Asynchronous logging can reverse lines measured within a few milliseconds.

## Native Claude Code and isolated mod

Reproduce in a new interactive Claude session with an isolated working directory, a narrow tool list, and a mod observing prompt, tool, transcript, turn and streaming request hooks. Ask for two simultaneous Bash calls with short sleeps, then a Bash call printing `ZF_DEFAULT` unless a new follow-up changes the next action. Give each follow-up an independent synthetic marker and instruct the model to print it in its very next Bash action. The original task must omit the follow-up markers. Join the tool IDs to the batch callback and the turn/request index to the next model action.

### Terminal Enter and send-now

| Relative time | Native Enter run N1 |
| --- | --- |
| 0 ms | Request 0 lacked both follow-up markers. |
| 2,272 / 3,034 ms | Enter submitted `ZQ_NATIVE` then `ZQ_NATIVE2` during parallel Bash calls. |
| 9,055 ms | One main `PostToolBatch` contained both original call IDs. |
| 9,164 ms | Request 1 contained both markers. Native JSONL recorded two human-origin `queued_command` attachments in that order. |
| 10,334 ms | First post-batch Bash action used `ZQ_NATIVE2`. |
| 12,260 ms | N1 completed normally. |

The initial draft contained extra synthetic setup copy from a prior input attempt. It contained neither follow-up marker. In the send-now control, the PTY sent `Ctrl+X Ctrl+S`, the documented equivalent of `Ctrl+Enter`, with `ZQ_NOW` queued and two Bash calls running. The original main turn completed as `aborted`. The marker was present in request 0 of a new main turn and used by its first Bash action. A subsequent Bash task notification appeared. This verifies the abort/new-turn path on this run. The documented same-turn backgrounding branch remains unverified. In a separate Esc test, the original turn reported `aborted` and the already queued `ZQ_INTR` was used in the next turn.

### Detached batch submission, bounded await, and alternatives

Minimal batch-hook logic, omitting instrumentation and the synthetic tool matcher.

```ts
on('classic.PostToolBatch', ($, event, next) => {
  if (isSyntheticTestBatch(event)) {
    void $.prompt.submit({ text: probeText, asUser: true, wait: false })
  }
  return next(event)
})
```

| Relative time | Batch run B1 |
| --- | --- |
| 0 ms | Main batch callback saw both Bash results. |
| 33 ms | Logged invocation of detached `wait: false` for `ZQ_BATCH`. |
| 37 ms | Request 2 left without `ZQ_BATCH`. |
| 877 ms | First Bash action used the default path. |
| 961 ms | Batch hook ran for that additional Bash result. |
| 990 ms | Transcript appended plugin-origin `queued_command` with `ZQ_BATCH`. |
| 1,017 ms | Submission settled without a drop. |
| 1,021 ms | Request 3 contained `ZQ_BATCH`. |
| 2,044 ms | Model picked Bash with `ZQ_BATCH`. |

The invocation logger and request hook ran close together. The trace gives the outcome of detached dispatch and no internal enqueue timestamp. A second run with two detached submissions likewise missed the immediate request. They later entered the same later request with `ZQ_SECOND` attached ahead of `ZQ_MULTI` despite issuing the first call for `ZQ_MULTI` first in source order. The model chose `ZQ_MULTI`. Parallel asynchronous calls give no FIFO guarantee.

- **Awaited arm.** At +39 ms after a two-Bash batch, the hook called submit and awaited a race with a 1.3-second escape timer. The provider call rejected by +67 ms, before the timeout. The next request at +131 ms lacked `ZQ_WAIT` and the model took the default action. This build rejected the attempted synchronous dependency rather than hanging. A direct tool-hook invocation also rejected. The unchanged out-of-hook Latch polling path worked below.
- **Subagent.** A main Agent-tool boundary and the spawned agent's Bash boundary both appeared. The latter carried `agent_id` and its own request/turn sequence. The experimental main-directed submission appeared in main and was absent from the child request before and after the child's Bash. Filter `agent_id` on classic hooks and `agentId` on mod turns. This establishes scope. Concurrent terminal input made that run unsuitable as a production FIFO timing proof.
- **Alternative context.** The mod's attempt to return `additionalContext` with `ZQ_CONTEXT` did not show that marker in the immediately following request or Bash action. The runtime logged a failed `classic.PostToolBatch` hook and kept its previous result. The public classic hook contract documents next-request context, so this run does not disprove the command-hook form. That form supplies hook context. Generated `session.append` documents a plugin reminder with model/policy-dependent folding and possible deferral. It was inspected as a supported API and was not a replacement user-message test.
- **Drop controls.** A synthetic gate in the same mod did not catch its own detached in-turn submission, which was accepted and consumed. A delayed classic block in the separate bridge observer also let the prompt through. A separate observer's typed `prompt.submit` drop did block a delayed idle bridge submission, covered below.

Installed generated declarations came from the interactive mod's `.claude-plugin/types/claude-code/index.d.ts`. They expose `classic.PostToolBatch` with `tool_calls` and classic `agent_id`, `turn.step` with scope and request index, `session.append` observation with assigned UUID, and `prompt.submit` with `asUser`, optional `wait`, and `drop` result. `wait: false` is non-interrupting and may wait to start the next turn. No caller-supplied queue-item identity appears in the submit signature.

## Unchanged Claude bridge against the provider

Reproduce by loading the checkout's bridge and an observer mod in a second disposable Claude session, with the bridge's generated binary path pointed at the local CLI. Set a disposable `LATCH_HOME` and synthetic `LATCH_SESSION_ID`, create placeholder session metadata and use the real `__conversation-bridge hello/event/take` routes. Atomically put private inbox commands into the bridge's inbox. This exercises the bridge owner, timers, sidecar and provider with commands issued directly through the inbox.

| Relative time | Bridge timeline, initial main turn R1 |
| --- | --- |
| 0 ms | First Bash of two parallel calls began. |
| +0.51 to +0.53 s | Four item IDs acknowledged `queued`: `ZQ_HELD`, `ZQ_DELETE`, `ZQ_REALSTEER`, `ZQ_FIFO`. |
| +1.01 s | Withdraw of the second item acknowledged `accepted`. |
| +3.03 s | Queued Steer for the third item and expected R1 acknowledged `accepted`. Both tools were still running. This was the bridge's settle-timeout result. |
| +16.15 s | The provider appended plugin `queued_command` for `ZQ_REALSTEER`. R1 request 1 contained it and its next Bash action printed the marker. |
| +18.55 s | R1 closed normally. |
| +18.67 s | `ZQ_HELD` appeared as a plugin user prompt, starting R2. The model printed that marker. |
| +20.99 s | R2 closed. `ZQ_FIFO` appeared as a plugin user prompt and started R3. The model printed it. |
| Throughout | `ZQ_DELETE` had no observed prompt, attachment or model action. R1 continued through Steer. No phone was attached during this direct bridge test. |

**Same text, two owners.** The identical text `Reply only ZQ_IDENTICAL. Do not use any tools.` was held by the bridge under an item ID and separately submitted through terminal Enter during parallel tools. The terminal copy became a human `queued_command` attachment in the current turn. The model replied `ZQ_IDENTICAL`. After close, the bridge submitted its own same-text plugin user row, started a fresh turn and got a second `ZQ_IDENTICAL` reply. This exposes the false-settlement case for the Hub's text-first correlation. The direct bridge run establishes provider behavior, and the Hub consequence follows from source review.

**No-tool and delayed drop.** Two bridge items waited during a no-tool answer. After it completed, the first item (`ZQ_LATE2`) reached a separate observer's `prompt.submit` hook at +56 ms. The hook waited 2.6 seconds and returned a synthetic drop. No provider user row, model request containing `ZQ_LATE2`, or new turn was observed for that submission. The follower `ZQ_AFTERDROP` reached a new main turn about +4.9 seconds after the original close and obtained a reply. The bridge retained the original `queued` result, emitted no final refusal for that item, and later refused to withdraw it. The active FIFO continued. The native no-tool sequence around concurrent terminal input was inconclusive.

## Native Codex and app-server

During a live `sleep 18` call in a fresh Codex TUI, Tab submitted `Reply only CYR_NEXT. Do not use any tools.`. The TUI showed **Queued follow-up inputs** while the tool was active. It still showed the row after the tool completed and the model replied `CYR_FIRST`. Then the UI showed the queued message as the next submitted prompt and the model replied `CYR_NEXT`.

A separate ephemeral app-server thread used stdio and the actual server. Initial input asked the model to run `sleep 10`, then reply `CXR_DEFAULT` unless new guidance arrived. After the tool began, `turn/steer` with a stale expected ID failed. A second `turn/steer` with expected C1 returned C1. The tool completed, then the first subsequent model reply was `CXR_STEERED` on C1, followed by `turn/completed`. The client sent `turn/start` after that event. A distinct C2 started, replied `CXR_NEXT` without tools, and completed. There was no additional `turn/started` for valid steer. User items used server IDs distinct from the supplied `clientUserMessageId`. Stable end-to-end ID echo and replay guarantees remain unverified.

A second app-server thread exercised the dangerous case directly. While a `sleep 10` tool ran on D1, a client called `turn/start` with text requesting `CXR_ACTIVE_START`. The server returned the existing D1 ID with `status=inProgress`. The new user item and model reply `CXR_ACTIVE_START` both belonged to D1. No fresh turn separated them. Treat a bare `turn/start` issued from a stale idle observation as a steer risk. Codex host Queue requires arbitration with terminal starts or a verified atomic fresh-turn primitive.

### Private host queue

The `coo:1525.v83z` checkout built from `69eb956` plus the objective changes ran a real Codex CLI and app-server pair at `0.177.3` through the Latch terminal and loopback conversation gateway. A WebSocket client exercised the phone protocol using an Interact grant. Each session used an isolated Latch home and a synthetic working directory.

| Action | Provider and Latch evidence |
| --- | --- |
| Queue three rows during the terminal's T1 tool call, withdraw Q3, then disconnect | The gateway returned distinct item IDs for Q1 and Q2, which had identical text. Q3 transitioned from held to withdrawn. No handoff had started when the client disconnected. |
| Let the host release Q1 and Q2 | After T1 completed, Q1 claimed a handoff and bound to user row U2 on fresh turn T2. After T2 completed, Q2 bound to U3 on fresh turn T3. Both model replies were `LQ_DUP`. The withdrawn marker never appeared. |
| Reconnect and inspect the terminal | The terminal preview still contained the unsubmitted draft after T2 and T3. The provider journal had no user input for that draft. |
| Steer Q4 during T4 | An earlier turn ID was refused. The current turn ID was accepted. U5 and the model reply `LQ_STEER` appeared in T4. The provider used the stored queued text even though the mutation carried different text. The queue item stayed uncertain because the steer response supplied a turn ID without a proven user-row mapping. |

Rust tests cover terminal start contention, request blocking, withdrawal versus handoff, stale steering, and owner loss. The live trial used the conversation gateway and terminal UI. The Latch iOS app and the cross-harness acceptance matrix remain with the later mission objectives.

Installed declarations from `codex app-server generate-ts --experimental` require `expectedTurnId` on steer, accept optional `clientUserMessageId` on start/steer, and document fields ignored when input goes into an already-active turn. No expected-idle precondition appears on start.

## Remaining verification

These are single-version, disposable native provider trials and source review. Mobile end-to-end playback, every send-now/backgrounding branch, approval races, arbitrary plugins, exactly-once identity across receipts and transcript forks, host restart recovery and older-version behavior remain for acceptance. The initial sandboxed model attempts hit provider proxy denial and could not write the default Claude transcript. The recorded live results came from fresh authorized native sessions with normal sign-in.

References checked 2026-12-15 are [Claude interactive queue and send-now](https://code.claude.com/docs/en/interactive-mode#queue-messages-while-claude-works), [Claude PostToolBatch](https://code.claude.com/docs/en/hooks#posttoolbatch), [Claude mod API](https://code.claude.com/docs/en/plugins/mods/reference), [Codex App Server](https://learn.chatgpt.com/docs/app-server), and [Codex Remote Queue versus Steer](https://developers.openai.com/blog/mastering-codex-remote-for-engineering).

## Claude bridge v7 implementation check

Objective `coo:1525.90v3` used Claude Code 2.1.347 with Sonnet at low effort in a fresh empty directory. The working checkout was based on `69eb956` with the shared queue foundation and the v7 bridge edits applied. Commands entered through the real local bridge inbox. A separate local mod captured synthetic markers in request inputs and model-authored Bash calls. A phone was not attached.

| Relative to the first main turn start | Live v7 result |
| --- | --- |
| +2.01–2.06 s | Four item IDs entered the bridge FIFO while two Bash calls were running. They requested a synthetic drop, text to withdraw, explicit Steer and a regular follow-up, in that order. |
| +2.51–2.53 s | The second ID was withdrawn. The third ID moved to handoff pending through explicit Steer aimed at the active turn. |
| First request after both Bash calls | Request 1 contained only the Steer marker among the four submissions. The next model-authored Bash call used that marker in the original turn. |
| +21.35–24.61 s | The original turn closed. The first FIFO item moved from handoff pending to uncertain, then the provider returned a synthetic late refusal and the same ID became refused. Its marker appeared in no observed model request or tool call. |
| +25.10 s onward | The regular follow-up entered a distinct main turn. Request 0 included its marker and the model used it in a Bash call. The withdrawn marker never appeared. |

**Automatic next-batch release remains disabled.** The earlier batch-hook trial missed the first eligible request when detached and rejected when awaited. The v7 trial verified explicit Steer and automatic turn-end release. Claude's submission result still lacks a source row ID, so a successful handoff can remain uncertain in Latch even when this test's model trace proves consumption. Text equality cannot settle a v7 queue row.

The Rust conversation suite passed 163 tests, with 3 opt-in fixtures skipped. The Claude plugin suite passed 18 tests offline. One permission re-run test timed out in both the baseline and the v7 run with the same installed test engine.

## Combined Latch client acceptance

Objective `coo:1525.8652` used Latch `0.2612151559.0`, checkout HEAD
`69eb95687260c415f40b35f5d7c62fe8162153a2` with the mission changes
applied locally, Claude Code `2.1.347` (Sonnet, low effort), and Codex
CLI and private app-server `0.177.3`. The final host binary SHA-256 was
`a2e099ea0cf379f8bb8f572685ff39f258004a127ad360304cf936d4bf6a4838`.
The client used the production Swift
socket, store and ChatKit adapter with ChatKit `1.2.0` at
`eb90efeb0b46d07933e3ecc12b85c65416e78c9d`. The gateway used an
Interact-scoped loopback connection with separate host homes and synthetic
sessions. The older-host comparison used the installed Latch `0.2612151204.0`.
All IDs below are aliases, and the marker strings are synthetic.

| Case | Evidence |
| --- | --- |
| Claude parallel tools and timing | Swift showed five distinct waiting rows. Claude main turn C1 ran two parallel Bash calls. C1 request 1 acquired the explicit Steer marker as a single `queued_command` attachment, and the assistant replied `LQE_STEER`. The ordinary queue first entered C2, after C1 closed. The unsupported automatic next-batch path remains gated off. |
| Codex timing and terminal coexistence | Codex T1 consumed `LQE_STEER` in T1. The next three items entered fresh turns T2, T3 and T4. Independent gateway and TUI playback produced two distinct provider user rows for equal messages and preserved an unsubmitted terminal draft throughout both deliveries. A stale expected turn was refused at the gateway. |
| Duplicate text, Edit and Delete | The Swift client verified one waiting row per ID on each harness. Edit withdrew the original and restored its text to the draft. Resubmission created a fresh tail ID. Delete withdrew only its target. The two providers each consumed `LQE_DUP`, `LQE_DUP`, `LQE_EDIT_NEW` in that order on three fresh, no-tool turns. Neither the old draft nor the deleted marker reached either provider. |
| Disconnect and reconnect | The client disconnected after the host recorded the Steer handoff. The ordinary FIFO continued on the Mac. Reconnect retained the original IDs and their current state. A separate Codex run disconnected with one held item and stopped its disposable session. Reconnect showed the same ID as refused with its unsent text, and the provider journal contained only the original input. |
| Pending request | Claude surfaced a real `AskUserQuestion` request while an existing item was held. No handoff began while the question was open. A stale answer was refused. Terminal resolution let the main turn finish, then the model consumed the held text on a fresh turn. |
| Claude Stop, replay and late refusal | The patched bridge kept two items held after the actual aborted main close. A new terminal prompt resumed the session. A synthetic plugin drop took one item from pending to uncertain to refused on its original ID, with no corresponding provider input. The survivor appeared once as provider input and produced one `LQE_SURVIVOR` response. Repeating the survivor's operation ID returned the original item ID. A stale operation epoch was rejected. |
| Claude subagent scope | The provider launched a background child even when asked for a foreground agent. While the child was running, the initial main loop closed and then the FIFO claimed its item before the child stop event. The subsequent model reply contained the FIFO marker. This covers the main-close boundary in the presence of a child. The foreground-child case remains unverified live. |
| Older-host fallback | The current Swift adapter showed the Codex follow-up on the device while the installed older Latch host was working. After the active turn closed, the item drained and the model replied `LQE_FALLBACK` on a distinct turn. |

Two regressions surfaced. The Hub could use an accepted owned Steer receipt as
a legacy text-match candidate, overwriting an uncertain row with the next
equal-text provider row. The Hub now limits text matching to submitted and
queued legacy rows. A regression test checks that an equal-text provider row
keeps its own identity and the Steer row retains its uncertainty.

After an interrupted Claude turn, the live provider declined automatic
submissions with “the session was stopped and nobody has sent input since.”
The bridge now keeps the FIFO editable after Stop and reopens automatic release
after a new main turn starts and closes. The plugin test checks that a
withdrawal still wins during this pause.

After both fixes, the real Codex journal showed one Steer on the original turn
and distinct provider user-row IDs for all three FIFO items. The Swift client
still showed one checking row for Steer. With Claude, the native transcript
recorded one Steer attachment and three fresh provider user rows. Four model
replies confirmed consumption in the expected order, while the Swift client
still showed checking for all four bridge handoffs. Queue acceptance, provider
consumption and source-confirmed reconciliation are separate observations.

The Rust conversation suite passed 165 tests and left three opt-in tests
ignored. Two focused Rust private-owner tests passed, including request
blocking and terminal-start contention. The two Swift queue suites passed 33
tests. The Claude plugin suite passed 18 tests, including the amended Stop
case. Its existing permission re-run timeout recurred.

The isolated iOS 27.2 build compiled with a temporary debug entry point that
opened the real Latch conversation screen against the loopback gateway.
It reproduced the Codex Steer reconciliation bug. The production Swift
client completed the post-fix checks with both providers. CoreSimulator
timed out obtaining the test app's container during both post-fix reruns,
including after restarting the disposable device. Full simulator playback
remains unverified.

Live coverage remains incomplete for Codex approval resolution and the exact
terminal-start race, foreground nested agents, two phones competing at the
handoff boundary, abrupt Claude bridge death and restart, reverse-version
pairing, and production transport. The acceptance run did not cover VoiceOver,
Dynamic Type, small-screen layout or keyboard interactions. This work was
tested locally. Overlord Mobile adoption and production rollout remain
separate.

### Coordinator checkpoint and added mobile checks

The review included the two additional acceptance checks attached to the
mission from `coo:1505.4dnh`. The app previously ignored an immediate
adapter refusal. Latch now presents an explanation when late Send, Steer,
or Stop is refused, including when the displayed conversation epoch changed.
The adapter checks verified that these taps dispatch nothing, retain the
draft and staged file, and never turn Send into Queue. If a staged file
finishes uploading after the agent becomes busy, the draft and file remain
staged and the feedback asks the person to wait for readiness. Steer copy
describes the action without promising the exact request that consumes it.

An AppModel reconnect test narrowed the device from Control to Observe with a
phone-held message and then granted Interact. The old draft and held text
stayed cleared, and a fresh ready snapshot triggered no send. A separate
store test kept eligible phone-held text through busy, pending approval,
and transport reconnect, then sent it once when the connection was ready.
All 36 focused Swift tests passed. The full Swift package suite then passed
564 tests, with one opt-in benchmark skipped. These checks cover app state and
adapter decisions using test connections. The final iOS Simulator build retry
ran out of disk while compiling ChatKit. Full on-device and accessibility
playback remain unverified.


## Codex 0.178.0 qualification

On 2026-12-17, a local trial build changed only the temporary version gate to
`codex-cli 0.178.0`; the shipped gate was unchanged during these trials. A real
Codex 0.178.0 terminal and private app-server ran through Latch's loopback
conversation gateway with an Interact grant, isolated Latch and Codex homes,
and synthetic directories. Provider journal events and gateway receipts are
separate observations; each row below describes the observed run, not a general
exactly-once guarantee.

| Required case | Result and evidence |
| --- | --- |
| Busy send | **Pass.** The gateway reported `queued` and a distinct item ID during T1. After T1 `turn/completed`, its handoff began, a fresh T2 started, and its provider user item was bound to that ID. |
| FIFO | **Pass.** Two equal-text items received distinct IDs and, after T1, each was delivered in enqueue order on distinct T2 and T3; both replies were observed. A disconnected client did not stop release. |
| Open request | **Pass.** A real command approval opened after an item was held. While open, its sole queue record was `Held` and no corresponding provider user item existed. Terminal approval resolved it; its provider input then appeared. |
| Withdraw and steer | **Pass.** A third held item was withdrawn and absent from provider input. On a later turn, stale expected-turn steer was refused; current-turn steer was accepted and its stored text appeared in that same turn. The queue record remained `Uncertain`, since steer did not prove a source-row mapping. |
| Terminal input during delivery | **Pass.** After the queued item's `HandoffPending`, a terminal prompt was typed and submitted. The queued item bound to one provider user row on T2, followed by one terminal user row on T2; Codex treated Enter as in-turn input and replied to the terminal instruction. A separate trial preserved an unsubmitted terminal draft through two queue deliveries. The contention probe initially waited for an unnecessary third turn and was stopped after the two-row event order was inspected. |
| Interrupted turn | **Pass.** Escape interrupted a running command with an item held; the item appeared once on the subsequent provider turn and received the expected reply. |
| Owner loss | **Pass.** Stopping the isolated session while a message was held yielded the same ID and unsent text as `refused` on reconnect; the provider journal contained zero copies. This exercises loss before handoff, not every possible loss during an uncertain handoff. |
| Idle send | **Pass.** The gateway accepted an idle send and the provider recorded its input and reply. |
| Queue disabled control | **Pass.** With the unchanged 0.177.3-only gate and Codex 0.178.0, the busy state advertised `sendMessage.enabled=false` with `agent is working`; a direct gateway send was refused as `action is not currently available`, with no marker in the terminal during the observation. This is the gateway control, not a phone-side queue trial. |

These are finite live trials on this installed version, not qualification of
newer versions. The temporary probe used a short socket alias to the isolated
scratch home. At that point the regular queue admitted 0.177.3 and 0.178.0.
Later releases are checked by `scripts/qualify-codex-queue.py`, which repeats
these cases; see [the qualification guide](../docs/CODEX_QUEUE_QUALIFICATION.md).

## Codex 0.179.0 qualification

On 2026-12-20 the real 0.179.0 terminal and private server passed
[all ten loopback gateway cases](codex-qualification/0.179.0.json) on macOS
before the version was listed. The trial used the guide's version shim and
omitted Git dirty-state detection in the shared checkout. The rebuilt host
then ran the launch checks below with each release's actual version.

### Launch settings

The [0.179.0 frozen fields](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/utils/cli/src/legacy_fields.rs)
include all five keys and the direct fallback's `hooks.SessionStart`.
The [TUI](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/tui/src/app_server_session.rs)
can send model, approval policy and sandbox through `thread/start`.
The private server has no equivalent dedicated flags for developer
instructions or reasoning effort. Latch keeps those two session overrides
without writing user configuration or taking over thread creation.

The [CLI parser](https://github.com/openai/codex/blob/rust-v0.179.0/codex-rs/utils/cli/src/config_override.rs)
checks nested values as well as dotted paths. Latch exercises it via
`completion bash` with output discarded before starting the private server.
The 0.177.3 `app-server --print-startup-config` probe accepted an unknown
nested field. CLI validation rejected it on all three releases.

| Hosted observation | 0.177.3 | 0.178.0 | 0.179.0 |
| --- | --- | --- | --- |
| `config/read` returned the orientation and low effort. The rollout included the marker in a developer message. | Pass | Pass | Pass |
| With conflicting defaults of gpt-6.3-astra, on-request and workspace-write, the turn recorded gpt-6.1-sol, low, never and read-only. | Pass | Pass | Pass |
| Scratch write under read-only | No command observed | No command observed | Denied by sandbox, exit 1 |
| With never and read-only defaults, `-a on-request -s workspace-write` allowed a scratch write. The terminal and gateway showed a pending approval for elevated `pwd`. | Pass | Pass | Pass |
| No deprecation warning in terminal output or private server stderr. Unknown nested override refused. | Pass | Pass | Pass |

The approval probes stopped at the prompt. The queue check separately
verified release after approval on 0.179.0. Server defaults came from
`config/read` and effective settings from the rollout's `turn_context`.
