//! Loopback HTTP/WebSocket gateway for remote Latch clients.
//!
//! `latch serve` is a subcommand of the existing binary, not a second product.
//! It speaks the protocol-major-2 contracts over `/v2` and wraps `latch attach`
//! under a per-client PTY for the terminal channel.
//!
//! The gateway speaks plaintext HTTP, so the bearer token is only safe on
//! loopback. A non-loopback bind is refused outright; there is no opt-in.
//! Remote devices reach the gateway through the Remote Link proxy, which
//! authenticates the device and injects the bearer on loopback. An SSH tunnel
//! to the loopback bind is the other supported remote path.

mod attachments;
pub mod attention;
pub(crate) mod auth;
mod contract;
mod conversation;
pub(crate) mod directory;
mod git;
mod http;
mod overlord;
mod paging;
mod pty;
pub(crate) mod routes;
pub(crate) mod shared_files;
mod terminal;

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{bail, Context};

use crate::session::paths::LatchHome;

pub use attention::{
    acknowledge as acknowledge_attention, pending_events as pending_attention_events,
};
pub(crate) use auth::load_token;
pub use auth::mint_token;
/// The agent kinds a remote caller may name at creation; the create
/// boundary in `cli::create` launches by this same vocabulary.
pub use contract::{
    AgentModel, AgentModelCatalog, SavedChatList, SavedChatStatus, SavedChatSummary,
    SavedChatTarget, SessionAgent,
};
pub(crate) use conversation::ensure_observation;

/// How the gateway should bind and authenticate.
pub struct ServeOptions {
    /// Latch state root.
    pub home: LatchHome,
    /// Listen address. Loopback by default.
    pub bind: SocketAddr,
    /// File holding the bearer token.
    pub token_file: PathBuf,
    /// Optional structured readiness document for a supervising helper.
    pub ready_file: Option<PathBuf>,
    /// `latch` executable used to spawn `attach` under a PTY.
    pub latch_bin: PathBuf,
    /// Stop when the supervising helper exits, including after a crash.
    pub exit_with_parent: bool,
}

/// Mints a token if needed, then serves until interrupted.
///
/// When it stops cleanly and sessions are still running, the last thing it
/// does is start the headless watchdog owner (owner decision, 2026-12-14),
/// so watching continues. See [`crate::watchdog::owner::hand_off`] for the
/// lock ordering.
pub fn serve(options: ServeOptions) -> anyhow::Result<()> {
    refuse_non_loopback(&options)?;
    let lease = crate::session::lifecycle::ServiceLease::acquire(&options.home)?;
    // A gateway is an owner: it starts no other owner, at any point.
    crate::watchdog::owner::mark_owner_process();
    if options.exit_with_parent {
        install_parent_watchdog(options.home.clone())?;
    }
    if !options.token_file.is_file() {
        let token = mint_token(&options.token_file)?;
        eprintln!(
            "minted bearer token at {}\n{token}",
            options.token_file.display()
        );
    }
    let home = options.home.clone();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("cannot start the serve runtime")?;
    let result = runtime.block_on(async {
        tokio::select! {
            result = http::run(options) => result,
            _ = lease.wait_for_removal() => Ok(()),
        }
    });
    // Everything the gateway ran on holds the Conversation Hub, and the Hub
    // holds the gateway lock. Stop the runtime first so the lock is released
    // before the next owner is asked to take it; a task that will not stop
    // within the bound dies with this process a moment later, and the new
    // owner waits for the lock for longer than that.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    if result.is_ok() && !crate::session::lifecycle::removal_in_progress(&home) {
        crate::watchdog::owner::hand_off(&home);
    }
    result
}

/// A graceful HTTP shutdown can wait indefinitely for an existing WebSocket.
/// Parent loss means the dedicated supervisor was killed, so this watchdog
/// terminates the gateway process outright and lets the kernel release the
/// Conversation Hub advisory lock for the replacement owner.
#[cfg(unix)]
fn install_parent_watchdog(home: LatchHome) -> anyhow::Result<()> {
    let parent = unsafe { libc::getppid() };
    std::thread::Builder::new()
        .name("latch-gateway-parent".into())
        .spawn(move || loop {
            std::thread::sleep(std::time::Duration::from_millis(500));
            if unsafe { libc::getppid() } != parent {
                // The supervisor is gone (Desktop quit), but the sessions
                // live on. The headless owner waits for the lock this
                // process still holds and takes it when the process exits
                // on the next line.
                crate::watchdog::owner::hand_off(&home);
                std::process::exit(0);
            }
        })
        .context("cannot start gateway parent watchdog")?;
    Ok(())
}

#[cfg(not(unix))]
fn install_parent_watchdog(_home: LatchHome) -> anyhow::Result<()> {
    Ok(())
}

/// `latch serve` only ever binds loopback. The gateway speaks plaintext HTTP
/// and trusts loopback peers with the device grant headers the Remote Link
/// proxy injects, so a non-loopback listener would both leak the bearer and
/// let any network peer present those headers. There is deliberately no
/// opt-in flag.
fn refuse_non_loopback(options: &ServeOptions) -> anyhow::Result<()> {
    if options.bind.ip().is_loopback() {
        return Ok(());
    }
    bail!(
        "refusing to bind {}: latch serve speaks plaintext HTTP and only listens on loopback. \
         Use Remote Link (latch remote-access) or an SSH tunnel to 127.0.0.1 for remote access.",
        options.bind
    );
}

pub(crate) mod commit_message_provider;
