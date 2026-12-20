bump-minor:
    ./scripts/bump-minor-version.sh

test-install:
    cargo install --path crates/latch --root /tmp/latch-test --force
    /tmp/latch-test/bin/latch --help

release-cli target="":
    ./scripts/release-cli.sh {{target}}

# Sign and notarize the CLI and desktop archives on this Mac, then publish
# the GitHub release that lists both.
release-desktop:
    ./scripts/release-desktop.sh

build-debug:
    cargo build --package latch

build-release:
    cargo build --package latch --release

test:
    cargo test --workspace

# The kernel's adversarial suite plus lints: run before merging anything
# under crates/latchd. See docs/LATCHD_SECURITY.md.
security-latchd:
    cargo clippy -p latchd --all-targets -- -D warnings
    cargo test -p latchd

# Qualify one agent release on this Mac, for example `just qualify codex
# 0.180.0` or `just qualify claude 2.1.360`. Needs no account. See
# docs/AGENT_QUALIFICATION.md.
qualify agent version *options:
    python3 scripts/qualify-agent.py {{agent}} {{version}} {{options}}

check:
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    just check-web

# The SDK packages, installed exactly as package-lock.json pins them. The
# build runs first: terminal-react typechecks against @latch/client's emitted
# declarations.
check-web:
    npm ci --no-audit --no-fund
    npm run build
    npm run typecheck
    npm test

# Remove Rust debug and test build artifacts.
clean:
    cargo clean --profile dev
