# Latch Desktop

Latch Desktop is the native macOS companion for the standalone `latch` CLI. It
shows, creates, opens, resizes, stops, renames, removes, and prunes local
sessions from a SwiftUI window and menu-bar extra. It never reads `~/.latch`
directly and does not own session lifetime.

The session list is the main workspace. The sidebar narrows it by state
(Running, Exited, Lost) or by what a session runs (Claude Code, Codex, Shell),
lists paired devices while remote access is on, and shows the selected CLI's
health with Refresh and Prune at hand. Select a session to open its inspector
on the right; the **Session Info** toolbar button shows and hides it. Search,
New Session, and Session Info sit on the right of the toolbar. The menu-bar
extra opens a small window with every session, update status, and New Session.

On macOS 26 and later the window uses Liquid Glass; earlier systems get the
same layout with standard materials.

Use **File → New Session…** to create a session and **Latch → Settings…** (or
Command-Comma) to choose the default terminal Latch uses for attachments.
Terminal, iTerm2, and Ghostty are built-in options. Choose **Custom** to select
any other `.app`; Latch resolves its bundled executable and lets you set the
safe argument template it needs to launch `latch attach`.

Settings also chooses whether a session opens as a **New Window** or a **New
Tab**, and whether it **opens in the background** instead of taking focus. The
**Open in …** control is a split button: clicking it uses that default, and its
menu opens a single session the other way without changing the setting. Terminal
and iTerm2 support both shapes; Terminal has no scripting command for tabs, so a
tab is opened with a Command-T keystroke, which asks for Automation access to
System Events once and falls back to a new window if that is refused. Ghostty
cannot be told to open a tab from another app, and a custom terminal is launched
entirely by its argument template, so both always open whatever their launch
arguments produce. Background opens leave the terminal behind the app you were
using; a Terminal tab may flash briefly so Command-T can run.

## Remote access

Settings → Remote Access turns on a paired-phone gateway: the app spawns one
shared gateway owner and one independently supervised link helper per active
pairing. Each link helper owns its outbound WSS connection to the opaque relay
and authenticated LAN entry point, establishes one pinned Noise XX link,
multiplexes bounded logical streams with Yamux, and forwards only authorized
streams to the single loopback-only `latch serve` gateway. Each
paired device's row separates two decisions — a base Observe/Interact picker
and an explicit "Allow terminal" switch mapped to the `control` permission —
new pairings begin with both Control and terminal access enabled, and a change
to either takes effect immediately, including on a connection that is already
open. Enrollment uses a five-minute QR payload with a service admission code
and a separate QR-only secret; the owner compares transcript-derived words and
approves the exact proposed phone key before the grant is committed.

The phone can only reach a Mac that is running Latch Desktop and awake. The
next objective adds connection-aware sleep prevention and mobile lifecycle
recovery; this objective establishes the secure link, enrollment, capability
adapter, and live authorization boundary. `docs/REMOTE_ACCESS_DESKTOP.md` is
the full design record.

## Uninstalling

Choose **Latch → Uninstall Latch…**. The preview shows the CLI path Desktop
currently uses and inventories its Latch home without contacting the control
plane. Select **Allow Latch to stop running sessions** only if you are ready
to end their agent or terminal processes. Select **Keep nonsecret Latch
history and settings** to retain history and Desktop preferences. Both modes
remove credentials and attempt to revoke this Mac’s remote access.

Choose **Quit and Uninstall**. After Desktop exits, a bundled helper runs the
selected CLI and displays local cleanup, remote revocation, and Desktop
preferences separately. Keep the helper open until it displays the results.
Then use **Show App in Finder**, close the helper, and move that copy to Trash.
For a translocated copy, find the original app in Finder. Finder may require
permission to remove an app from a managed or read-only location.

Moving Latch to Trash alone leaves the CLI and its local data, credentials, and
remote registrations in place. If the menu is unavailable, quit Desktop, run
`uninstall --dry-run` and then `uninstall` using the selected CLI’s full path,
and follow the [manual Desktop cleanup steps](../../docs/UNINSTALL_CONTRACT.md#manual-desktop-cleanup).

If cleanup is incomplete, use the displayed step details to resolve the issue
and retry with the same CLI and Latch home. Reinstall a verified CLI if the
original executable was removed. If remote revocation is unconfirmed, use
**Show Saved CLI Result** and give that report to the control-plane operator
for [offline recovery](../../docs/UNINSTALL_CONTRACT.md#independent-operator-recovery).
The report contains recovery identifiers and contains no credentials.

## Development

Open `Package.swift` in Xcode 15 or newer and run the `LatchDesktop` scheme on
macOS 13 or newer. On first launch the app asks the user's login shell to run
`where latch`, presents every executable path it returns, and saves the path the
user chooses. When no CLI is found, the setup flow presents the standalone CLI
install command and can run it in Terminal. The same discovery, selection, and
installation controls remain available in Settings. Settings also shows the
selected CLI and latchd versions, reports `latch doctor` findings, and can
check for or install a CLI update when that installation advertises
`selfUpdate` support.

To assemble a local Apple Silicon `.app` with no bundled CLI, run:

```sh
apps/LatchDesktop/build-app.sh
open apps/LatchDesktop/.build/release/Latch.app
```

For a distributable build, use a **Developer ID Application** certificate and
notarize it. Signing alone identifies the developer but does not make a new app
trusted by Gatekeeper. First import the certificate into your keychain and save
Apple-notary credentials in a keychain profile (for example with
`xcrun notarytool store-credentials`). Then run:

```sh
LATCH_CODESIGN_IDENTITY='Developer ID Application: Your Company (TEAMID)' \
LATCH_NOTARY_PROFILE='latch-notary' \
LATCH_APP_ARCHIVE='dist/Latch-macos.zip' \
apps/LatchDesktop/build-app.sh
```

The script signs the Apple Silicon app, submits a ZIP archive to Apple, staples the
accepted ticket to the app, verifies the signature and Gatekeeper assessment,
and recreates the archive with the stapled app. The ZIP contains only
`Latch.app`; `LATCH_NOTARY_PROFILE` requires `LATCH_CODESIGN_IDENTITY`.

For a signed local build without notarization, set only
`LATCH_CODESIGN_IDENTITY`. A locally-built ad-hoc or unsigned app will continue
to show Gatekeeper warnings when opened outside a developer workflow.

## Updating in place

Latch Desktop updates itself from the same GitHub release the CLI is published
to. **Latch → Check for Updates…** (also in the menu-bar extra) compares
`CFBundleShortVersionString` with the newest release and downloads the
`Latch-<version>-macos.zip` attached to it in the background. Once downloaded,
the menu-bar item changes to **Update Latch**; selecting it installs and
relaunches. Settings has a *Check for updates automatically* toggle; automatic
checks run at launch and once a day without interrupting the user.

Installing expands the archive with `ditto` into a replacement directory on the
app's own volume, requires the download to be signed by the same Team ID as the
running app and to pass Gatekeeper assessment, then swaps the bundle with
`replaceItemAt`. **Install and Relaunch** closes the update sheet, quits Latch,
and reopens the replacement through normal Launch Services once the old process
has exited. Sessions are owned by their workers, so they keep running across the
relaunch.

Two cases are refused before anything is downloaded: an app running from a
quarantine translocation mount (move it to Applications first) and an app in a
directory the user cannot write.

`build-app.sh` stamps the workspace version from `Cargo.toml` into the bundle
before signing it. A bundle built without that stamp reports the placeholder
version in `Info.plist` and would offer itself an update forever.

## Publishing a desktop release

Desktop release publishing deliberately does not change the version. First run
the normal version-bump workflow, review and commit the result. Then supply the
Developer ID identity and notarytool keychain profile and run:

```sh
just release-desktop
```

The script reads `LATCH_CODESIGN_IDENTITY` and `LATCH_NOTARY_PROFILE` from the
ignored repository-root `.env`; environment variables supplied at invocation
time take precedence. Do not commit the `.env` file.

The release script refuses a dirty worktree, removes any previous local
`apps/LatchDesktop/.build/release/Latch.app` bundle, notarizes and staples
`dist/Latch-<version>-macos.zip`, creates an annotated `v<version>` tag on the
current commit, then pushes both the current branch and that tag to `origin`.

Pushing the tag is what starts the CLI release workflow, and that workflow is
what creates the GitHub Release. The desktop archive is notarized on this
machine rather than in CI, so the script then waits for the release to appear
and attaches `Latch-<version>-macos.zip` with `gh`. It adds the desktop digest
to the release's `checksums.txt` instead of publishing a fifth sidecar asset.
Without that attachment the in-app updater has nothing to find; if the upload
does not happen the script prints the recovery commands.

A complete release contains exactly the Apple Silicon desktop ZIP, the Apple
Silicon CLI ZIP, and `checksums.txt`. The CLI is installed independently. The
app validates protocol version 2 and requires CLI version `0.2611190925.0` or
newer before its first refresh; this is the first release with the
provider-aware commit-message settings the app manages. A self-update
initiated in Settings delegates to `latch update`, which atomically replaces
the CLI, the remote-access helper, and its pinned latchd payload.

The Swift package tests cover the current list, stop, resize, doctor,
capabilities, and update JSON contracts; manifest wire names; terminal command
escaping/template parsing; the per-terminal window/tab support matrix and its
new-window fallback; background-launch AppleScript that omits `activate`; and
the updater's release resolution, version ordering, and pre-download refusals.
Run them on macOS with:

```sh
swift test --package-path apps/LatchDesktop
```

## Attention

The **Attention** item in the sidebar lists every session that is blocked and
waiting, read through `latch attention list` and `watch`. Session rows and the
menu bar show the same status line, for example "Waiting for directory trust ·
3 min · Open terminal". Desktop never opens a terminal on its own.

Local notifications are posted only with `latch config attention.watchdog on`
(the default, `shadow`, records incidents without notifying). There is one per
incident, with generic text, and it is removed when the incident clears.
Settings › Attention holds the category switches, the opt-in stall advisory and
the muted sessions. Notifications need the bundled app: a `swift run` binary
posts none.

`latch://sessions/<session-id>` selects that session.
