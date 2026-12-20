# Qualifying a Codex or Claude Code release

Latch depends on details of both agents that can change in any release: the
event order behind the Codex message queue, and the screens the Claude watchdog
reads. One command checks a release against both:

```sh
just qualify codex 0.180.0
just qualify claude 2.1.360
```

It runs on macOS and needs `just`, Python 3, `cargo` and, for a version that is
not installed, `npm`. It needs no account and makes no model requests.

| Exit status | Meaning | What to do |
| --- | --- | --- |
| 0 | Every case passed. | Review `change.patch` if there is one, and apply it. |
| 1 | A case failed. | Read `summary.md`. Latch or the rule needs a change first. |
| 2 | The check could not run. It says nothing about the release. | Read the error, fix the cause and run it again. |

## What it checks

**Codex.** The ten queue cases described in
[CODEX_QUEUE_QUALIFICATION.md](CODEX_QUEUE_QUALIFICATION.md), and the launch
settings check. Latch, the Codex terminal and its app-server are real. Only the
model is a stand-in, so every run asks for the same commands.

**Claude Code.** Every screen that can be recorded without an account is
recorded again from the new release: permission, question, plan, trust, sign-in
and retry prompts, and the prompt line itself. The rule suites then run on those
recordings. A separate case launches Claude through Latch for one turn and
checks that both Latch plugins load and the turn's start and end are recorded.

A recording is timed, so a busy Mac can cut one short. A case that does not
match is recorded up to three times, and the summary says how often. A prompt
that really changed fails every time. Codex cases are never repeated: an event
order that is only sometimes right is a failure.

Latch gives Codex's private server three seconds to answer and otherwise runs a
plain terminal without a queue. A busy Mac can miss that, so the check launches
such a session again, up to three times, before it judges anything. The log has
a `note` line for each.

## What it writes

Results go to `target/agent-qualification/<agent>-<version>/`. A new run for the
same version replaces them.

| File | Content |
| --- | --- |
| `result.json` | The result for a program: `result` (`pass`, `fail` or `error`), each case, the diff of a failed case, connections refused. |
| `summary.md` | The same for a person. |
| `change.patch` | Only after a pass that changes something. |
| `evidence/` | Event orders for Codex, recordings for Claude. |
| `logs/` | The output of every step. |

`change.patch` holds everything the release needs, checked against your working
tree. The command never edits tracked files, commits or pushes.

- **Codex:** the new line in
  [`qualified-versions.txt`](../crates/latch/src/observer/codex/qualified-versions.txt),
  the record in `planning/codex-qualification/<version>.json`, and the event
  orders that a later failure is compared with.
- **Claude:** the new recordings, `WATCHDOG_COVERAGE.md` and a record in
  `planning/claude-qualification/`. Latch has no list of allowed Claude
  versions, so a Claude failure switches nothing off. It means a prompt may go
  unreported.

## When a release appears

These steps are for the scheduled "Latch - Agent Capability Updates" routine, or
for a person.

1. Compare the newest releases with what is recorded. `npm view @openai/codex version`
   against `qualified-versions.txt`, and `npm view @anthropic-ai/claude-code version`
   against the newest file in `planning/claude-qualification/`, or the versions
   in `WATCHDOG_COVERAGE.md` if that folder does not exist yet.
2. For each new release, run `just qualify <agent> <version>` from an up-to-date
   checkout of `main` on a Mac that stays awake. Run one at a time. Allow the
   default limit of 30 minutes. Most runs take two to four.
3. Act on the exit status:
   - **0 with a patch:** `git apply target/agent-qualification/<agent>-<version>/change.patch`
     on a new branch, run `cargo test -p latch`, and open a pull request with
     `summary.md` as its description. Do not merge it unattended.
   - **0 without a patch:** nothing to do.
   - **1:** create a follow-up objective or issue with `summary.md`. Do not add
     the version by hand. Until it is fixed the Codex queue stays off for that
     version, so coordinators get no instant completion alerts from Codex
     sessions and `latch doctor` warns `codex_queue_unqualified`.
   - **2:** run it once more. Report it if it happens again.
4. The Codex list is compiled into `latch`, so a qualified version works only
   after the next Latch release. Codex updates itself sooner than that, so treat
   a passing Codex patch as urgent.

`scripts/watch-codex-releases.py` is an older, optional launchd job that runs
the Codex cases with a real sign-in and opens the pull request itself. Use that
or the routine, not both.

## Fixing a changed Claude prompt

1. The summary shows the old and new screen. The new recording is in
   `evidence/recordings/<case>/`.
2. Add it as a new case in `fixtures/vt/` and keep the old one: people run older
   releases too. Give `scripts/capture-vt.py` a case with the new name, and
   remove `claude_home` from the old one so that it is no longer recorded.
3. Change the rule, raise its version, and add negatives in
   `scripts/synth-watchdog-vt.py`. Then qualify the release again.

Example: 2.1.353 replaced the trust prompt's "Accessing workspace:" heading with
"Trust this folder?". The first run of this command found it, and
`claude.workspace_trust@3` reads both.

## Keeping it unattended

- Agents run against servers on 127.0.0.1 with throwaway config folders. Codex
  also gets an empty home folder. Your own sign-ins are not copied.
- Every other connection goes to a local proxy that refuses it and lists it in
  the result. An agent that ignored the proxy settings would not be stopped.
- The time limit covers builds too. At the limit, or when stopped, the command
  ends the sessions it started and removes its folder in `/tmp`.
- Options: `--minutes`, `--out`, `--keep` (keep the scratch folder) and `--model`
  (the Codex model named in the launch settings check).

## What it does not cover

- `/remote-control`, which needs a claude.ai sign-in (see `scripts/capture-vt.py`),
  and Claude's rate limit prompts, which have synthetic fixtures only.
- Codex features tied to one exact version in the code: message ID correlation
  and resume replay. Their steps are in
  [CODEX_QUEUE_QUALIFICATION.md](CODEX_QUEUE_QUALIFICATION.md) and
  [CODEX_RESUME_RECOVERY.md](CODEX_RESUME_RECOVERY.md).
- Codex's own prompts in the watchdog, and anything that depends on how a real
  model behaves.
