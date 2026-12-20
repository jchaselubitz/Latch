# Codex observer resume qualification

Installed CLI 0.179.0. The host queue also qualifies 0.177.3 and 0.178.0.
Only exact 0.179.0 enables the observer's early item merge. See the
[hosted replay probe](CODEX_0179_HUB_REVIEW.md) for the live prefix trace.

## Local suffix measurements

Run the ignored measure_rollout_suffix test with LATCH_ROLLOUT pointing
to a private, stable recording with at least ten turns. It seeks to actual
task_started line boundaries and calls Relay::read_rollout through EOF.
The timed section includes parsing, filtering, redaction and journal writes.
The largest window excludes session setup. These are single warm filesystem
runs in a debug build on two real 0.177.3 recordings, with replay tracking
enabled in the test. They exclude RPC, downstream projection and UI time.

| Thread turns | Last turns | Input bytes | Journal bytes | ms |
| ---: | ---: | ---: | ---: | ---: |
| 191 | 1 | 16873 | 3954 | 0.97 |
| 191 | 10 | 192793 | 55691 | 7.79 |
| 191 | 191 | 4979570 | 1435456 | 185.82 |
| 78 | 1 | 34975 | 3905 | 1.17 |
| 78 | 10 | 238434 | 63802 | 8.55 |
| 78 | 78 | 2027256 | 537230 | 69.45 |

## Matched Codex 0.179.0 windows

The macOS fixture ran the real hosted Codex CLI, app-server, Latch observer
and loopback Hub against a local Responses stand-in. The rollout included
ordinary completed turns and a blocked command in the newest turn. For
each window, the turn IDs from `thread/turns/list` matched the last
corresponding `task_started` records in reverse order. Rollout bytes run
from the first line of that window to the stable end of the actual file,
including line terminators. RPC bytes count compact JSON bodies including
the envelope. The header and item page columns describe the same turn IDs.

| Thread turns | Last turns | Rollout suffix bytes | Resume response | Running-item replay | Headers | Item pages |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 25 | 1 | 6,883 | 4,439 | 862 | 663 | 581 |
| 25 | 10 | 125,115 | 4,439 | 862 | 3,074 | 21,456 |
| 25 | 25 | 337,289 | 4,439 | 862 | 6,950 | 55,988 |
| 81 | 1 | 6,889 | 4,439 | 862 | 663 | 581 |
| 81 | 10 | 125,191 | 4,439 | 862 | 3,073 | 21,456 |
| 81 | 81 | 1,049,325 | 4,439 | 862 | 21,954 | 185,908 |

The reconnect response and running-item replay totaled 5,301 bytes in
each case. The 81-turn window totaled 213,163 bytes with one header
response and the corresponding item pages. The revision was non-null and
stable across header reads around item pagination in the paused fixture.
These payload counts exclude requests, WebSocket framing, other
notifications, Hub traffic and CPU time. The short rollout suffix is
already cheap to read locally. Keep persisted item caching disabled and
continue reading available rollout evidence on resume.

## Live recovery on macOS

The probe closed the observer's private WebSocket while the native
app-server and terminal stayed up. It also replaced the Hub gateway while
activity was still live. The cold host cases stopped the hosted Latch
session and its Codex app-server, then launched a new hosted session
with `codex resume <thread-id>` and the same isolated Codex home. A
completed seed command and its assistant message provided history to
compare.

| Interruption | Root command | MultiAgentV2 child command | Pending command approval |
| --- | --- | --- | --- |
| Observer reconnect and fresh Hub gateway | The running command replayed with its original ID, projected to one tool row and completed. The seed remained complete. | The child command replayed under the same child and tool IDs and completed in one tool row. | The old card expired and its answers were refused before and during the replacement card. The fresh card reached Codex once. A repeated answer was refused. |
| Completion during observer disconnect | A continuous native subscriber saw the turn complete while the observer socket was unavailable. Rollout catch-up restored the command's succeeded status under its original ID. | After the same interruption the child rollout restored the succeeded command under its original ID. | Covered with the approval held until after reconnect. |
| Cold hosted session and saved-thread resume | Completed history returned and a fresh prompt completed on the same thread. The stopped native process ended the in-flight command. | Stopping the app-server ended the running child command. In a separate restart after child completion, the same tool returned as succeeded and the child as completed. | The killed server's card was gone. Its answer was refused even while a new approval was pending. The new card sent one reply to the live callback. |

Codex 0.179 emitted `subAgentActivity.agentThreadId` for the V2 child.
The baseline Latch observer projected that activity but missed the child
subscription and command. The observer now uses the live marker and its
persisted `SubAgentActivity` equivalent to discover the child, then applies
the existing replay and rollout catch-up. A regression covers both
discovery paths, child rollout deduplication and preservation of the
parent's activity status.

One concurrent preview build exposed a derived saved-command-output
notice before restart that was absent after the cold read. Its underlying
completed command still returned as succeeded. Native client rendering,
physical devices, remote transport and abrupt machine shutdown remain
unqualified by this run.

## Boundaries

Racing starts merge by thread, turn and item before subscription. The
connection holds up to 512 events or 8 MiB, then reconnects for recovery.
The last 512 journaled completion identities guard against stale starts.
Missing identities and older evicted entries lack this protection.
Approval ownership stays with the current RPC connection. The focused
observer suite passed 27 tests, with the manual suffix benchmark ignored.
It covers warm offsets, cold reads, child isolation, late starts, missing
starts and replacement request identities. Assistant prefixes remain
private journal data until completion.
