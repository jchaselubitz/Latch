# Watchdog release verification (W14)

Mission coo:1513, objective W14 (coo:1513.ckv5). Branch
`mission/coo-1513-attention-watchdog`. Run on 2026-12-14 on the owner's Mac
(macOS 27.2.1, Apple M1 Pro, 8 cores, 32 GB) from an agent session, with
Claude Code 2.1.346 and Codex CLI 0.177.3 installed.

This report checks the ten scenarios of the product spec's "Release
acceptance" against plan sections 13 and 14. Every result carries one of
these labels:

- **Simulated:** automated tests or scripted fake agents on this Mac, using
  the real `latch`, `latchd`, gateway, store and delivery code.
- **Live Mac:** a real Claude Code or Codex session on this Mac.
- **Physical phone:** a real iPhone with APNs.
- **Untested:** not run, with the reason.

**Live Mac results are limited to one approved run** (see [Live Mac run,
2026-12-14](#live-mac-run-2026-12-14)): the owner approved and watched it.
No Physical phone result exists. Physical-phone runs need the owner, a
deployed control plane and a phone build. Live sends to an assistant need
the owner's yes for each send, and none was given. Each scenario below lists its untested cases, and
[Owner runs still needed](#owner-runs-still-needed) gives the exact steps.

## Recommendation: narrow

Ship the branch with the watchdog in its default `shadow` mode: incidents are
recorded, and the inbox in the CLI, Desktop, Mobile and MCP is readable.
Hold mode `on` (phone pushes, Desktop banners, webhooks and Dot delivery)
until the owner runs in [Owner runs still needed](#owner-runs-still-needed)
pass. Reasons:

1. **Simulated, it works.** All suites pass, except known failures and one
   test defect found and fixed here. In simulation, one incident agrees
   across the gateway, the JSON CLI, MCP, a local stream and a webhook, from
   opening through a metadata-only agent's acknowledgement to resolution.
   Scripted prompts are detected well inside 5 s (p95 2.5 s). The owner's
   idle cost stays small at 32 sessions.
2. **The defining prompt had drifted, and is fixed but not re-run live.**
   Live on the owner's Mac, Claude Code 2.1.346 draws a new trust dialog
   that `claude.workspace_trust@1` did not match: 20 of 20 live runs opened
   no incident (D1). The rule is now `@2`. Replaying the captured live bytes
   through the real daemon and watchdog detects 20 of 20 (p95 0.61 s), but
   no fresh live run has followed the fix. Codex sessions that Latch hosts
   wait on an update prompt that no rule reads (D6). Eight of the eleven
   blocker rules still have only synthetic fixtures, and coverage still reports
   "full" for them.
3. **The phone path cannot run in production yet.** Production lacks the
   control plane on this branch (migration 0008, `incidentId`,
   `/v1/attention-credentials`), and it has never delivered to a physical
   phone.
4. **The Dot route has never been tested live with the adapter.** W2
   checked the protocol with a probe, not the shipped adapter, and the
   bearer-token question through the tunnel is still open.

Shadow mode only writes to the local store, which is bounded and holds no
captured content. That is why releasing it is low risk. Moving to `on` is a
config change (`latch config attention.watchdog on`) once the live runs
pass.

## Defects found in this objective

| # | Defect | Severity | Status |
| --- | --- | --- | --- |
| D1 | **Confirmed live.** Claude Code 2.1.346's trust dialog ("Accessing workspace: … ❯ No, exit / Yes, I trust this folder · enter to confirm · esc to cancel") is unnumbered, lists "No" first and has a lowercase footer. `claude.workspace_trust@1` required numbered options with "Yes" first, so 20 of 20 live runs opened no incident. | High: the defining scenario did not alert on the current Claude Code | **Fixed** as `claude.workspace_trust@2`, which accepts both dialogs and requires the "Accessing workspace:" heading for the unnumbered one. Captured fixture `claude-code-trust-prompt-unnumbered` (2.1.346). All rule negatives and the followed-by-content property still pass. Replaying the live bytes end to end: 20 of 20 detected, p50 0.57 s, p95 0.61 s. Not yet re-run against the live agent (owner run L1). |
| D2 | `latch attention list --json` did not report that no watchdog owner was running, or that incidents had been refused at the 200-open limit. The human output did, so Desktop and Mobile inboxes could not warn about either. | Medium | **Fixed.** Optional `health` block (`ownerRunning`, `refusedOpen`, `openLimit`) on `latch.attention.list/1`, filled by the engine for the CLI, gateway and MCP. Desktop shows both warnings. Tests: `list_json_reports_a_missing_owner_and_incidents_refused_at_the_open_limit`, `testAMissingOwnerAndRefusedIncidentsAreWarned`, and the cross-surface test checks `health` on all three surfaces. Mobile decodes the field but does not show it yet. |
| D3 | `watchdog_runtime::shell_output_alone_never_marks_a_session_as_an_agent` failed on every macOS run. It copies `/bin/cat` to a file named `claude`, and macOS kills a copied system binary at launch (SIGKILL, launch constraints). This is a test defect, not a product one: W5 ran only on Linux. | Low (test only) | **Fixed.** On macOS the copy gets an ad-hoc signature. Passes. |
| D4 | No fixed version 2 vector proved that a payload sealed on the Mac opens on the phone with `v` 2. | Low | **Fixed.** `interop::INCIDENT_V2_WIRE` was sealed once by CryptoKit (`HPKE.Sender`). Rust opens it to the exact plaintext and checks that `v` 3 is refused. Swift `testOpensTheVersion2IncidentVectorAndRefusesVersion3` opens it and refuses `v` 3. |
| D6 | Codex 0.177.3 shows a full-screen "Update available … 1. Update now 2. Skip 3. Skip until next version · enter continue · esc skip" prompt before the agent starts. It waits for input, and no rule covers it. In 5 live runs the session sat on it with no incident. | Medium: a session started from the phone or Desktop sits silently until someone attaches | **Addressed in W15 (commit COMMIT_W15), not re-run live.** New rule `codex.update_prompt@1` reads the captured screen as `needs_input`/`choice` (on the alternate screen, where 0.177.3 draws it). The captured bytes, replayed by a fake `codex` through the real daemon, runtime and incident engine, open exactly one incident; the quoted, shell-cat and stale negatives open none (`the_captured_codex_update_prompt_opens_one_incident_end_to_end_and_its_negatives_none`). Codex's supported `check_for_update_on_startup = false` setting turns the prompt off; passing it for Latch-hosted sessions is left to the owner (see `docs/DECISION_SESSION_WATCHDOG.md`). Owner run L5 still owed. |
| D7 | On the owner's Mac, `~/.claude.json` and `~/.codex/config.toml` both trust `/` and `~/Development`, so no folder ever shows a trust dialog. This explains W9's "no incident" (together with D1). | Info | **Worked around** with the owner's approval: both trust entries were removed for the live run and restored afterwards. |
| D8 | Codex sessions that Latch hosts (through its private app-server) never show the folder-trust dialog. A plain `codex` in a fresh git repository does show the new 0.177.3 dialog ("Folder access / Trust this folder? 1. Trust and continue …"), and `codex.project_trust` does not read that wording. | Low: such a launch is reachable only when Codex is started with arguments other than `-c`/`-m`, which Latch does not host | **Addressed in W15 (commit COMMIT_W15).** `codex.project_trust@2` reads the captured 0.177.3 dialog (alternate screen, "Trust and continue", "enter continue" footer); the @1 wording and its synthetic fixtures still match. OSC 7501 was evaluated and recorded as future work: carrying it to the watchdog needs a `latch-term` public field and a latchd `Stat` field (`docs/DECISION_SESSION_WATCHDOG.md`). |
| D5 | The harness's fake `codex` delays its first paint by 3 s, because Latch first starts `codex app-server` with a 3 s deadline (`observer/codex.rs`) and the fake script ignores that. | None (harness only) | Recorded. Paint-to-incident is measured from the paint, so the number is unaffected. |

Known failures that predate this work were checked and not fixed:

- Control plane: the Postgres suite (including `keeps one push token per
  device…`) was skipped, because no `TEST_DATABASE_URL` is set on this Mac.
- Mobile simulator: ConversationStore file protection and the KeyEncodingMode
  ⌃K test. Not re-run here; the iOS simulator suite was not run.
- Linux root containers only: `unreadable_directory_is_a_stable_error` and
  `surviving_git_excludes_…`. Both pass on macOS.
- `output_after_the_boundary_is_relayed_byte_for_byte` is intermittent. It
  passed in both runs here.

## Simulated suites (step 1)

All on this Mac. Rust uses a debug build unless noted.

| Suite | Result |
| --- | --- |
| `cargo fmt --check`, `cargo clippy --workspace --all-targets -D warnings` | pass |
| `latch` lib (unit) | 664 pass, 3 ignored (includes the new list-health and v2-vector tests) |
| `attention_contract` (schemas, examples, generated types) | 6 pass |
| `attention_engine` (25 timeline fixtures on a fake clock, store, bounds) | 24 pass |
| `attention_cli` (real `latchd`, headless owner, gateway takeover) | 8 pass |
| `attention_mcp` (stdio and loopback HTTP, grants) | 4 pass |
| `attention_delivery` (webhook, local stream, backoff, revocation) | 16 pass |
| `attention_dot` (MCP Events subscription and delivery) | 15 pass |
| `attention_cross_surface` (**new**, scenario 8) | 1 pass (passed on every run here) |
| `watchdog_rules` (75 synthetic and 11 captured VT fixtures, chunking, property test, <1 ms evaluation) | 6 pass |
| `watchdog_runtime` (real `latchd`, passive observation, owner, headless push) | 12 pass, 1 ignored (the cost measurement). It passes only after the D3 fix; before the fix, 1 test failed on every run. After the D1 fix, one run timed out waiting for the fake agent to paint (load average about 20). Two re-runs passed 12 of 12. |
| `latchd_kernel_e2e`, `security` | 19 pass; 1 pass |
| `latchd` unit, `security`, `session` | 24 + 14 + 22 pass. `a_slow_surface_is_evicted_within_its_bound_and_the_child_continues` failed once at load average 176 (known flake) and passed 14/14 on re-run. |
| `latch-term`, `latch-remote`, `latch_transport` | 37 + 15 + 19 pass |
| Attention, remote-access and mobile generators `--check`; `check-boundaries.sh`; `check-remote-link-contract.sh` | pass |
| Control plane: typecheck, build, `npm test` (memory store) | 62 pass, 0 fail; the Postgres suite was skipped (no database) |
| Web SDK packages: build, typecheck, test | pass (21 tests) |
| Desktop `swift test` | 136 pass, 0 fail |
| Mobile `swift test` (macOS: TerminalEmulator, LatchTransportNative, LatchNotificationKit, LatchMobileKit, LatchChatAdapter) | 551 pass, 1 skipped, 0 fail |
| Mobile iOS simulator suite | **Untested here.** W10 ran it with the two known failures. |

## Scenario 1: static trust prompt, no transcript or viewer

| Label | Result |
| --- | --- |
| Simulated | **Pass.** A scripted agent paints the captured Claude Code trust screen with no viewer attached. The headless owner opens one `needs_input`/`workspace_trust` incident, and "answering" (the script clears the screen) resolves it as `answered` on every surface (`attention_cross_surface`). `a_blocked_session_with_only_the_headless_owner_sends_exactly_one_sealed_push` sends exactly one sealed request to a fake control plane with Desktop closed. The phone extension opens v1 and v2 payloads and the fixed v2 vector (Mobile tests). Navigation and "Cleared" on a resolved tap pass in the Desktop and Mobile tests. |
| Simulated measurement | `watchdog_latency.py`, 20 runs per agent, release build, fresh `/tmp` folder each run, no viewer. Claude screen (captured fixture): paint to incident p50 **0.55 s**, p95 **2.52 s**, max 2.57 s, 0 missed of 20. Codex screen (synthetic `wd-codex-trust`): p50 **2.39 s**, p95 **2.44 s**, max 2.44 s, 0 missed. The first run includes the headless owner's cold start. Claude's distribution is bimodal: 16 of 20 runs took about 0.55 s (two reads 500 ms apart after the paint) and 4 took about 2.5 s (confirmation waited for the 2 s candidate tick). Every Codex run took about 2.4 s; the harness's fake `codex` has no app-server (D5), so the 2 s tick may be what confirms it. Launch to incident for Codex (5.5 s) includes the 3 s app-server wait of D5 and is not a product number. In the cross-surface test, answering to resolution took 2.3 s. |
| Live Mac | **Failed, then fixed (D1).** With trust entries in place (D7), 20 live Claude Code runs reached the input screen with no false alerts. With the trust entries removed, 20 of 20 live runs showed the 2.1.346 trust dialog and **none** opened an incident under rule `@1`. After the fix (`@2`), replaying the captured live bytes end to end gives 20 of 20 detected, paint to incident p50 0.57 s, p95 0.61 s, max 2.43 s. A fresh live run after the fix is still owed (L1). Codex hosted by Latch shows no trust dialog (D8). 5 live runs stopped on the update prompt instead, with no incident (D6). |
| Physical phone | **Untested** (owner run P1): one alert with the app backgrounded and the phone locked, navigation, clearance after answering on the Mac. |

## Scenario 2: permission prompt via connector and screen

| Label | Result |
| --- | --- |
| Simulated | **Pass.** `permission-prompt-one-incident` and `permission-request-replaced` timelines; `one_identity_per_blocker_across_repeated_observations`; `hub_requests_are_structured_evidence_and_clear_when_resolved`; `viewers_attaching_and_detaching_do_not_disturb_the_observation`; `an_owner_restart_rechecks_and_reports_the_same_prompt_again` (one incident, no second alert); `one_incident_is_one_entry_per_device_across_redraw_reconnect_and_restart`; `a_second_distinct_incident_is_a_second_entry`. Resize: the rules hold at 80x24, 100x30 and 200x50, and against byte chunking. |
| Live Mac | **Untested** (owner run L2). `claude.permission` and `codex.approval` have synthetic fixtures only. |
| Physical phone | **Untested.** |

## Scenario 3: outage, retry loop, exhausted retries, login, rate limits

| Label | Result |
| --- | --- |
| Simulated | **Pass** on fake-clock timelines. `connection-short-outage`: no alert. `connection-sustained-retry`: waiting, then action_required at 60 s, cleared on recovery. `connection-retries-exhausted`: alerts at once. `sign-in-expired-login`: alerts at once. `rate-limit-short`: status only. `rate-limit-long`, `rate-limit-manual` and `rate-limit-overrun`: alert. |
| Live Mac | **Untested.** Connection retry, expired login and rate limit are hard to produce on demand. Mark them simulated only unless the owner hits one during the shadow-mode hour (owner run L4). **W15:** the screen rules now report retries exhausted on the final attempt (`claude.api_retry@2` "attempt 10/10", `codex.stream_retry@2` "5/5") and on Codex's give-up error cell, and a Hub turn that ends in an error is structured evidence (key `turn_error`, error class only). The screen wording rests on **synthetic fixtures only** and is unverified against a real agent; Claude Code's error after its final attempt is still not told apart from an ordinary failed turn on screen. |
| Physical phone | **Untested.** |

## Scenario 4: crash, clean exit, user stop, return to shell

| Label | Result |
| --- | --- |
| Simulated | **Pass.** Timelines `agent-crash`, `agent-crash-hub-first`, `agent-crash-expires` (24 h), `agent-clean-exit`, `agent-user-stop` and `agent-returned-to-shell`. `a_stop_through_latch_is_announced_before_the_exit`. The latchd foreground probe tests cover the return to the shell and Ctrl-C. Completion alerts keep the legacy path in mode `on` only (`mode_on_keeps_only_completions_on_the_legacy_path`), so there is no duplicate completion. |
| Live Mac | **Untested** (owner run L3: kill -9, `/exit`, `latch stop`, quit to the shell, for each agent). |
| Physical phone | **Untested.** |

## Scenario 5: quoted prompts, stale scrollback, idle shells, quiet builds, stalls

| Label | Result |
| --- | --- |
| Simulated | **Pass.** Every rule has quoted, shell-cat and stale negatives. The shared negatives (idle shell, quiet build, spinners, pagers, captured shell output) never match. `text_alone_never_matches` and the property test (no rule matches once any row follows the prompt) pass. Timelines `quoted-prompt`, `idle-shell`, `quiet-build`, `stall-off`, `stall-on` and `stall-superseded`: only `stall-on` (opt-in) opens an advisory. |
| Live Mac | **Untested** (owner run L4: an hour of ordinary use per agent in shadow mode, counting false and missed incidents). |
| Known limit | **W15:** the runtime now reports progress (screen changed outside the agent's status row, Hub transcript growth, a command holding the foreground), and the engine's stall advisory rests on it: timelines `stall-progress-continues` (40 minutes of progress, no advisory) and `stall-output-stops` (advisory 15 minutes after the last progress, resolved by the next). A turn that is healthy but changes nothing on screen, writes no transcript item and runs no foreground command for 15 minutes can still open the opt-in advisory. The advisory is off by default. |

## Scenario 6: mute, revoked, observe-only, stale taps, sleep, reconnect, capacity, privacy

| Label | Result |
| --- | --- |
| Simulated: mute | **Pass.** `a_muted_session_alerts_nobody_but_its_incident_is_still_listed`; `acknowledging_or_muting_never_resolves`; Desktop `testMutingWithdrawsAndUnmutingDoesNotAlertAgain`; Mobile `testMutingAndAcknowledgingUseTheirRoutes`; the CLI shows a muted incident as still open. |
| Simulated: revoked access | **Pass.** `a_revoked_device_gets_nothing`; `expired_resolved_revoked_and_muted_entries_are_never_sent`; `revoking_with_events_queued_sends_nothing_more_and_deletes_the_secret`; Mobile `testRevokedAccessExplainsAndOpensNothing`; MCP revocation applies to the next request. |
| Simulated: observe-only | **Pass.** Mobile `testEachGrantGetsOnlyItsControls` and `testAWatchOnlyPhoneSendsNoChange`; the MCP grant matrix; `manage_without_observe_acknowledges_without_reading`. |
| Simulated: stale taps | **Pass.** Desktop `testAResolvedBlockerSaysItCleared` and `testAPrunedBlockerStillSaysItCleared`; Mobile `testAResolvedIncidentOpensTheSessionAsCleared` and `testAnIncidentTheMacNoLongerHoldsIsCleared`; expired payloads are shown passive and content-free. |
| Simulated: host sleep | **Pass** for logic only. `a_wall_clock_jump_means_the_host_slept`: the forwarder waits 5 s, then rechecks before sending. The engine freezes lost observation as `unknown` (`observation-lost`). A lapsed MCP Events subscription keeps its cursor. |
| Simulated: reconnect | **Pass.** `restart-recheck`; `a_restart_in_the_middle_of_an_open_incident_announces_nothing_again`; Mobile `testARecheckRemovesAlertsThatResolvedWhileAway`. |
| Simulated: capacity | **Pass.** `capacity_overflow_reports_the_sessions_left_unwatched` (64-session limit); timeline `capacity-unwatched`; `the_open_limit_refuses_and_reports_the_excess` (200). Warnings appear in the CLI (human output), Desktop (`testCoverageAndCapacityWarnings`, plus the new owner and refused warnings), Mobile (the unwatched count), and in JSON for every reader (`capacity`, plus the new `health`). |
| Simulated: privacy inspection | **Pass.** The cross-surface run searched the webhook requests (headers and bodies), every MCP exchange, the local stream, the gateway event page, the serve log, and every file under `attention/` and `watchdog/`. It looked for the session name, the session directory, the paths in the session's environment, the screen text ("Accessing workspace", "Quick safety check", "trust this folder"), the fixture name, the webhook secret (allowed only in its own 0600 file) and the MCP token. None was found. Also passing: `payloads_and_files_hold_no_forbidden_fields`, `requests_and_logs_hold_no_forbidden_field_and_no_credential`, `every_stored_and_emitted_record_validates_and_holds_no_captured_content` and `no_secret_reaches_a_request_a_report_or_a_status_file`. The gateway log names the token file path its operator chose. That is an operator path, not session data. |
| Live Mac | **Untested.** The privacy scan was not repeated on live runs. |
| Physical phone | **Untested** (owner run P1: revoked phone, watch-only phone, mute, stale tap, expired-alert notice, removal from Notification Center). |
| Host sleep, live | **Untested** (owner run S1). |

## Scenario 7: both agents, fixtures and live; latency, false and missed alerts, cost

**Simulated fixtures.** `watchdog_rules` passes: 13 rules, 75 synthetic
and 11 captured cases, and the median full evaluation of a 200x50 screen is
under 1 ms. Captured positives exist only for the Claude trust prompt
(version not recorded, and 2.1.346 since this run), the Claude login-expired turn (2.1.221) and the
Codex sign-in screen (version not recorded). See `docs/WATCHDOG_COVERAGE.md`.

**Simulated latency.** See scenario 1: Claude p95 2.52 s, Codex p95
2.44 s, 0 missed and 0 false alerts in 40 runs.

**Cost (Live Mac host, scripted sessions).** Measured with
`docs/verification/tools/watchdog_cost.py` (release build). Half of each set
is a fake Claude Code holding the trust prompt (2 s cadence) and the rest are
idle shells (10 s cadence). The window is 30 s. The host was shared with other
agent builds (load average 11–26 over 1 minute), so treat the numbers as upper bounds.

| Sessions | Open incidents | Owner CPU (% of one core) | Owner RSS | Daemons CPU, watcher off → on | Daemons RSS (all) |
| --- | --- | --- | --- | --- | --- |
| 1 | 1 | 0.12 % | 10.3 MB | 0.033 % → 0.043 % | 1.6 MB |
| 8 | 4 | 0.15 % | 11.0 MB | 0.19 % → 0.25 % | 19.7 MB |
| 32 | 16 | 0.38 % | 12.5 MB | 0.68 % → 0.75 % | 51.2 MB |

The owner (`latch __watchdog-owner`) adds about 0.4 % of one core and
12.5 MB at 32 sessions. The watcher's snapshot reads add about 0.07 % of one
core across all 32 daemons. Both are well under the 1 % budget that the
runtime test asserts. W5 measured 0.21 % (Linux, debug) for the runtime alone
at 32 sessions; this run includes the incident engine and store.

**Terminal responsiveness at 32 sessions, watcher off vs. on.**

| Measure | Watcher off | Watcher on |
| --- | --- | --- |
| Keystroke echo through an attached surface, 200 keystrokes: p50 / p95 / max | 0.21 / 1.83 / 198 ms | 0.16 / 1.60 / 6.2 ms |
| `high-rate-output` written 40 times (13.6 MB) with a surface draining | 0.31 s | 0.27 s |

There is no measurable penalty. The single 198 ms echo with the watcher off is
host noise from concurrent builds, not watcher activity. The measured
sessions were named `claude`, so the watcher treated them as agents.

**Live agents.** Only the run below; the trust prompt itself is untested (owner runs L1–L4). Version coverage to
record: Claude Code 2.1.346 and Codex CLI 0.177.3 (installed on this Mac).

## Scenario 8: one incident across inboxes, CLI, MCP and subscriptions

| Label | Result |
| --- | --- |
| Simulated | **Pass** (new `attention_cross_surface`; it passed on every run here). The owner is a real `latch serve` in mode `on` with the loopback MCP endpoint. One incident is compared through `latch attention show/list/history --json`, the gateway `GET /v2/attention`, `/v2/attention/{id}`, `/v2/attention/events` and the session row's `attention`, the MCP `list_attention`, `get_attention` and `get_attention_events`, a `local_stream` destination and a webhook destination. They agree on id, session, category, urgency, status, revision, summary code, acknowledgements and resolution at three points: opened, acknowledged by the metadata-only MCP agent (revision increases, status stays open) and resolved (`answered`). The stream, webhook and journal carry the same event ids and revisions for opened, acknowledged and resolved, each exactly once per type. The agent's destination has `inspectTerminal` and `controlSession` false, and no tool reading or driving a terminal is offered. Desktop and Mobile read the same documents: their decoders pass on the shared examples. |
| Live Mac | **Untested:** a real MCP client against `latch mcp` (W11) and a real external webhook receiver (W12). |
| Physical phone | **Untested:** the phone inbox against a live Mac. |

## Scenario 9: filtered delivery, duplicates, outage, replay, revocation

| Label | Result |
| --- | --- |
| Simulated | **Pass** (`attention_delivery`, 16 tests, fake webhook server and fake clock). Filtered delivery; duplicate and older revisions are not resent; the receiver applies a retried event id once; the outage follows the full backoff then reaches `failing` and recovers; restart resumes from the cursor; an incident that resolves before its retry is never sent stale; revocation with events queued sends nothing more; a slow or failing destination delays neither another destination nor the detector; snapshots after a gap. The MCP Events variant is in `attention_dot` (15 tests). |
| Live Mac | **Untested:** a real external receiver. |
| Known limit | The 60/min rate window is in memory, so repeated restarts could exceed it (open risk). |

## Scenario 10: assistants

| Label | Result |
| --- | --- |
| Simulated | **Pass** against local fakes (`attention_dot`): subscribe with a signed challenge, delivery of opened and resolved, refresh, lapse and resume, gone and too-large, pause and revoke, no secret in any record, and the token-less tunnel mode only when configured. |
| Live (Dot) | **Untested** with the W13 adapter. W2's probe (not the adapter) delivered 9 of 9 sends live: transport accepted with median 666 ms, and in 3 of 3 runs the dot announced without a prompt and a locked phone was notified within about 5 s. The adapter's live check is `docs/ASSISTANT_DELIVERY.md`, "Live check (owner's step, W14)" (owner run A1). Open first question: can `tunnel-client` send a bearer token to the loopback endpoint? `attention.mcp_http_tunnel_destination` stays unset until the owner decides. |
| Fallback | Dot scheduled check calling the read tools: W2 measured a 5-minute floor. Not re-tested with the adapter. |
| Unsupported | Muse (Meta): no product path (decision D7). Grok Bot (xAI): not supported; the owner has no account (decision D8). |
| Stages | Latch can confirm only stage 1 (accepted by transport). Stages 2–4 (delivered into the assistant context, turn started, user notified) are observable only in the assistant's UI. |

## Live Mac run, 2026-12-14

The owner approved this run and watched it. Release build, `watchdog_latency.py --live`, a throwaway
`LATCH_HOME`, shadow mode, a fresh `/tmp/untrusted-*` folder per run, no viewer and
nothing typed. Each session was stopped after 15 s. The second and third
passes ran with the `/` and `~/Development` trust entries removed from both
agents' configs (owner approval). The entries were restored afterwards,
exactly as before.

| Pass | Agent | Runs | Screen reached | Incidents | Verdict |
| --- | --- | --- | --- | --- | --- |
| 1, trust entries in place | Claude Code 2.1.346 | 20 | Normal input prompt | 0 | Correct: no false alert |
| 1, trust entries in place | Codex CLI 0.177.3 | 5 | "Update available" prompt waiting for Enter/Esc | 0 | **Missed blocker (D6)** |
| 2, trust entries removed | Claude Code 2.1.346 | 20 | New unnumbered trust dialog | 0 | **Missed blocker (D1)**, now fixed |
| 2, trust entries removed | Codex CLI 0.177.3 (git repo, update check off) | 20 | Normal input prompt: Latch-hosted Codex shows no trust dialog | 0 | Correct: no false alert (D8) |
| Replay after fix | 2.1.346 capture, real daemon and watchdog | 20 | Trust dialog | 20 | p50 0.57 s, p95 0.61 s |

Captured fixtures from this run: `claude-code-trust-prompt-unnumbered`,
`codex-trust-prompt-no-update-check` (from a plain `codex` outside Latch)
and `codex-update-prompt`.

Side effect: Claude Code recorded each of the 20 run folders in
`~/.claude.json` `projects` (as untrusted). They are harmless and were left
in place, because other Claude sessions write that file concurrently.

## Owner decisions still open (current default, and what the runs show)

| Decision | Default | What this verification shows |
| --- | --- | --- |
| Alert expiry | 10 min | Simulated: expired entries are never sent; a late APNs delivery shows a passive notice. No live data on how late real deliveries are. |
| `agent_stopped` retention | 24 h | Simulated (`agent-crash-expires`). No live data. |
| Short outages recorded in history | recorded | The `connection-short-outage` timeline keeps a status-only incident in history; no alert. |
| Coverage label "full" for rules with only synthetic fixtures | "full" | **Contradicted by evidence:** D1 showed that a current agent did not match a rule with a captured fixture from an older version. Recommend reporting `limited` for any agent version without a captured fixture until live captures exist. |
| Webhooks silent in shadow mode | silent | Consistent with the narrow recommendation: shadow mode sends nothing anywhere. |
| A manage grant without observe may acknowledge | allowed | Tested (`manage_without_observe_acknowledges_without_reading`): the acknowledgement reads nothing back. |
| Schemas for the three CLI-only documents | none | Unchanged. The new `health` block is in the canonical list schema. |

## Owner runs still needed

Each needs the owner. Commands assume a release build of this branch
(`cargo build --release -p latch -p latchd`) run from the repository root.

- **L1: live latency and the trust prompt (scenario 1, step 2).** Runs the
  real agent in fresh `/tmp` folders, never types into it, and stops each
  session after its run. Saves the screens of missed runs for diagnosis.
  ```sh
  python3 docs/verification/tools/watchdog_latency.py --agent claude --live --runs 20 --capture /tmp/w14-capture
  python3 docs/verification/tools/watchdog_latency.py --agent codex --live --runs 20 --capture /tmp/w14-capture
  ```
  First make the folders untrusted (D7): temporarily remove the `/` and
  `~/Development` trust entries from `~/.claude.json` (`hasTrustDialogAccepted`)
  and `~/.codex/config.toml` (`[projects."/"]`), and restore them afterwards.
  Codex hosted by Latch shows no trust dialog (D8), so only the Claude run
  remains owed: a re-run of the Claude command after the `@2` fix.
  Pass: 0 missed and paint-to-incident p95 ≤ 5 s.
- **L2: permission prompt (scenario 2).** In a trusted folder, ask each agent
  to run a harmless shell command so that it asks for permission. With the
  watchdog in shadow mode, check `latch attention list`. Then resize, detach
  and reattach a viewer, restart the owner (quit and reopen Desktop), answer
  the prompt, and trigger a second request. Expect one incident per request.
  Capture both screens with `scripts/capture-vt.py`.
- **L3: lifecycle (scenario 4).** For each agent: `kill -9` the agent
  process, `/exit` (or `exit`), `latch stop`, and quitting to the shell in a
  `latch shell`. Check `latch attention history --json`.
- **L4: negative corpus (step 9).** Set `latch config attention.watchdog
  shadow`, use each agent normally for an hour, then count false and missed
  incidents from `latch attention history --json`.
- **L5: Codex update prompt (D6, W15).** On the Mac, with a Codex release
  older than the newest one installed (so the update prompt appears), run
  ```sh
  python3 docs/verification/tools/watchdog_latency.py --agent codex --live --runs 5 --capture /tmp/w15-capture
  ```
  with no `--agent-arg` that turns the update check off. Pass: every run that shows "Update available" opens one
  `needs_input`/`choice` incident (rule `codex.update_prompt`), p95 ≤ 5 s.
  If the installed Codex is current, no update prompt appears and the run
  proves nothing about D6; record the version. Also, in a fresh git
  repository with the update check off, start a plain `codex` inside a
  `latch shell` to see the 0.177.3 trust dialog read by
  `codex.project_trust@2` (D8).
- **S1: host sleep (scenario 6).** With mode `on` and an open incident, sleep
  the Mac across a few minutes and an MCP subscription refresh deadline.
  Expect no delivery while asleep, and a recheck about 5 s after wake before
  anything is sent.
- **P1: physical phone (scenarios 1 and 6, step 3).** Prerequisite: the owner
  deploys the control plane from this branch (migration 0008, the
  `incidentId` field, `/v1/attention-credentials`), and installs the phone
  build with or before the Mac build, because sealed payloads are now
  version 2. Xcode builds need `APNS_ENVIRONMENT=sandbox`. Then: app in the
  background and phone locked; Desktop running, then Desktop quit (headless
  forwarder), then Desktop started mid-run. Expect exactly one alert,
  correct navigation, clearance on every client after answering on the Mac,
  "Cleared" on a stale tap, an explanation for a revoked phone, no controls
  on a watch-only phone, and no alert when muted.
- **A1: Dot (scenario 10, step 8).** Follow `docs/ASSISTANT_DELIVERY.md`
  "Live check", with the owner's yes for each send and synthetic events only.

## Untested cases (consolidated)

- A live Claude Code trust run after the `@2` fix (only a replay of the live bytes has run); every live permission prompt; live latency; live false and missed
  alerts; live captures for the 8 synthetic-only rules and versioned
  re-captures of the Claude trust prompt and the Codex sign-in screen.
- Connection retry, expired login and rate limit against real providers.
- Every physical-phone case: APNs delivery, locked and backgrounded taps,
  cold launch, removal from Notification Center, the expired-alert notice,
  and Face ID and terminal behaviour after an alert open.
- The Desktop notification banner and click (needs a properly signed build);
  menu bar rows and Settings > Attention on screen.
- Desktop running with the forwarder lease naming Desktop; Desktop quit with
  exactly one alert on the phone; Desktop started mid-run with no duplicate.
  All three are simulated only.
- A real MCP client against `latch mcp`; a real external webhook receiver.
- Host sleep across a delivery and across an MCP subscription refresh deadline.
- The Dot adapter live; the bearer-token path through `tunnel-client`.
- The Mobile iOS simulator suite (not re-run here).
- The control-plane Postgres suite (no database on this Mac).

## Tools added

- `docs/verification/tools/watchdog_latency.py`: prompt-to-incident latency,
  simulated or live, in a throwaway `LATCH_HOME` with a Desktop-like
  environment. `--fixture` replays any `fixtures/vt` case. `--git` makes each
  run folder a repository. `--agent-arg` passes flags to the live agent (for
  example `-c check_for_update_on_startup=false` for Codex).
- `scripts/capture-vt.py`: new cases `claude-code-trust-prompt-unnumbered`,
  `codex-trust-prompt-no-update-check` and `codex-update-prompt`, each
  recorded in a fresh, untrusted folder.
- `docs/verification/tools/watchdog_cost.py`: idle CPU and memory at 1, 8
  and 32 sessions; keystroke echo and high-rate throughput with the watcher
  off and on.
- `crates/latch/tests/attention_cross_surface.rs`: scenario 8 end to end,
  with the privacy scan.
