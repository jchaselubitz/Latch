# Getting started

Latch makes terminal sessions persistent. Closing a terminal window or losing
its connection detaches the window; it does not stop the program in the
session. A session has one live terminal surface at a time, so attaching from
another terminal moves that surface there.

## Install Latch

Latch currently supports macOS on Apple Silicon. Install the CLI
payload with:

```bash
curl -fsSL https://raw.githubusercontent.com/jchaselubitz/Latch/main/scripts/install-cli.sh | bash
```

The installer downloads the matching release, verifies its checksum and
Developer ID signatures, then installs `latch`, `latchd`, and `latch-remote`
in `~/.local/bin`. Add that directory to your `PATH` if needed:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

Check the complete installation before creating a session:

```bash
latch --version
latch doctor
```

The kernel is `latchd`, Latch's per-session daemon. The compatibility release
window has closed and current releases no longer ship a second kernel.

## Create and resume a session

```bash
latch                         # start a persistent shell and attach to it
latch run -- claude           # run a persistent command
latch run --name review -- npm test
latch list                    # find sessions, most recently active first
latch attach review           # take the session's terminal surface
```

Close the terminal window to detach. The process keeps running. Use `exit` in
the session, or `latch stop SESSION`, to stop its process. Recently exited
sessions retain their final screen for up to 24 hours; `latch prune` reclaims
expired records and `latch prune --all` reclaims exited records immediately.

Sessions cannot nest. Running bare `latch` inside a Latch session attaches to
the enclosing session; `latch run` and `latch create` refuse to create a nested
session.

## Make every iTerm window persistent

The smoothest adoption path is an iTerm profile whose command is `latch`.
Every new window or tab opened with that profile starts a persistent shell,
while the terminal itself remains iTerm. See the complete
[iTerm setup guide](ITERM_SETUP.md).

For a session you created elsewhere, open an iTerm attachment with:

```bash
latch open SESSION --with iterm
latch open SESSION --with iterm --as tab
```

`latch open` is currently an iTerm integration on macOS. It opens a viewer but
does not create, stop, or otherwise change the session process.

## Queue a message from Latch Mobile

In a supported agent conversation, you can queue plain text while the agent is
working. The queue says where the message waits. **On Mac · After this turn**
means the Mac holds it until the current main agent turn finishes and the
session can accept the next one. Messages leave in order, one per eligible
turn. This follows the agent's turn, not an Overlord objective's status. An
open question or approval can hold the queue. Files must wait for a ready
direct send; slash commands require an idle terminal.

While a message is held, use **Edit** to return its text to the draft,
**Delete** to remove it, or **Steer**, when offered, to send that message to
the running turn without stopping it. Resending an edited message puts it at
the back of the queue. Once handoff starts, the message can no longer be
changed. Steer does not guarantee the exact next request that reads it. It is
different from Claude Code's terminal send-now, which can interrupt or
background work and send a terminal draft.

The Mac queue can continue while the phone disconnects. Reconnect to see its
current state. A message on the phone instead waits there until the connection
and session are ready; it cannot send while the phone is disconnected. If
access is revoked, unsent phone content is cleared and is not automatically
sent when access returns. A refusal keeps recoverable text available. A
checking or uncertain handoff does not establish whether the model read it;
check the conversation before deciding what to do, rather than sending it
again automatically.

Claude's queue lives in the bridge process: an abrupt exit or reload can lose
held text and leave a stale waiting row. After Claude Stop, held messages wait
until a new main turn has run and closed. A lost Codex queue owner can return
held text for recovery. Host queueing depends on the running host's advertised
capabilities: older or unsupported hosts can offer a phone queue instead. A
running Claude session may need a restart to load a newer bridge. Claude Steer
requires Claude Code 2.1.333 or later. The tested versions and remaining
limits are in the [queue acceptance evidence](../planning/HARNESS_MESSAGE_QUEUE_EVIDENCE.md#combined-latch-client-acceptance);
the changes have been tested locally, not established as a production rollout.

To smoke-test a supported setup with disposable prompts:

1. While the agent is working, queue two distinct messages. Check their shown
   location and confirm they run in order after the active turn.
2. Queue another message, edit it and resubmit it; confirm it follows the
   messages already waiting. Delete a different held message and confirm it
   never appears in the conversation.
3. During an active turn, use Steer on a held message if offered. Confirm it
   does not stop the turn; inspect the response and any checking state.
4. Disconnect and reconnect the phone with a message held on the Mac; confirm
   the same message and its current state are shown without a duplicate.

## Where to go next

- Use the [CLI reference](CLI.md) for session management, automation, and
  troubleshooting.
- Install [Latch Desktop](DESKTOP.md) for a native macOS session manager and
  paired iPhone remote access.
- Read [Integrations](INTEGRATIONS.md) if another product needs to create or
  display Latch sessions.
