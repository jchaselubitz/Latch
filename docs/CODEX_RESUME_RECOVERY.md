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

Keep persisted item caching disabled. Short suffixes were cheap and no
matched 0.179.0 long-thread RPC comparison established a saving. A future
trial should compare the same windows with headers, pages and replay on
that version and verify revision stability across reads. Every resume
still reads available rollout evidence, including when revision data is absent.

## Boundaries

Racing starts merge by thread, turn and item before subscription. The
connection holds up to 512 events or 8 MiB, then reconnects for recovery.
The last 512 journaled completion identities guard against stale starts.
Missing identities and older evicted entries lack this protection.
Approval ownership stays with the current RPC connection. Tests exercise
warm offsets, cold reads, child isolation, late starts, missing starts and
replacement request identities. These are local fixtures. Live forced
disconnects with outstanding approvals and active child commands remain
unverified. Assistant prefixes remain private journal data until completion.
