# Decision: phone push without the Desktop app (headless attention forwarder)

**Date:** 2026-12-14 · **Mission:** coo:1513 · **Objective:** W8b (coo:1513.69rs)

**Status:** crate boundary, single-forwarder lease, not-enrolled behaviour,
sleep and the Linux credential source are **decided and implemented**.
Credential access on macOS is **Proposed — awaiting owner decision**; its
backend is a marked placeholder that sends nothing.

## Why

Phone alerts need a forwarder: something that reads the attention spool
(`~/.latch/remote-access/runtime/attention/`) and asks the control plane's
`POST /v1/attention` for a push. Until W8b the only forwarder was Desktop's
`AttentionForwarder.swift`, which runs only while Desktop runs with Remote
Access on. A session that Overlord starts with `latch create` while Desktop
is closed has a headless watchdog owner (`latch __watchdog-owner`, decision
D1) that detects its blockers, but nothing forwarded them, and the incident
producer itself ran only inside `latch serve`. Decision D5 (revised) put a
Rust forwarder for the headless owner in scope
([`DECISION_SESSION_WATCHDOG.md`](DECISION_SESSION_WATCHDOG.md)).

## 1. Credential access — Proposed, awaiting owner decision

The control plane authenticates `POST /v1/attention` with the **host device
token**. On macOS Desktop keeps it, with the account token, in the login
Keychain (`KeychainHostEnrollmentStore`, service
`co.cooperativ.latch.control-plane`, account `host-enrollment`). The headless
owner is the `latch` CLI binary: a different code signature from Desktop, so
reading that item from it shows a Keychain prompt. The forwarder must never
prompt, and the host token must not be copied to a plain file, an
environment variable or a log.

### Options

| | Option | What it takes | Security | Verdict |
| --- | --- | --- | --- | --- |
| A | **Shared Keychain access group.** Desktop writes the item into the data-protection keychain with an access group both Desktop and `latch` are entitled to. | `keychain-access-groups` is a restricted entitlement on macOS: it must be backed by a provisioning profile, which a bare command-line executable cannot embed. `latch` would have to ship inside an app-bundle wrapper, and release signing (`scripts/release-cli.sh`, updater verification) would change. | The CLI holds the **full** host token: relay admissions, pairing changes, key rotation. | Possible, heavy, widest credential. |
| A′ | **Legacy keychain ACL.** Desktop adds the `latch` binary's designated requirement to the item's trusted-application list. | Deprecated `SecAccess`/`SecTrustedApplication` APIs; a requirement mismatch after an update brings the prompt back. | Full host token, as A. | Not recommended. |
| B | **Narrow forwarding credential (recommended).** The control plane mints a credential that authorizes only `POST /v1/attention` for one host. Desktop mints it with its device token and writes it to an owner-only file the headless owner reads. | Control-plane change (below); Desktop mints, rotates and deletes it; the Rust backend reads the file. | A leaked file lets someone send content-free pushes to phones already paired with that host, within the existing per-host budget and event-id dedupe. It cannot admit relays, change pairings or read anything. Revocable on its own. | **Recommended.** |
| C | **Desktop keeps a background agent.** A Desktop-signed LaunchAgent runs the Swift forwarder when the Desktop window is closed. | A new always-on process and install/uninstall work; nothing for Linux. | No new credential. | Possible; does not help Linux. |
| D | Copy the host token to an owner-only file. | — | Full token on disk. | Rejected (owner rule). |

### Recommendation: B

1. It is the only option that gives the headless owner **less** than full host
   authority, which is what the objective asks for ("must permit only
   `POST /v1/attention`-style notification").
2. No Keychain prompt and no code-signing change: it works for a bare CLI
   binary and survives updates.
3. Linux can use the same credential, so the headless owner on a Linux host
   would not need the full token either.
4. It keeps the owner rule that pairing, enrollment and relay authority stay
   with Desktop.

What B needs (none of it built; it waits on this decision):

- **Control plane** (`services/control-plane`): a forwarding credential per
  host — `POST /v1/attention-credentials` (host device token; returns the
  token once, replaces any previous one), `DELETE /v1/attention-credentials/current`,
  stored as a hash, revoked with the host device. `POST /v1/attention`
  accepts it as well as the device token; every other route answers 401 to
  it. A test proves the credential cannot call any other endpoint. This is a
  credential-contract change: announce it on the Overlord board for `latch`
  before and after.
- **Desktop**: mint after enrollment and on start of Remote Access, write
  `~/.latch/remote-access/attention-forwarder.credential` (`{address, token}`,
  `0600` in the `0700` directory, written atomically), and revoke and delete it
  when Remote Access is turned off or the enrollment is forgotten.
- **Rust**: a `CredentialSource` that reads that file with the owner and mode
  checks `HostCredentialsFile` already applies
  (`crates/latch/src/cli/serve/attention/forward/credential.rs`,
  `MacOwnerDecisionPending` documents the steps).

**Question for the owner:** May the headless owner forward with a narrow
forwarding credential that Desktop provisions (B), which needs the control-plane
change above? Or do you prefer A (full host token through a shared Keychain
access group, with `latch` shipped in an app-bundle wrapper) or C (a
Desktop-signed background agent)?

### What runs until then

- **macOS:** `MacOwnerDecisionPending` reports the credential as unavailable.
  The headless owner forwards nothing; `latch attention list` (mode `on`) says
  "phone alerts are not being sent: the headless owner cannot use this
  computer's control-plane credential yet; open Latch Desktop to forward
  alerts". Desktop forwards exactly as before whenever it runs.
- **Linux:** `HostCredentialsFile` reads `remote-access/host-credentials.json`,
  the file [`PLAN_LINUX_REMOTE_HOST.md`](PLAN_LINUX_REMOTE_HOST.md) D3 defines
  for the Linux host service (`0600` in `0700`, owner checked, refused
  otherwise). Nothing in W8b writes it; until the Linux host's `setup` exists
  the forwarder reports "not enrolled".

## 2. Crate boundary — decided

The forwarder lives in the **`latch` crate**
(`crates/latch/src/cli/serve/attention/forward.rs`, with `forward/lease.rs`
and `forward/credential.rs`).

- The headless owner is `latch __watchdog-owner`; the spool, the incident
  store and the device grants it rechecks are `latch` library code. In
  `latch` the forwarder runs in-process, with no extra process to supervise.
- [`ARCHITECTURE_RULES.md`](ARCHITECTURE_RULES.md) allows it: the forwarder
  makes outbound HTTPS requests through the existing `reqwest` dependency
  (already used for commit messages), opens no listener and does not use
  `latch-transport`. `scripts/check-boundaries.sh` passes.
- `latch-remote` depends on `latch`, so the Linux host service's planned
  `host/attention.rs` can drive the same `Forwarder` in-process with its own
  `CredentialSource`. The reverse (forwarder in `latch-remote`) would make the
  owner spawn and supervise a `latch-remote` process, and `latch` cannot
  depend on `latch-remote`.

## 3. Single forwarder — decided

A lease in the spool's owner-only runtime directory:
`attention-forwarder.lock` (an `flock` target) and `attention-forwarder.json`
(`{holder: desktop|headless, pid, renewedAt}`).

- **The headless forwarder** takes the lock for each whole pass (read, send,
  acknowledge). At the start of the pass, under the lock, it stands by if
  another process holds a live lease; otherwise it records itself and
  forwards.
- **Desktop wins.** Desktop's existing poll, `latch remote-access
  attention-events --json`, now claims the lease for its caller (the parent
  of that command: Desktop). The claim waits up to 5 s for a running headless
  pass to end, then records Desktop. If the wait runs out it returns no
  entries, and Desktop forwards on its next poll. **Desktop needs no code
  change**, and an older Desktop build gets the same protection.
- **Live** means the holder's pid exists and it renewed within 120 s. A holder
  that dies hands over at once; one that stops polling (Remote Access off)
  hands over after 120 s. 120 s is longer than any single request either
  forwarder makes.
- **No double send.** The headless owner sends and acknowledges only inside
  its pass, under the lock, after checking the lease. Desktop's claim cannot
  complete during that pass, and the headless owner cannot start a pass while
  Desktop's lease is live. An entry sent but not acknowledged (a crash between
  the two) is sent again with the same event id, and the control plane
  answers `duplicate` without pushing again.
- `latch serve` runs no forwarder: when it runs under Desktop, Desktop
  forwards. A `latch serve` started by hand with Desktop closed hands off to
  the headless owner when it stops, as before.

## 4. Not enrolled or Remote Access off — decided

The forwarder sends nothing and never prompts. Entries stay in the spool
and expire on their own (10 minutes). The forwarder writes a content-free
status (`attention-forwarder-status.json`: state, pid, time), and in mode
`on`, `latch attention list` prints one warning naming the reason: Remote
Access off, not enrolled, credential unavailable or invalid, credential
refused, control plane unreachable, or no forwarder running. The attention
schema (`schemas/attention/v1/`) is unchanged: it has no push field, so the
reason is shown in the CLI text, not in the incident coverage rows.

## 5. Sleep and failures — decided

- Every pass rechecks Remote Access, the credential, the lease, and (through
  `pending_events`) each entry's expiry, device grant and incident state. A
  pass after the host wakes therefore sends nothing stale. When the wall
  clock jumped while the monotonic clock did not (the host slept), the
  forwarder waits 5 s before its next pass so a running Desktop renews its
  lease first.
- 2xx acknowledges. 400, 403, 404 and other 4xx are permanent: acknowledged,
  never retried (as Desktop). 401 means the credential was refused: entries
  are kept and the forwarder backs off. 408, 429, 5xx and transport failures
  keep the entry and back off: 4 s, doubling, at most 5 minutes. A pass stops
  at the first failure.
- Logs hold the first 8 hex characters of opaque event ids and status codes
  only: no token, URL, session, device or incident id.

## 6. Producer and startup rescan — decided

- The headless owner now selects the incident producer (`drive_incidents`)
  exactly as `latch serve` does, so with Desktop closed, mode `on` spools
  incident alerts.
- Alerts reach the producer as a broadcast, so one lost between the engine's
  commit and the spool write was never offered again. The producer now
  rescans open incidents when it starts: an incident that is open, unmuted,
  alertable and changed within the alert window (10 minutes) is spooled for
  each device that has no record of it. A durable (device, incident) record,
  plus the event ids of earlier revisions, keeps the rescan from duplicating
  an alert already spooled.

## 7. Parity note

The headless forwarder forwards everything in the spool, like Desktop:
incident alerts in mode `on` and the legacy completion (and, in `off`/`shadow`,
approval) entries. Desktop already sends these whenever it runs.

## What W14 must verify on a Mac and a phone

Desktop quit, a session blocked at a trust prompt, one sealed push on a
physical phone (needs the credential decision above implemented); Desktop
started mid-run taking over with no duplicate; sleep and wake with a pending
alert.
