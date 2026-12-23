# Latch Mobile

Latch Mobile is the native iOS client for Latch's schema-first `/v2` gateway.
It discovers, creates, observes, and controls sessions on explicitly paired
Macs, one Mac at a time, without storing session state in the cloud. Creation starts a shell in a
chosen folder on the Mac, or — when the Mac lists it under
`features.sessionAgents` — Claude Code or Codex launched there with a
structured agent identity, which then opens through its conversation connector.

## Architecture

`LatchMobileKit` owns the generated gateway models, pairing state, current
grant, session/conversation clients, terminal lifecycle, and a transport-neutral
`GatewayTransport` boundary. `LatchTransportNative` is the required adapter
to the shared Rust Remote Link core. The Xcode app target owns SwiftUI,
SwiftTerm, camera scanning, and platform lifecycle.

`LatchChatAdapter` presents a `ConversationStore` to
[ChatKit](https://github.com/cooperativ-labs/ChatKit), the chat interface shared
with Overlord Mobile: one `ChatSnapshot` out, `ChatIntent`s in. It is the only
package target that depends on ChatKit, and only on `ChatCore`. The kit, the
notification extension and the transport must not. The app links `ChatUI` too,
which draws the whole conversation. File pickers, uploads and dictation stay in
the app, in `ConversationScreen` and `Support/AttachmentPickers.swift`.

`Tools/chat-screenshots.sh --out DIR` draws the chat scenes shared with Overlord
Mobile in the simulator and saves a picture of each. Run it after moving to a new
ChatKit version; ChatKit's README says how to compare the two apps. The scenes
are the `screenshots` of `PreviewConversations.json`, which must be the same file
in both apps.

The production path is:

```text
Swift gateway client
  -> random capability on a loopback-only phone adapter
  -> Rust authenticated logical stream
  -> Noise XX + Yamux
  -> authenticated LAN or outbound WSS carrier
  -> opaque relay room when off-LAN
  -> Mac fixed loopback authority
  -> local /v2 gateway
```

There is no manual gateway address/token mode and no compatibility fallback to
an older pairing or transport. If the saved record lacks current Remote Link
grant metadata, the app fails closed and asks the owner to pair again.

## Attention inbox

On a Mac that records incidents (`features.attention`), the app lists what needs
the person across sessions, shows the same line on session rows, and keeps both
current with a long poll of `/v2/attention/events`. A tapped alert or an inbox
row re-reads the session list and the incident before navigating, and never
attaches a terminal by itself. Watch-only phones get no controls, Watch and
reply adds Acknowledge, and control adds muting. Delivered alerts whose incident
resolved are removed on the next recheck.

## Use the kit in another app

The release archive is a Swift package with the Swift sources, generated UniFFI
bindings, and the static transport XCFramework. Its one outside dependency is
the public ChatKit package, used by `LatchChatAdapter`; an app that links
ChatKit itself must pin a version inside the range in
`Tools/Distribution/Package.swift`. From a Latch
checkout, run `scripts/package-latch-mobile-kit.sh dist` on a Mac with Xcode and
the Rust targets listed in `scripts/build-latch-transport-xcframework.sh`.
Use the generated archive filename and SHA-256 as the dependency pin. Rebuilding
from the same sources can produce different native bytes with a different
toolchain. The archive records the toolchain, base Git commit, native input
hashes, and checksums for all XCFramework files.

In the consuming app's build setup, check the archive against the pinned
checksum before extraction. Add the extracted `LatchMobile` directory as an
Xcode local package and link both `LatchMobileKit` and `LatchTransportNative` to
the app target. Keep the extracted dependency under the consuming build's
workspace so the package reference can be relative. The app can build with
iOS 26 or later. The binary includes arm64 devices, arm64 and x86_64 simulators,
and arm64 and x86_64 Macs for SwiftPM development.

Give the app its own keychain service, such as
`dev.cooperativ.overlord.mobile.latch`. Construct a
`KeychainDeviceIdentityStore(service:)` and pass the same store to
`PairingModel`, `NativeRemoteEnrollmentProvider`, and
`NativeRemoteLinkConnector`. Supply a recognizable `PairingModel.deviceName`,
such as “Overlord on iPhone”. The HTTP enrollment client registers it as
`ios`. Add `NSLocalNetworkUsageDescription` and the `_latch-remote._tcp`
entry in `NSBonjourServices`, plus the camera and Face ID usage descriptions if
the app uses those features.

A host app that shows one Mac at a time, as Latch Mobile does, can instead use
the several-Mac `PairingModel(identities:devices:notificationKeys:…)` with a
`KeychainDeviceIdentityRing` and one `AppModel`; see "Several Macs" below. The
rest of this section is for hosts that keep a model per Mac.

Use a separate `KeychainPairedDeviceStore(service:account:)` whose account
includes the verified Mac public key for each saved host. A new pairing can
start with a `MemoryPairedDeviceStore`, then move the confirmed record to the
slot for `record.mac.publicKey`. Keep one linked `AppModel` per active host,
with the same `RemotePathReporter` passed to it and its native connector.
Scope the folder, model, presentation, and path-metrics store keys or suites
to the host. For conversation content that must stay in memory, pass
`conversationStorage: { _, _ in MemoryConversationStoreStorage() }` to
`AppModel`. The factory receives the paired record and session ID, so callers
can also supply their own account- and host-scoped cache. When using
`ConversationStore` directly, pass the storage in its initializer.

### Waiting messages, steering and writes

The host app owns the queue. `ConversationStore.waitingMessages` lists every
message the host holds, whether or not the host lets it change, then those
waiting on this phone, in the order they go out. Each appears once, by item id,
whichever of the host's receipt and row arrives first. Draw the transcript
without `waitingItemIDs`. `canChange` and `holdReason` say whether Edit,
Remove and Steer are offered, held with a reason or absent; `activity` says
what is being done to it. Draft steers the turn has not shown are
`pendingSteers`, never waiting messages. Withdrawn text the draft cannot take
yet, because files are staged, a request is waiting or a message is on its
way, waits in `returnedTexts` until `adoptReturnedText(_:)`. Through the
adapter it is an operation row whose Edit adds it to the draft. Send goes
through `sendNow(text:)`, which never lets a message wait. Clear `isWritable`
when the device's grant or binding no longer allows writes, and call
`discardUnsentContent()` when access is revoked.

`LatchChatAdapter` draws a row's location and activity, and pending steers
apart from the queue. That needs ChatKit 1.2.0, the first release with
`ChatWaitingMessage.location` and `ChatSnapshot.pendingSteers`. Host timing is
capability-driven; preserve the offered queue destination on submission and
never silently downgrade it after a race. See the [queue protocol and
compatibility notes](../../docs/REMOTE_SDK.md#queued-messages) and
[user controls](../../docs/GETTING_STARTED.md#queue-a-message-from-latch-mobile).

When the caller needs a fresh session list and also uses the model's
conversation stores, call `try await model.reloadSessions()`. The result and
the observable session list come from the same gateway response. Apps with
their own saved-chat catalog can initialize the model with
`loadsSavedChatCatalog: false` to skip fetching Latch's catalog during link
startup and session refreshes. Per-chat status and resume remain available
through `LatchGateway`.

## Pairing

In Latch Desktop, configure the control plane, turn Remote Access on, and
select **Pair a Device**. Scan or paste the five-minute Remote Link JSON code.
It contains:

- the HTTPS control-plane address and opaque enrollment ID;
- the Mac's pinned static public key;
- a short-lived service-visible admission code;
- an independent 256-bit QR-only enrollment secret;
- an expiry and bounded Mac display name.

The phone first validates all fields and lifetime. The native transport claims
the provisional enrollment, opens WSS, and performs Noise XX with the QR-only
secret mixed into the prologue. Both endpoints then show words derived from
the authenticated transcript. Verify they match and approve the named phone on
the Mac. The phone persists a record only after it receives the encrypted
receipt containing the exact enrollment, both endpoint keys, permission, and
grant revision.

Camera permission is optional because the same new Remote Link code can be
pasted. The app never accepts an old phrase, gateway bearer, or caller-supplied
network destination.

### Several Macs

Settings → Remote access lists every paired Mac and adds another. With more
than one, the Mac's name at the top of the session list switches between them.
There is one live link, to the Mac in use: `AppModel.prepareToSwitch(to:)` drops
the first Mac's sessions, conversations, terminals, and gateway before the
second connects, and a request made for one Mac is refused a channel to
another. Unsent messages stay saved with the Mac they were written for.

Each pairing is separate: its own record (keyed by the Mac's pinned public key),
Noise identity, control-plane credential, alert key, and default folder.
Unpairing or a revoke therefore affects that Mac alone. Pairing the same Mac
again replaces its record and revokes the earlier enrollment. A phone upgraded
from a one-Mac build keeps its pairing, identity, and alert key.

A `latch://sessions/<id>` link does not say which Mac it is for. When the Mac in
use has no such session, the app offers to look on the other paired Macs.

## Connectivity and authorization

The native provider races authenticated LAN with WSS and keeps the first
authenticated link. Both carriers use the same Rust Noise/Yamux implementation
and pinned keys. WSS uses platform certificate validation; the relay sees only
bounded ciphertext and an identity-free room claim.

Each logical stream is authorized by the Mac's current `observe`,
`interact`, or `control` grant. The app also checks the latest grant before
showing actions. A missing or stale grant fails closed. Terminal access
requires `control` plus iOS device-owner authentication and takes the
session's exclusive terminal surface.

Stopping a session is a `control` action as well, and the one the app always
confirms by name first. The Sessions list offers **Stop** on a running row by
swipe or long press, sends `POST /v2/sessions/{id}/stop` with no options, and
marks the row while it waits — the Mac's graceful stop takes several seconds
before it escalates. Stopping is not removing: the session stays in the list
as `exited` with what it left on screen still readable, and removal remains a
decision made at the Mac.

The phone exposes its loopback adapter only on `127.0.0.1`, protects it with
a fresh random 256-bit capability, validates the first HTTP request within a
bounded header budget, and lets the Rust provider choose the remote stream.

## Recovery and lifecycle

`RemoteLinkCoordinator` is the one owner of the paired link. Screens ask it
for gateway channels and read its snapshot; they never open connections. It
retries with full-jitter backoff (250 ms to 15 s, reset after 30 s healthy),
treats a foreground or network-path change as one immediate attempt (a link
that looks alive is probed with a bounded discovery and replaced if the probe
fails), and stops for anything a retry cannot change: authentication failure
(`pairingRequired`) or a control plane that no longer knows the pairing
(`revoked`). A relay that admits the phone without the Mac present is shown as
`macOffline` -- worded for the owner as the Mac being unavailable through the
relay, which is the only thing observed -- and retried. Discovery runs once per authenticated link; cached
session rows stay on screen marked stale while the link is down.

Backgrounding releases everything: the loopback adapter and its random
capability, the native link, conversation sockets, and any held terminal
surface. Foreground starts a new adapter with a new capability before the same
owner resumes. Push is not used to keep anything alive.

Terminals never replay input. If the transport drops under a held surface the
screen becomes *interrupted*; the gateway's bounded resume capability (from
the `attached` frame) lets the same device take the surface back for 60 s,
and only if nothing else has attached since, otherwise the person must Take
Control deliberately. Keystrokes typed just before the drop are reported as
possibly undelivered. Conversation sends reuse their durable operation ids,
ambiguous outcomes are reconciled through `operation_status`, and a receipt
the gateway no longer holds is reviewed rather than resent. Session creation
retries reuse the same request id, which the Mac scopes to this device.

Attention notifications name the session without the cloud learning it. After
each discovery the app registers a dedicated X25519 notification key, a
different one for each paired Mac, with the Mac (`PUT /v2/notifications/key`). When an agent session finishes a turn or
needs input, the Mac seals `{session id, name, what happened}` to that key with
HPKE and the control plane forwards the opaque blob with a fixed generic
sentence and `mutable-content`. The `LatchNotificationService` extension opens
it locally and rewrites the alert ("auth-refactor · Needs your input");
anything it cannot open is shown as the generic sentence. The blob does not name
its Mac; the key that opens it does. Every paired Mac can alert the phone, and
tapping an alert switches to the Mac it came from and opens that session through
the same request a `latch://` link makes.

The notification keys live in the `dev.cooperativ.latch.shared` keychain
group, `AfterFirstUnlockThisDeviceOnly`, because the extension must read it
while the phone is locked; the Noise identity and pairing record stay
`WhenUnlocked` in the app's own group. A stolen notification key reveals only
the names of sessions on its Mac that asked for attention. The APNs token is removed on
revoke or unpair.

Settings → Diagnostics runs real suspend/resume cycles through the owner and
writes content-free per-attempt stage timings to Files › Latch ›
latch-diagnostics. Its skip-LAN switch measures the relay path from a network
where the Mac is also nearby; it is a diagnostics setting, not a transport
mode. The same runner starts without a tap when the app is launched with
`-latchDiagnosticsCycles N` (plus optional `-latchDiagnosticsSkipLAN 1`,
`-latchDiagnosticsTerminal 1`, `-latchDiagnosticsPause S`), and
`-latchDiagnosticsColdOpen 1` arms one `cold_open` record for the process,
measured from the kernel's process start to a usable gateway;
`scripts/phone-diagnostics.sh` drives both over USB for the physical matrix.

## Contracts

- `apps/LatchMobile/Contract/schemas/remote-link.schema.json` is the Swift
  mirror checked into the mobile package.
- `schemas/remote-link/` is the repository source contract.
- `fixtures/remote-link/` holds positive and negative wire examples.
- `scripts/check-remote-link-contract.sh` verifies the copies and fixtures.

## Build and test

Generate the native framework after Rust transport changes:

```sh
scripts/build-latch-transport-xcframework.sh
```

Then run:

```sh
swift test --package-path apps/LatchMobile
xcodebuild -project apps/LatchMobile/App/LatchMobile.xcodeproj \
  -scheme LatchMobile -destination 'generic/platform=iOS Simulator' \
  CODE_SIGNING_ALLOWED=NO build
```

That build links the private DictationKit package by default, for the
composer's dictation mic, and needs git read access to
`cooperativ-labs/DictationKit`. Without access, set `LATCH_DICTATIONKIT=0`
for the public build with no dictation, as CI does. See
`apps/LatchMobile/Dictation/README.md`.

The Swift suites cover pairing validation, exact encrypted receipts, current
grant behavior, capability enforcement, request bounds, cancellation, gateway
operations, terminal lifecycle, and native provider behavior. A signed
physical-device build and deployed relay verification remain later cutover
gates.
