# Decision: phone push without the Desktop app (headless attention forwarder)

**Date:** 2026-12-14 · **Mission:** coo:1513 · **Objectives:** W8b
(coo:1513.69rs), W8c (coo:1513.mbew)

**Status:** crate boundary, single-forwarder lease, not-enrolled behaviour
and sleep are **decided and implemented** (W8b). Credential access is
**decided: option B, by the owner on 2026-12-14**. The control-plane routes
and the headless reader are **implemented** (W8c); Desktop mints, writes,
replaces and revokes it (W8d, contract in section 1a). Not yet deployed, and
not yet checked with a phone.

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

## 1. Credential access — decided: option B (owner, 2026-12-14)

The control plane authenticates `POST /v1/attention` with the **host device
token**. On macOS Desktop keeps it, with the account token, in the login
Keychain (`KeychainHostEnrollmentStore`, service
`co.cooperativ.latch.control-plane`, account `host-enrollment`). The headless
owner is the `latch` CLI binary: a different code signature from Desktop, so
reading that item from it shows a Keychain prompt. The forwarder must never
prompt, and the host token must not be copied to a plain file, an
environment variable or a log.

**Decision (owner, 2026-12-14): option B.** The headless `latch` process
sends phone alerts with a separate, alert-only **forwarding credential**.
Desktop asks the control plane to mint it, authenticated with Desktop's own
host device token, and writes it to an owner-only file under
`~/.latch/remote-access/`. The headless owner reads that file. It never
reads Desktop's Keychain item and never holds the full host token.

### Options considered

| | Option | What it takes | Security | Verdict |
| --- | --- | --- | --- | --- |
| A | **Shared Keychain access group.** Desktop writes the item into the data-protection keychain with an access group both Desktop and `latch` are entitled to. | `keychain-access-groups` is a restricted entitlement on macOS: it must be backed by a provisioning profile, which a bare command-line executable cannot embed. `latch` would have to ship inside an app-bundle wrapper, and release signing (`scripts/release-cli.sh`, updater verification) would change. | The CLI holds the **full** host token: relay admissions, pairing changes, key rotation. | Not chosen. |
| A′ | **Legacy keychain ACL.** Desktop adds the `latch` binary's designated requirement to the item's trusted-application list. | Deprecated `SecAccess`/`SecTrustedApplication` APIs; a requirement mismatch after an update brings the prompt back. | Full host token, as A. | Not chosen. |
| B | **Narrow forwarding credential.** The control plane mints a credential that authorizes only `POST /v1/attention` for one host. Desktop mints it with its device token and writes it to an owner-only file the headless owner reads. | Control-plane routes and storage; Desktop mints, rotates and deletes it; the Rust backend reads the file. | A leaked file lets someone send content-free pushes to phones already paired with that host, within the existing per-host budget and event-id dedupe. It cannot admit relays, change pairings or read anything. Revocable on its own. | **Chosen.** |
| C | **Desktop keeps a background agent.** A Desktop-signed LaunchAgent runs the Swift forwarder when the Desktop window is closed. | A new always-on process and install/uninstall work; nothing for Linux. | No new credential. | Not chosen. |
| D | Copy the host token to an owner-only file. | — | Full token on disk. | Rejected (owner rule). |

Why B: it is the only option that gives the headless owner **less** than
full host authority; it needs no Keychain prompt and no code-signing change,
so it works for a bare CLI binary and survives updates; Linux uses the same
credential; and pairing, enrollment and relay authority stay with Desktop.

### Control plane (implemented, W8c)

`services/control-plane`, migration `0008_attention_forwarding_credentials.sql`
(forward-only; one new table, no existing row changed).

- One credential per host, token `afc_<32 hex>.<64 hex>`. Only its SHA-256
  digest (domain-separated, kind `attention-forwarder`) is stored, with the
  host key generation it was minted under.
- `POST /v1/attention` accepts the host device token **or** the forwarding
  credential. Every other route answers the forwarding credential exactly as
  it answers no credential: 401 on every authenticated route; the public
  health, account-claim and enrollment-claim routes give their anonymous
  answer. The test enumerates the router's routes, so a route added later
  cannot be missed.
- It spends the host's own budgets: `RATE_LIMIT_PER_MINUTE` (per device) and
  `ATTENTION_RATE_PER_HOST`, shared with the host device token.
- Invalidated by: minting again (rotation), `DELETE
  /v1/attention-credentials/current`, revoking the host (by the account, the
  operator recovery route, or the host itself), and rotating the host key
  (the row is deleted, and a row bound to an older key generation never
  resolves).
- Logs: the request log stays method, path, status and duration; the token
  and its id are never logged or stored in the audit log. Audit actions:
  `attention_credential.mint`, `attention_credential.revoke`, and the
  existing `attention.notify`. Nothing new about content: the attention
  request body and the APNs payload are unchanged.
- Announce this credential-contract change on the Overlord board for `latch`
  when it is deployed.

### Headless reader (implemented, W8c)

`crates/latch/src/cli/serve/attention/forward/credential.rs`:
`ForwardingCredentialFile` is the headless owner's only credential source,
on macOS and Linux (`platform_source`).

- Path `~/.latch/remote-access/attention-forwarder.credential`
  (`$LATCH_HOME/remote-access/…`).
- Refused (state `credential_invalid`, "the stored control-plane credential
  is unreadable or not owner-only") unless it is a regular file, not a
  symlink, owned by the current user with mode exactly `0600`, in a
  directory owned by the current user with mode exactly `0700`, at most
  8 KiB, `version` 1, an `https://` address (or `http://` to loopback only),
  and a token of the forwarding credential's shape. A host device token
  (`dev_…`) placed there is refused, so the headless owner cannot send with
  the full token even by mistake.
- Missing file: "not enrolled". Nothing is sent, entries wait in the spool
  and expire on their own, and `latch attention list` (mode `on`) keeps the
  existing warning "this host has no control-plane enrollment the headless
  owner can use".
- 401: the credential was revoked. The pass stops, entries are kept, the
  state is `credential_rejected` ("the control plane refused the headless
  owner's forwarding credential (revoked); nothing is sent until Latch
  Desktop replaces it"), logged once. The refused value is kept in memory
  only; while the file still yields it, nothing is sent, however long the
  forwarder waits. A different credential (Desktop minted a new one) is used
  on the next pass. A restarted headless owner has no memory of the refusal:
  it sends once more, gets 401, and stops again.
- The file is read before every pass (every 2 s); nothing is written,
  logged or put in the status file.
- **Linux.** `HostCredentialsFile` (`remote-access/host-credentials.json`,
  [`PLAN_LINUX_REMOTE_HOST.md`](PLAN_LINUX_REMOTE_HOST.md) D3, unchanged)
  holds the full host token, so the headless owner no longer reads it. It
  stays for the Linux host service's own in-process forwarder. The Linux
  host's `setup` must mint the forwarding credential and write this file
  with the same contract as Desktop, so the headless owner forwards on
  Linux too. Until that `setup` exists the Linux headless owner reports
  "not enrolled", as before.

## 1a. Contract for Desktop (W8d)

Everything Desktop needs to provision the headless owner. Desktop keeps the
host device token in its Keychain item as today; it is only ever sent to the
control plane.

**Mint or rotate**

```
POST {address}/v1/attention-credentials
Authorization: Bearer <host device token>
Content-Type: application/json

{}
```

- `201 Created`:
  ```json
  {
    "version": 1,
    "credentialId": "afc_0123456789abcdef0123456789abcdef",
    "hostDeviceId": "dev_…",
    "scope": "attention",
    "createdAt": "2026-12-14T12:00:00.000Z",
    "token": "afc_0123456789abcdef0123456789abcdef.<64 lowercase hex>"
  }
  ```
  `token` is returned once and never again. Any previous credential for
  this host stops working when this call succeeds.
- The body must be empty or `{}`; any field is `400 invalid_request`.
- `401 unauthorized`: the host device token is invalid or the host was
  revoked; handle as Desktop already handles a stale host enrollment.
- `403 forbidden`: the caller is not a host device.
- `429 rate_limited`: the host's per-device budget is spent; retry later.

**Revoke**

```
DELETE {address}/v1/attention-credentials/current
Authorization: Bearer <host device token>
```

- `200 OK` `{"revoked": true}`, or `{"revoked": false}` when there was none.
  Idempotent. `401` and `403` as above.

**File**

- Path: `~/.latch/remote-access/attention-forwarder.credential` (inside the
  Latch home Desktop already uses).
- Format: UTF-8 JSON, one object, exactly:
  ```json
  {"version":1,"address":"https://latch-production-7e52.up.railway.app","token":"afc_….…"}
  ```
  `address` is the same control-plane base URL as the enrollment's
  `address` (`https://`; no query, fragment or user info). Extra fields are
  ignored by the reader; do not add any.
- Modes: the file `0600`, the directory `0700`, both owned by the user.
  Write atomically: create a temporary file in the same directory with mode
  `0600`, write, fsync, then `rename` over the final name. Never a symlink.
  If the directory is not `0700`, set it to `0700` first (Latch creates it
  that way).
- Never log or display the token. Never write the host device token or the
  account token to this or any other file.

**When**

| Event | Desktop does |
| --- | --- |
| Host enrollment completes (or Desktop starts with Remote Access on and the file is missing or unreadable) | Mint, then write the file. |
| Remote Access is turned on | Mint, then write the file. |
| The Mac host key is rotated | Mint after the rotation succeeds (rotation deleted the old one at the control plane), then replace the file. |
| The headless owner reports `credential_rejected` (`latch attention list` warning, or `remote-access/runtime/attention-forwarder-status.json` state `credential_rejected`) while Desktop runs | Mint, then replace the file. |
| Remote Access is turned off | Revoke, then delete the file. Delete the file even if the revoke fails (offline); revoking the host later invalidates it anyway. |
| The enrollment is forgotten, or the host is revoked or unpaired | Revoke (when the host token still works), then delete the file. |
| Suspected leak | Mint (rotation), then replace the file; or revoke and delete. |

Desktop does not need to rotate on a schedule. Its own forwarding is
unchanged: while it runs it holds the single-forwarder lease (section 3)
and sends with its host device token as today.

### How Desktop implements it (W8d)

`apps/LatchDesktop`: `ForwardingCredential.swift` and `ControlPlaneHost`.
Mints and revocations run one at a time, and a mint still in flight when the
file is invalidated is discarded. Any failed mint deletes the file and is
retried with backoff. Desktop checks the file and the forwarder status every
10 s while Remote Access is on, and replaces a refused credential at most
once a minute. Remote Access settings show "Alerts continue when Latch
Desktop is closed: yes" or "no" with the reason. Desktop has no sign-out
action; forgetting the enrollment (changing the control-plane address) is the
unpair path.

### What runs without a Desktop-written file

- **macOS:** with an older Desktop, or an undeployed control plane, nothing writes the file, so the headless owner reports
  "not enrolled" and forwards nothing; `latch attention list` (mode `on`)
  says "phone alerts are not being sent: this host has no control-plane
  enrollment the headless owner can use". Desktop forwards exactly as before
  whenever it runs.
- **Linux:** the same, until the Linux host's `setup` writes the file.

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
Access off, not enrolled, credential invalid (not owner-only), credential
refused (revoked), control plane unreachable, or no forwarder running. The attention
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
  never retried (as Desktop). 401 means the credential was revoked: entries
  are kept and the forwarder sends nothing more until the credential changes
  (section 1, W8c). 408, 429, 5xx and transport failures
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
physical phone sent by the headless owner with the forwarding credential
(needs W8d and the control-plane deployment); Desktop started mid-run taking
over with no duplicate; sleep and wake with a pending alert; turning Remote
Access off deletes the file and the headless owner reports "not enrolled";
a revoked credential stops the headless owner until Desktop replaces it.
