# Latch CLI releases

Latch ships a coordinated, signed macOS payload containing `latch`,
`latch-remote`, and `latchd`. Latch Desktop has an independent release
lifecycle and uses the selected CLI installation.

## Install

```bash
curl -fsSL https://raw.githubusercontent.com/jchaselubitz/Latch/main/scripts/install-cli.sh | bash
```

The installer downloads the Apple Silicon archive, verifies its
entry in `checksums.txt`, validates the payload manifest and all three code
signatures, checks the three component versions, and installs them in
`~/.local/bin`.

For a manual install:

```bash
shasum -a 256 -c checksums.txt
unzip latch-<version>-<target>.zip
install -m 755 latch latch-remote latchd ~/.local/bin/
latch doctor
```

The ZIP is Developer ID signed and Apple-notarized. The installer verifies
`checksums.txt`, the payload manifest, and the Developer ID team.

## Upgrade and repair

`latch update` verifies the complete archive before the first rename, replaces
`latch-remote` and `latchd` before replacing `latch`, and restores already
replaced siblings if a later rename fails. Existing sessions keep executing
the already-running daemon image while new sessions use the replacement.

```bash
latch update --check
latch update
latch update --force
```

A missing or mixed-version helper makes an otherwise current installation
incomplete, so update repairs it. Package-manager and app-bundle copies are
refused and must be updated by their owner.

## Publishing

Releases are signed and notarized on an Apple Silicon Mac, then published to
GitHub from that machine.

1. Set the workspace version in `Cargo.toml`, review it, and commit it.
2. Put `LATCH_CODESIGN_IDENTITY` and `LATCH_NOTARY_PROFILE` in the ignored
   repository-root `.env`, or export them. Store the notarytool credentials in
   that keychain profile on this Mac first.
3. Run `just release-desktop`.

The script builds both archives, verifies the CLI payload the installer would
accept, writes `checksums.txt`, pushes the `v<version>` tag, and creates the
GitHub release with the Apple Silicon CLI ZIP, the desktop ZIP, and
`checksums.txt`.

`just release-cli` only builds the CLI archive. It loads the same signing
settings and does not tag or publish.

The release gate is the real latchd PTY suite plus the complete workspace,
Desktop, gateway, Hub, updater, installer, and release-archive checks. The
historical tmux decisions remain in `planning/` and `docs/DECISION_*`; no tmux
source, patch, binary, or build dependency is part of the current product.

## Rollback boundary

This release cannot operate legacy tmux-hosted sessions because the fallback
binary and subprocess adapter are intentionally gone. If one must be recovered,
install the final dual-kernel release, close or export that session there, then
return to the latchd-only release. Replacing on-disk binaries never terminates
an already-running latchd session.
