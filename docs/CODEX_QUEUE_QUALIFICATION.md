# Qualifying a Codex release for the host queue

Latch's Codex queue depends on the event order between the Codex terminal and
app-server, so it runs only on versions listed in
[`qualified-versions.txt`](../crates/latch/src/observer/codex/qualified-versions.txt).
The list is compiled into `latch`; a new line takes effect in the next build.
Other versions keep the direct connection, and `latch doctor` warns
`codex_queue_unqualified` for the `codex` on `PATH` and for running sessions.

## Run the check

```sh
just qualify codex 0.180.0
```

This is the normal way. It gets the release, builds Latch, runs the cases below
and the launch settings check without an account, and prepares the change that
lists the version. [AGENT_QUALIFICATION.md](AGENT_QUALIFICATION.md) explains the
result and what to do with it.

To run only the cases against a Codex binary:

```sh
cargo build -p latch -p latchd
scripts/qualify-codex-queue.py /path/to/codex --stand-in --report report.json
```

`--stand-in` replaces the model with a local server that follows the typed
instructions, gives Codex an empty home folder and refuses outside connections.
Without it the check needs a signed-in Codex and makes real model requests on
your account: it copies `auth.json` from your `CODEX_HOME` (or passes
`OPENAI_API_KEY` through) and deletes the copy afterwards. A sign-in kept only in
the system keychain is not copied.

Every scenario uses its own Latch home, Codex home and empty directory. Exit
status is 0 for pass, 1 for fail and 2 if a signed-in Codex could not complete a
first turn, which says nothing about the queue. With `--stand-in` that counts as
a failure. `--evidence <folder>` writes the event order of each scenario.

While it runs, the candidate reports an already listed version to Latch through
a wrapper in the scratch directory. Latch itself has no override.

| Case | Passes when |
| --- | --- |
| `idle_send` | A message sent to an idle agent is recorded once and answered. |
| `busy_fifo` | Two equal messages sent while busy each start their own new turn, in order, after the previous turn completed, with the phone disconnected. |
| `withdraw` | A withdrawn message never reaches Codex. |
| `draft_preserved` | Unsent terminal input survives the queued turns. |
| `steer` | A stale turn is refused; the current turn receives the stored text. |
| `open_request` | Nothing is released while an approval is open. |
| `terminal_input` | A queued message keeps its own turn ahead of a terminal prompt typed during handoff. |
| `interrupted_turn` | A held message runs once, after Escape. |
| `owner_loss` | Stopping the session refuses the held message and keeps its text. |
| `unqualified_control` | An unlisted version offers no queue and `latch doctor` says so. |

With a real model, a failure can also mean it did not run the requested command.
Read the detail, and use `--keep` to inspect the journals before judging the version.
`--self-test` feeds wrong event orders to the judgements and needs no Codex; CI
runs it.

## Check client message IDs separately

Only the hosted 0.179.0 pair has the additional correlation check. Queue
qualification alone leaves 0.177.3 and 0.178.0 on their existing receipt rules.
The qualification script substitutes a listed version, so check the real
binary's version before extending the correlation gate.

Use the same text for an idle Hub Send, a held Queue message and a second
held message steered into the running turn. Reconnect the Hub before the
turn ends. On the private app-server, check three completed user items with
distinct `clientId` values. Send retains the TUI's ID and its normal operation
receipt. Steer shares Send's turn and needs a unique matching source by turn
completion. Queue needs the acknowledged fresh turn and its matching user
item. Compare each delivered journal receipt with the actual source item ID.
An echo alone cannot replace a lost acknowledgement or authorize a retry.

## Check launch settings

```sh
scripts/qualify-codex-queue.py /path/to/codex --stand-in --launch-config gpt-6.1-sol
```

`just qualify codex` includes this check. Without `--stand-in` it needs a listed
version, and a model available to your account that supports low effort. It uses
one turn. It reads developer
messages and the first turn context from the isolated rollout, checks the
terminal and server stderr for deprecation warnings, and tries an invalid
nested override. It does not generate a queue qualification report.

## Optional background check with a real sign-in

The scheduled routine in [AGENT_QUALIFICATION.md](AGENT_QUALIFICATION.md) does
not need this job. Use one or the other.

`scripts/watch-codex-releases.py` runs on a maintainer's Mac under launchd. It
uses that Mac's existing Codex and `gh` sign-ins, so it needs no new secret,
account or runner. A hosted GitHub Actions job was not used because it would need
a Codex credential stored as a repository secret.

```sh
scripts/watch-codex-releases.py install     # every six hours, and at login
scripts/watch-codex-releases.py uninstall
```

Requirements: `git`, `gh` (signed in, able to push and open pull requests),
`node` and `npm`, `cargo`, and a signed-in Codex. Run `install` from a shell
whose `PATH` finds them, and from a checkout that stays in place, because launchd
runs the script from there. The Mac must be awake.

Each run looks up the latest `@openai/codex` on npm. Releases superseded between
two runs are not checked. For an unlisted release it installs it from npm,
builds `origin/main` in a private clone, and runs the check there. It never
touches your checkout.

- **Pass:** pushes `codex-qualify/<version>` and opens a pull request adding the
  version and its report under `planning/codex-qualification/`. It never merges
  or releases.
- **Fail:** opens an issue listing the failing cases. The release is not retried.
- **Could not run:** retries on later runs and opens an issue after three tries.

Results, logs and `watch.log` are in
`~/Library/Application Support/Latch/codex-qualification/`. To rehearse or rerun:

```sh
scripts/watch-codex-releases.py check --version 0.178.0 --force --dry-run
```

`--dry-run` pushes, opens and records nothing.
