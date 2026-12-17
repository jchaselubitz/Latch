//! `latch` — persistent terminal sessions.
//!
//! One binary: the CLI, plus hidden `__launch` and `__conversation-hook` entry
//! points for session spawn and Claude Code hooks.
//!
//! Bare `latch` creates a persistent shell and attaches to it, because the
//! intended adoption path is pointing a terminal profile's command at this
//! binary. That makes startup cost a product requirement rather than a
//! nice-to-have: it is paid on every new window.
//!
//! Behaviour behind each arm lives in [`latch::cli`].

use std::io::{Read, Write};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use latch::attention::contract::{
    AttentionCategory, AttentionNoteCode, AttentionStatus, AttentionUrgency, AttentionWatchAgent,
};
use latch::cli::attach::{self, AttachOptions, RetryPolicy};
use latch::cli::attention::{self as attention_cli, PrefsChange};
use latch::cli::create::{self, CreateOptions, ManifestOptions};
use latch::cli::json::{CreateError, CreateErrorReport, CreateReport, CreatedSession};
use latch::cli::manage::{
    self, ConfigRequest, DoctorOptions, InspectOptions, ListOptions, PruneOptions, RemoveRequest,
    RenameRequest, ResizeRequest, StopRequest,
};
use latch::cli::nesting::{self, NestingDecision};
use latch::cli::open::{self, OpenBehavior, OpenRequest};
use latch::cli::remote_access::{self, DevicePermission};
use latch::cli::update::{self, UpdateOptions};
use latch::engine::SurfaceRelease;
use latch::engine::PROTOCOL_VERSION;
use latch::session::manifest::{DisplayMetadata, TerminalSize};
use latch::session::paths::LatchHome;

fn main() -> Result<()> {
    let cli = Cli::parse();
    dispatch(cli.command)
}

#[derive(Parser)]
#[command(
    name = "latch",
    version,
    about = "Persistent terminal sessions that outlive the window showing them.",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

// The M1 command surface (`IMPLEMENTATION_PLAN.md`, M1 "CLI" items 9–13).
//
// Every read command takes `--json` so that Overlord and other callers never
// have to parse human output.
//
// Kept as a plain comment rather than a doc comment: clap would promote a doc
// comment here into the binary's `--help` summary, replacing the `about` above.
#[derive(Subcommand)]
enum Command {
    /// Create a persistent shell session and attach to it.
    Shell {
        /// Display name; derived from cwd and command when omitted.
        #[arg(long)]
        name: Option<String>,
        /// Human title (e.g. a mission title).
        #[arg(long)]
        title: Option<String>,
    },
    /// Create a session running a specific command, then attach to it.
    Run {
        /// Display name; derived from cwd and command when omitted.
        #[arg(long)]
        name: Option<String>,
        /// Human title (e.g. a mission title).
        #[arg(long)]
        title: Option<String>,
        /// The command and its arguments, after `--`.
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Create a session from a launch manifest supplied on stdin.
    ///
    /// Built at M1 rather than M3 because M3's Overlord execution provider uses
    /// this same path, and because it keeps launch secrets out of argv from the
    /// first day rather than after a migration.
    Create {
        /// Path to the manifest, or `-` for stdin.
        #[arg(long, value_name = "PATH")]
        manifest_file: String,
        /// Emit machine-readable JSON and do not attach.
        ///
        /// Overlord's execution provider creates, then opens a viewer separately
        /// (`planning/OVERLORD_INTEGRATION.md`).
        #[arg(long)]
        json: bool,
        /// Idempotency key (a hyphenated UUID): create at most one session
        /// for it.
        ///
        /// A repeat call with the same id and the same launch returns the
        /// session the first call started, launching nothing; with `--json`
        /// the report then carries `"reused": true`. The same id with a
        /// different directory, program, or arguments starts nothing and
        /// fails with code `request_id_conflict` (exit status 65). Without
        /// this flag `create` behaves exactly as before.
        #[arg(long, value_name = "UUID")]
        request_id: Option<String>,
    },
    /// Open an existing session in a terminal viewer.
    ///
    /// This only opens an attachment. It never starts, stops, or otherwise
    /// changes the session process.
    Open {
        /// Session id or name.
        session: String,
        /// Viewer to open (currently `iterm`).
        #[arg(long, name = "VIEWER")]
        with: String,
        /// Open as a `window` or a `tab`.
        ///
        /// Defaults to `open.behavior` in `~/.latch/config.toml`, then to
        /// `window`. Callers that hold their own preference (Overlord, Latch
        /// Desktop) pass it here instead of relying on the stored default.
        #[arg(long = "as", value_name = "SHAPE")]
        open_as: Option<String>,
        /// Open the viewer without bringing it to the front.
        ///
        /// Without this or `--foreground`, `open.background` in
        /// `~/.latch/config.toml` decides, then foreground.
        #[arg(long, conflicts_with = "foreground")]
        background: bool,
        /// Bring the viewer to the front, overriding `open.background`.
        #[arg(long)]
        foreground: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Attach this terminal to an existing session.
    Attach {
        /// Session id or name.
        session: Option<String>,
        /// Reconnect automatically when the transport drops (M2).
        #[arg(long)]
        retry: bool,
    },
    /// List sessions, most recently active first.
    List {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Discover saved chats whose most recent terminal has stopped.
    SavedChats {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Resume a saved chat by its ID from latch saved-chats.
    Resume {
        /// Host-owned chat ID.
        chat_id: String,
        /// Reuse this operation UUID to recover an interrupted response.
        #[arg(long, value_name = "UUID")]
        request_id: Option<String>,
        /// Print the new terminal as JSON without attaching.
        #[arg(long)]
        json: bool,
    },
    /// Show everything known about one session.
    Inspect {
        /// Session id or name.
        session: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Terminate one session, or every live session with --all --yes.
    Stop {
        /// Session id or name.
        #[arg(required_unless_present = "all", conflicts_with = "all")]
        session: Option<String>,
        /// Stop every currently running session. Requires --yes.
        #[arg(long, requires = "yes")]
        all: bool,
        /// Confirm a stop-all request.
        #[arg(long)]
        yes: bool,
        /// Skip the graceful signal and force the stop immediately.
        #[arg(long)]
        force: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove one session and its retained screen and metadata.
    Remove {
        /// Session id or name.
        session: String,
        /// Stop a live session before removing it.
        #[arg(long)]
        force: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change a session's display name.
    Rename {
        /// Session id or current name.
        session: String,
        /// The new name.
        name: String,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Set a session's size explicitly, overriding controller-driven resize.
    Resize {
        /// Session id or name.
        session: String,
        /// Columns.
        #[arg(long)]
        cols: u16,
        /// Rows.
        #[arg(long)]
        rows: u16,
        /// Hold this size against controller changes (decision D4).
        #[arg(long)]
        pin: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Reclaim directories for exited and lost sessions.
    ///
    /// Recently exited sessions are kept: attaching to one still paints its
    /// last screen, and reclaiming it is what makes that screen unavailable.
    Prune {
        /// Show what would be reclaimed without reclaiming it.
        #[arg(long)]
        dry_run: bool,
        /// Reclaim exited sessions regardless of how recently they ended.
        #[arg(long)]
        all: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Check the local installation and report anything wrong with it.
    Doctor {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Read or write non-secret preferences in `~/.latch/config.toml`.
    Config {
        /// Preference key.
        key: Option<String>,
        /// New value; omit to read.
        value: Option<String>,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Remove the selected Latch home and verified CLI installation.
    Uninstall(latch::cli::uninstall::Options),
    /// Update the CLI and bundled payload.
    ///
    /// The complete archive is verified before `latch`, `latch-remote`, or
    /// `latchd` is replaced, and package-manager-owned copies
    /// are refused.
    Update {
        /// Report what is available without installing it.
        #[arg(long)]
        check: bool,
        /// Install the published release even when it is not newer.
        #[arg(long)]
        force: bool,
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Report the protocol versions and features this build supports.
    ///
    /// This is engine discovery for launch providers and the `/v2` gateway. It
    /// is not a conversation surface: the session-level capability command was
    /// removed with the rest of the protocol-major-1 conversation CLI.
    Capabilities {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Serve a loopback HTTP/WebSocket gateway for local clients.
    ///
    /// The gateway speaks plaintext HTTP, so the bearer token is only safe on
    /// loopback. Non-loopback bind addresses are refused. Remote devices reach
    /// the gateway through Remote Link (`latch remote-access`), or an SSH
    /// tunnel to this loopback port.
    Serve {
        /// Listen address. Must be a loopback address.
        #[arg(long, default_value = "127.0.0.1:4610")]
        bind: String,
        /// Bearer token file. Defaults to `$LATCH_HOME/serve.token`.
        #[arg(long, value_name = "PATH")]
        token_file: Option<String>,
        /// Write structured readiness JSON after the loopback listener is bound.
        ///
        /// Intended for a supervising desktop helper. The document never
        /// contains the gateway token.
        #[arg(long, value_name = "PATH")]
        ready_file: Option<String>,
        /// Exit when the process that launched this gateway disappears.
        /// Internal to the Remote Link supervisor.
        #[arg(long, hide = true)]
        exit_with_parent: bool,
        #[command(subcommand)]
        command: Option<ServeCommand>,
    },
    /// Read and manage the attention inbox: blockers a session cannot report
    /// itself, such as a directory-trust prompt.
    ///
    /// The watchdog that finds them runs in `latch serve` or, when no gateway
    /// is running, in a background owner that `latch` starts while sessions
    /// run. `attention.watchdog = "off"` in `~/.latch/config.toml` turns all of
    /// it off. Every subcommand takes `--json`; its output carries a `schema`
    /// name and `protocolVersion`.
    Attention {
        /// Emit machine-readable JSON.
        #[arg(long, global = true)]
        json: bool,
        #[command(subcommand)]
        command: AttentionCommand,
    },
    /// Serve the attention inbox to an MCP client (an assistant) on standard
    /// input and output.
    ///
    /// The client acts as one destination, created first with `latch
    /// attention destinations add --kind mcp`; its grants decide which tools
    /// it may call and its session filter what they return. Results hold
    /// incident metadata only. See docs/INTEGRATIONS.md.
    Mcp {
        /// Destination id (`dst_...`) this client acts as.
        #[arg(long, value_name = "ID")]
        destination: String,
    },
    /// Configure Mac-held commit-message provider (Gemini or OpenRouter), key and model.
    CommitMessage {
        #[command(subcommand)]
        command: CommitMessageCommand,
    },
    /// Manage local Remote Link identity and controller grants.
    RemoteAccess {
        #[command(subcommand)]
        command: RemoteAccessCommand,
    },
    /// Launch a child from an ephemeral private FIFO. Internal only.
    #[command(hide = true, name = "__launch")]
    Launch {
        /// FIFO carrying the launch manifest.
        #[arg(long, value_name = "PATH")]
        manifest_fifo: String,
    },
    /// Capture one Claude hook record. Internal only.
    #[command(hide = true, name = "__conversation-hook")]
    ConversationHook {
        /// Observer plugin version baked into this hook command at
        /// plugin-generation time. Defaults to 1 (the pre-`Stop`-hook
        /// observer) for command lines written before this flag existed.
        #[arg(long, default_value_t = 1)]
        observer_version: u32,
    },
    /// Serve one request from Latch's Claude bridge module. Internal only.
    #[command(hide = true, name = "__conversation-bridge")]
    ConversationBridge {
        /// `hello`, `event`, or `take`.
        action: String,
    },
    /// Capture one Codex source binding or observation record. Internal only.
    #[command(hide = true, name = "__codex-conversation-hook")]
    CodexConversationHook,
    #[command(hide = true, name = "__codex-app-server")]
    CodexHost {
        program: String,
        socket: std::path::PathBuf,
    },
    #[command(hide = true, name = "__codex-session")]
    CodexSession {
        session_dir: std::path::PathBuf,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// Capture one Cursor hook record. Internal only.
    #[command(hide = true, name = "__cursor-conversation-hook")]
    CursorConversationHook,
    /// Run the headless watchdog owner `latch create` starts when no gateway
    /// holds the Conversation Hub. Internal only.
    #[command(hide = true, name = "__watchdog-owner")]
    WatchdogOwner,
}

#[derive(Subcommand)]
enum AttentionCommand {
    /// List open incidents with their reason, how long they have waited and
    /// what to do, plus coverage and capacity warnings.
    List {
        /// `open` (the default) or `resolved`.
        #[arg(long, value_parser = parse_code::<AttentionStatus>)]
        status: Option<AttentionStatus>,
        /// Only this category; repeat for several (needs_input, sign_in_required,
        /// connection_problem, rate_limited, agent_stopped, possibly_stalled).
        #[arg(long = "category", value_parser = parse_code::<AttentionCategory>)]
        categories: Vec<AttentionCategory>,
        /// Only this urgency; repeat for several (action_required, waiting, advisory).
        #[arg(long = "urgency", value_parser = parse_code::<AttentionUrgency>)]
        urgencies: Vec<AttentionUrgency>,
        /// Only this session (id or name); repeat for several.
        #[arg(long = "session")]
        sessions: Vec<String>,
    },
    /// Show one incident, open or resolved.
    Show {
        /// Incident id (`inc_...`).
        id: String,
    },
    /// List resolved incidents, newest first.
    History {
        /// Page token from the previous answer's `nextPage`.
        #[arg(long)]
        page: Option<String>,
        /// Incidents per page.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Record that you are looking at an incident. It stays open: an
    /// acknowledgement resolves nothing and approves nothing.
    Ack {
        /// Incident id.
        id: String,
        /// investigating, will_handle, waiting_on_someone or deferred.
        #[arg(long, value_parser = parse_code::<AttentionNoteCode>)]
        note: Option<AttentionNoteCode>,
    },
    /// Follow the journal. With `--json`, prints one JSON object per line:
    /// each event as it happens, and when `--after` is too old or from
    /// another store epoch, a `gap: true` record that carries a snapshot of
    /// the open incidents, after which it carries on from the snapshot.
    Watch {
        /// Resume after this cursor (an `asOf` or an event's `cursor`).
        /// Without it, watching starts now.
        #[arg(long)]
        after: Option<String>,
        /// Stop after this many seconds. Without it, watches until interrupted.
        #[arg(long, value_name = "SECONDS")]
        timeout: Option<u64>,
        /// Read a `local_stream` destination: its filtered events, resumed
        /// from the cursor it last acknowledged.
        #[arg(long, value_name = "ID", conflicts_with = "after")]
        destination: Option<String>,
    },
    /// Stop notifying about one session. Its incidents stay open and listed.
    Mute {
        /// Session id or name.
        session: String,
    },
    /// Notify about one session again.
    Unmute {
        /// Session id or name.
        session: String,
    },
    /// Read or change the notification preferences.
    Prefs {
        #[command(subcommand)]
        command: AttentionPrefsCommand,
    },
    /// Make the watchdog read one session as a given agent's (for an agent
    /// started inside a shell), or go back to automatic detection.
    WatchSession {
        /// Session id or name.
        session: String,
        /// Read the session as `claude` or `codex`.
        #[arg(long, value_parser = parse_code::<AttentionWatchAgent>, required_unless_present = "off", conflicts_with = "off")]
        agent: Option<AttentionWatchAgent>,
        /// Remove the explicit setting: back to automatic detection.
        #[arg(long)]
        off: bool,
    },
    /// Delete recorded incidents. One of `--history` or `--all` is required.
    ///
    /// `--history` removes resolved incidents and their events and keeps open
    /// ones. `--all` also removes open incidents, outboxes and destination
    /// cursors and starts a new store epoch; a blocker that is still present
    /// appears again as a new incident, and every watcher resyncs from a
    /// snapshot. Asks first, unless `--yes`; `--json` needs `--yes`.
    Clear {
        /// Remove resolved incidents and their events.
        #[arg(long, conflicts_with = "all")]
        history: bool,
        /// Remove everything, open incidents included.
        #[arg(long)]
        all: bool,
        /// Do not ask for confirmation.
        #[arg(long)]
        yes: bool,
    },
    /// Manage destinations: who else may read or be sent attention. Each
    /// MCP client, webhook and local stream is one, created explicitly, with
    /// no grants unless given.
    Destinations {
        #[command(subcommand)]
        command: AttentionDestinationsCommand,
    },
}

#[derive(Subcommand)]
enum AttentionDestinationsCommand {
    /// List destinations with their grants, state and session filter.
    List,
    /// Show one destination.
    Show {
        /// Destination id.
        id: String,
    },
    /// Create a destination. Prints an MCP client's bearer token or a
    /// webhook's signing secret once.
    Add {
        /// `mcp` (an MCP client), `webhook` (signed HTTPS POSTs) or
        /// `local_stream` (read with `latch attention watch --destination`).
        #[arg(long, value_parser = ["mcp", "webhook", "local_stream"])]
        kind: String,
        /// Grant observeIncidents: read incidents, history and sessions (an
        /// MCP client), or be sent events (a webhook or local stream).
        #[arg(long)]
        observe: bool,
        /// Grant manageIncidents: acknowledge incidents (MCP clients only).
        #[arg(long)]
        manage: bool,
        /// Webhook URL. HTTPS only.
        #[arg(long)]
        url: Option<String>,
        /// Webhook for local testing: allows plain HTTP and loopback or
        /// private addresses. Link-local and metadata addresses stay refused.
        #[arg(long)]
        allow_local_testing: bool,
        /// Only this category; repeat for several. Default: every category.
        #[arg(long = "category", value_parser = parse_code::<AttentionCategory>)]
        categories: Vec<AttentionCategory>,
        /// Only this urgency; repeat for several. Default: action_required
        /// and advisory (`waiting` is status only).
        #[arg(long = "urgency", value_parser = parse_code::<latch::attention::contract::AttentionUrgency>)]
        urgencies: Vec<latch::attention::contract::AttentionUrgency>,
        /// Only this event type (opened, updated, acknowledged, resolved);
        /// repeat for several. Default: every type.
        #[arg(long = "event-type", value_parser = parse_code::<latch::attention::contract::AttentionEventType>)]
        event_types: Vec<latch::attention::contract::AttentionEventType>,
        /// Every session, present and future.
        #[arg(long, conflicts_with = "sessions")]
        all_sessions: bool,
        /// Only this session (id or name); repeat for several.
        #[arg(long = "session")]
        sessions: Vec<String>,
    },
    /// Send a synthetic event (`synthetic: true`) to a webhook now, or queue
    /// one for a local stream's next read.
    Test {
        /// Destination id.
        id: String,
    },
    /// Stop serving a destination until resumed; its requests get an error.
    Pause {
        /// Destination id.
        id: String,
    },
    /// Serve a paused destination again.
    Resume {
        /// Destination id.
        id: String,
    },
    /// Revoke a destination for good: its token stops working at once.
    Revoke {
        /// Destination id.
        id: String,
    },
}

#[derive(Subcommand)]
enum AttentionPrefsCommand {
    /// Print the preferences.
    Get,
    /// Change the preferences.
    Set {
        /// Stop notifying about a category; repeat for several.
        #[arg(long = "mute-category", value_parser = parse_code::<AttentionCategory>)]
        mute_categories: Vec<AttentionCategory>,
        /// Notify about a category again; repeat for several.
        #[arg(long = "unmute-category", value_parser = parse_code::<AttentionCategory>)]
        unmute_categories: Vec<AttentionCategory>,
        /// Turn the possibly-stalled advisory `on` or `off`.
        #[arg(long, value_parser = parse_on_off)]
        stall: Option<bool>,
        /// Seconds without progress before the advisory (at least 60).
        #[arg(long, value_name = "SECONDS")]
        stall_after: Option<u64>,
        /// Replace every preference with this `latch.attention.preferences/1`
        /// document (a path, or `-` for stdin).
        #[arg(long, value_name = "PATH", conflicts_with_all = ["mute_categories", "unmute_categories", "stall", "stall_after"])]
        file: Option<String>,
    },
}

fn parse_on_off(value: &str) -> Result<bool, String> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("must be on or off".to_owned()),
    }
}

/// Parses a contract code (`needs_input`, `claude`, ...) by its wire spelling.
fn parse_code<T: serde::de::DeserializeOwned>(value: &str) -> Result<T, String> {
    serde_json::from_value(serde_json::Value::String(value.to_owned()))
        .map_err(|_| format!("unknown value `{value}`"))
}

#[derive(Subcommand)]
enum CommitMessageCommand {
    /// Set or replace a provider key in macOS Keychain (hidden terminal prompt).
    SetKey {
        /// Read one line from stdin instead of the hidden terminal prompt.
        #[arg(long)]
        stdin: bool,
        /// `gemini` or `openrouter`; defaults to the active provider.
        #[arg(long)]
        provider: Option<String>,
    },
    /// Remove a provider's dedicated credential from Keychain.
    RemoveKey {
        /// `gemini` or `openrouter`; defaults to the active provider.
        #[arg(long)]
        provider: Option<String>,
    },
    /// Show noninteractive local configuration readiness; never contacts a provider.
    Status {
        /// Emit machine-readable JSON (no key material).
        #[arg(long)]
        json: bool,
    },
    /// Show or switch the active provider (`gemini` or `openrouter`).
    Provider { value: Option<String> },
    /// Show or set a non-secret model, picked up on the next request.
    Model {
        value: Option<String>,
        /// `gemini` or `openrouter`; defaults to the active provider.
        #[arg(long)]
        provider: Option<String>,
        /// Return to the provider's default model.
        #[arg(long, conflicts_with = "value")]
        reset: bool,
    },
    /// Show or set OpenRouter provider routing. Without an order, OpenRouter
    /// selects the provider.
    Routing {
        /// Comma-separated OpenRouter provider slugs to try in order;
        /// an empty string clears the order.
        #[arg(long, value_name = "SLUGS")]
        order: Option<String>,
        /// Whether OpenRouter may use other providers when the listed ones fail.
        #[arg(long, value_name = "BOOL")]
        allow_fallbacks: Option<bool>,
        /// Return to automatic provider selection.
        #[arg(long)]
        reset: bool,
    },
}

#[derive(Subcommand)]
enum ServeCommand {
    /// Mint or rotate the bearer token required by every connection.
    Token,
}

#[derive(Subcommand)]
enum RemoteAccessCommand {
    /// Enable the local remote-access service and create the Mac identity.
    Enable,
    /// Report the Remote Link lifecycle state and Mac identity.
    Status {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Disable new remote-access connections.
    Disable,
    /// List paired devices without revealing their identity keys.
    Devices {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Change a paired device's permission.
    Grant {
        /// Opaque paired-device identifier.
        device_id: String,
        /// observe, interact, or control.
        #[arg(value_parser = parse_remote_permission)]
        permission: DevicePermission,
    },
    /// Immediately revoke a paired device.
    Revoke {
        /// Opaque paired-device identifier.
        device_id: String,
    },
    /// Share an absolute directory with a paired Control device.
    ShareRoot {
        device_id: String,
        path: std::path::PathBuf,
    },
    /// List locally configured shares, including shares that are no longer usable.
    SharedRoots {
        #[arg(long)]
        json: bool,
    },
    /// Revoke a shared root immediately.
    RevokeRoot { root_id: String },
    /// List content-free attention events the gateway spooled for paired phones.
    AttentionEvents {
        /// Emit machine-readable JSON. This is the forwarder's read: it also
        /// claims the single-forwarder lease for the calling process.
        #[arg(long)]
        json: bool,
    },
    /// Remove one spooled attention event after forwarding it.
    AttentionAck {
        /// Opaque event id from `attention-events`.
        event_id: String,
    },
    /// Rotate a phone identity without changing its grants or re-pairing it.
    RotateDeviceKey {
        /// Opaque paired-device identifier.
        device_id: String,
        /// Replacement Noise static public key, encoded as 32-byte hex.
        #[arg(long)]
        public_key: String,
    },
    /// Show the minimal local security audit trail.
    Audit {
        /// Emit machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
}

fn parse_remote_permission(value: &str) -> Result<DevicePermission, String> {
    match value {
        "observe" => Ok(DevicePermission::Observe),
        "interact" => Ok(DevicePermission::Interact),
        "control" => Ok(DevicePermission::Control),
        _ => Err("must be observe, interact, or control".to_owned()),
    }
}

/// When a command checks that something is watching the running sessions.
#[derive(Clone, Copy, PartialEq, Eq)]
enum OwnerCheck {
    /// Not at all: the command is the owner, an internal entry point, or
    /// starts the owner itself.
    Never,
    /// First, because the command may run for hours (`attach`).
    Before,
    /// Last, because the command takes the gateway lock itself
    /// (`latch attention`) or may change `attention.watchdog` (`config`).
    After,
}

/// Owner decision, 2026-12-14: every command a user runs checks that a
/// gateway owner holds the lock while sessions run, which covers a gateway
/// that crashed or was killed.
fn owner_check_for(command: &Option<Command>) -> OwnerCheck {
    match command {
        // `create`, `shell`, `run` and bare `latch` start the owner after
        // they create the session.
        None | Some(Command::Shell { .. } | Command::Run { .. } | Command::Create { .. }) => {
            OwnerCheck::Never
        }
        // The owners, and the entry points sessions and agents call.
        Some(
            Command::Serve { .. }
            | Command::WatchdogOwner
            | Command::Launch { .. }
            | Command::ConversationHook { .. }
            | Command::ConversationBridge { .. }
            | Command::CodexConversationHook
            | Command::CodexSession { .. }
            | Command::CodexHost { .. }
            | Command::CursorConversationHook,
        ) => OwnerCheck::Never,
        // `attention` runs its own check after it has let go of the lock.
        Some(Command::Attention { .. } | Command::Uninstall(_)) => OwnerCheck::Never,
        // An MCP server answers a client; it starts no owner.
        Some(Command::Mcp { .. }) => OwnerCheck::Never,
        Some(Command::Resume { .. } | Command::Config { .. }) => OwnerCheck::After,
        Some(_) => OwnerCheck::Before,
    }
}

/// Starts the headless owner when sessions run and no process holds the
/// gateway lock. Never fails the command.
fn check_owner() {
    if let Ok(home) = LatchHome::from_env() {
        latch::watchdog::owner::ensure_owner_for_command(&home);
    }
}

fn dispatch(command: Option<Command>) -> Result<()> {
    let when = owner_check_for(&command);
    if when == OwnerCheck::Before {
        check_owner();
    }
    let result = run_command(command);
    if when == OwnerCheck::After && result.is_ok() {
        check_owner();
    }
    result
}

fn run_command(command: Option<Command>) -> Result<()> {
    match command {
        // Bare `latch` is the adoption path: a terminal profile points at this
        // binary, so the no-argument case must be the useful one.
        None
        | Some(Command::Shell {
            name: None,
            title: None,
        }) => create_and_attach(shell_options(DisplayMetadata::default())?),
        Some(Command::Shell { name, title }) => {
            create_and_attach(shell_options(DisplayMetadata {
                name,
                title,
                ..Default::default()
            })?)
        }
        Some(Command::Run { name, title, argv }) => {
            match nesting::nesting_decision(create::enclosing_session_id().as_deref()) {
                NestingDecision::Allow => create_and_attach(run_options(
                    argv,
                    DisplayMetadata {
                        name,
                        title,
                        ..Default::default()
                    },
                )?),
                NestingDecision::AttachToEnclosing { session_id } => bail!(
                    "refusing to create a nested Latch session (already inside {session_id}); \
                 `latch run` cannot nest — exit the enclosing session or attach to it first"
                ),
            }
        }
        Some(Command::Create {
            manifest_file,
            json,
            request_id,
        }) => {
            refuse_nested_create()?;
            let manifest = create::read_manifest_file(&manifest_file)?;
            let home = LatchHome::from_env()?;
            let owner_home = home.clone();
            let (outcome, reused) = match request_id {
                None => (
                    create::create_session(CreateOptions { home, manifest })?,
                    None,
                ),
                Some(request_id) => {
                    match create::create_local_session(home, manifest, &request_id) {
                        Ok(local) => (local.outcome, Some(local.reused)),
                        Err(error) => return exit_create_refused(&error, json),
                    }
                }
            };
            // Decision D1: a session created with no viewer still has an
            // owner that watches it.
            latch::watchdog::owner::ensure_owner(&owner_home);
            if json {
                let meta = latch::session::meta::read(&outcome.paths)?;
                print_json(&CreateReport {
                    protocol_version: PROTOCOL_VERSION,
                    session: CreatedSession {
                        id: outcome.id.to_string(),
                        name: outcome.name,
                        state: "running".to_owned(),
                        created_at: meta.created_at,
                    },
                    reused,
                })
            } else {
                attach_created_session(outcome.id.as_str())
            }
        }
        Some(Command::Open {
            session,
            with,
            open_as,
            background,
            foreground,
            json,
        }) => {
            let behavior = open_as.as_deref().map(OpenBehavior::parse).transpose()?;
            let background = match (background, foreground) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            };
            let report = open::open(OpenRequest {
                home: LatchHome::from_env()?,
                session,
                viewer: with,
                behavior,
                background,
            })?;
            if json {
                print_json(&report)?;
            } else if report.pending {
                println!(
                    "opening {} in {} as a {} (the viewer is still starting)",
                    report.id,
                    report.viewer,
                    report.behavior.replace('-', " ")
                );
            } else {
                println!(
                    "opened {} in {} as a {}",
                    report.id,
                    report.viewer,
                    report.behavior.replace('-', " ")
                );
            }
            Ok(())
        }
        Some(Command::Attach { session, retry }) => {
            let options = AttachOptions {
                home: LatchHome::from_env()?,
                session,
            };
            // `--retry` changes only how many times the same attach is made.
            let release = if retry {
                attach::attach_with_retry(options, RetryPolicy::default())?
            } else {
                attach::attach(options)?
            };
            finish_attach(release)
        }
        Some(Command::List { json }) => {
            let report = manage::list(ListOptions {
                home: LatchHome::from_env()?,
            })?;
            if json {
                print_json(&report)?;
            } else {
                print_list_human(&report);
            }
            Ok(())
        }
        Some(Command::SavedChats { json }) => {
            let report = create::list_saved_chats(&LatchHome::from_env()?)?;
            if json {
                print_json(&report)?;
            } else if report.chats.is_empty() {
                println!("No stopped saved chats.");
            } else {
                for chat in report.chats {
                    println!("{}  {}  {}", chat.chat_id, chat.name, chat.cwd);
                    if let Some(reason) = chat.reason {
                        println!("  {reason}");
                    }
                }
            }
            Ok(())
        }
        Some(Command::Resume {
            chat_id,
            request_id,
            json,
        }) => {
            refuse_nested_create()?;
            let home = LatchHome::from_env()?;
            let request_id = match request_id {
                Some(id) => id,
                None => new_operation_id()?,
            };
            let outcome = create::resume_saved_chat(&home, &chat_id, &request_id)
                .with_context(|| format!("resume operation {request_id}"))?;
            if json {
                print_json(&CreateReport {
                    protocol_version: PROTOCOL_VERSION,
                    session: CreatedSession {
                        id: outcome.id,
                        name: outcome.name,
                        state: "running".to_owned(),
                        created_at: outcome.created_at,
                    },
                    reused: Some(outcome.reused),
                })
            } else {
                attach_created_session(&outcome.id)
            }
        }
        Some(Command::Inspect { session, json }) => {
            let report = manage::inspect(InspectOptions {
                home: LatchHome::from_env()?,
                session,
            })?;
            if json {
                print_json(&report)?;
            } else {
                print_inspect_human(&report);
            }
            Ok(())
        }
        Some(Command::Stop {
            session,
            all,
            yes: _,
            force,
            json,
        }) => {
            let home = LatchHome::from_env()?;
            if all {
                let report = manage::stop_all(home, force)?;
                if json {
                    print_json(&report)?;
                } else {
                    println!("stopped {} session(s)", report.sessions.len());
                }
                if let Some(session) = report.sessions.iter().find(|session| !session.stopped) {
                    bail!("session {} is still running after stop", session.id);
                }
            } else {
                let report = manage::stop(StopRequest {
                    home,
                    session: session.expect("clap requires a session when --all is absent"),
                    force,
                })?;
                if json {
                    print_json(&report)?;
                } else {
                    println!("{} {}", report.id, report.state);
                }
                if !report.stopped {
                    bail!("session {} is still running after stop", report.id);
                }
            }
            Ok(())
        }
        Some(Command::Remove {
            session,
            force,
            json,
        }) => {
            let report = manage::remove(RemoveRequest {
                home: LatchHome::from_env()?,
                session,
                force,
            })?;
            if json {
                print_json(&report)?;
            } else {
                println!("removed {}", report.id);
            }
            Ok(())
        }
        Some(Command::Rename {
            session,
            name,
            json,
        }) => {
            let report = manage::rename(RenameRequest {
                home: LatchHome::from_env()?,
                session,
                name,
            })?;
            if json {
                print_json(&report)?;
            } else {
                println!("{} renamed to {}", report.id, report.name);
            }
            Ok(())
        }
        Some(Command::Resize {
            session,
            cols,
            rows,
            pin,
            json,
        }) => {
            let report = manage::resize(ResizeRequest {
                home: LatchHome::from_env()?,
                session,
                cols,
                rows,
                pin,
            })?;
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "{} {}x{}{}",
                    report.id,
                    report.cols,
                    report.rows,
                    if report.pinned { " (pinned)" } else { "" }
                );
            }
            Ok(())
        }
        Some(Command::Prune { dry_run, all, json }) => {
            let report = manage::prune(PruneOptions {
                dry_run,
                retain_exited: if all {
                    Duration::ZERO
                } else {
                    manage::DEFAULT_EXITED_RETENTION
                },
                ..PruneOptions::new(LatchHome::from_env()?)
            })?;
            if json {
                print_json(&report)?;
                return Ok(());
            }
            if report.reclaimed.is_empty() {
                println!("nothing to prune");
            } else if report.dry_run {
                println!("would reclaim {}", report.reclaimed.join(", "));
            } else {
                println!("reclaimed {}", report.reclaimed.join(", "));
            }
            // Named, not counted: the reason to keep an exited session is that
            // somebody may want to attach to it, and they need its id to do so.
            if !report.retained.is_empty() {
                println!(
                    "kept {} recently exited session(s); attaching still shows the last screen: {}",
                    report.retained.len(),
                    report
                        .retained
                        .iter()
                        .map(|session| session.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            Ok(())
        }
        Some(Command::Doctor { json }) => {
            let report = manage::doctor(DoctorOptions {
                home: LatchHome::from_env()?,
            })?;
            if json {
                print_json(&report)?;
            } else {
                println!("selected kernel: {}", report.kernel);
                if let Some(version) = &report.latchd_version {
                    println!("headless kernel: {version}");
                }
                if report.findings.is_empty() {
                    println!("no problems found");
                }
                for finding in &report.findings {
                    println!("{} {}: {}", finding.severity, finding.code, finding.message);
                }
            }
            Ok(())
        }
        Some(Command::Config { key, value, json }) => {
            let report = manage::config(ConfigRequest {
                home: LatchHome::from_env()?,
                key,
                value,
            })?;
            if json {
                print_json(&report)?;
            } else if let Some(config) = &report.config {
                println!("{config}");
            } else if let (Some(key), Some(value)) = (&report.key, &report.value) {
                println!("{key} = {value}");
            } else if let Some(key) = &report.key {
                println!("{key} is unset");
            }
            Ok(())
        }
        Some(Command::Uninstall(options)) => {
            let code = latch::cli::uninstall::run(options)?;
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Some(Command::Update { check, force, json }) => {
            let report = update::update(UpdateOptions {
                check_only: check,
                force,
                ..UpdateOptions::new(env!("CARGO_PKG_VERSION"))
            })?;
            if json {
                print_json(&report)?;
            } else {
                print_update_human(&report);
            }
            Ok(())
        }
        Some(Command::Serve {
            bind,
            token_file,
            ready_file,
            exit_with_parent,
            command,
        }) => {
            let home = LatchHome::from_env()?;
            let token_file = token_file
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| home.serve_token());
            match command {
                Some(ServeCommand::Token) => {
                    home.ensure()?;
                    let token = latch::cli::serve::mint_token(&token_file)?;
                    println!("{token}");
                    Ok(())
                }
                None => latch::cli::serve::serve(latch::cli::serve::ServeOptions {
                    home,
                    bind: bind.parse().context("invalid --bind address")?,
                    token_file,
                    ready_file: ready_file.map(std::path::PathBuf::from),
                    latch_bin: std::env::current_exe().context("cannot locate the latch binary")?,
                    exit_with_parent,
                }),
            }
        }
        Some(Command::Attention { json, command }) => {
            let home = LatchHome::from_env()?;
            let action = match command {
                AttentionCommand::List {
                    status,
                    categories,
                    urgencies,
                    sessions,
                } => attention_cli::Action::List {
                    status,
                    categories,
                    urgencies,
                    sessions,
                },
                AttentionCommand::Show { id } => attention_cli::Action::Show { id },
                AttentionCommand::History { page, limit } => {
                    attention_cli::Action::History { page, limit }
                }
                AttentionCommand::Ack { id, note } => attention_cli::Action::Ack { id, note },
                AttentionCommand::Watch {
                    after,
                    timeout,
                    destination,
                } => match destination {
                    Some(id) => attention_cli::Action::Stream {
                        id,
                        timeout: timeout.map(Duration::from_secs),
                    },
                    None => attention_cli::Action::Watch {
                        after,
                        timeout: timeout.map(Duration::from_secs),
                    },
                },
                AttentionCommand::Mute { session } => attention_cli::Action::Mute {
                    session,
                    muted: true,
                },
                AttentionCommand::Unmute { session } => attention_cli::Action::Mute {
                    session,
                    muted: false,
                },
                AttentionCommand::Prefs {
                    command: AttentionPrefsCommand::Get,
                } => attention_cli::Action::PrefsGet,
                AttentionCommand::Prefs {
                    command:
                        AttentionPrefsCommand::Set {
                            mute_categories,
                            unmute_categories,
                            stall,
                            stall_after,
                            file,
                        },
                } => attention_cli::Action::PrefsSet(PrefsChange {
                    mute_categories,
                    unmute_categories,
                    stall,
                    stall_after,
                    file,
                }),
                AttentionCommand::WatchSession {
                    session,
                    agent,
                    off: _,
                } => attention_cli::Action::WatchSession { session, agent },
                AttentionCommand::Destinations { command } => {
                    use latch::attention::contract::AttentionDestinationState as State;
                    use latch::cli::attention::destinations::DestinationsAction as Do;
                    attention_cli::Action::Destinations(match command {
                        AttentionDestinationsCommand::List => Do::List,
                        AttentionDestinationsCommand::Show { id } => Do::Show { id },
                        AttentionDestinationsCommand::Add {
                            kind,
                            observe,
                            manage,
                            url,
                            allow_local_testing,
                            categories,
                            urgencies,
                            event_types,
                            all_sessions,
                            sessions,
                        } => match kind.as_str() {
                            "mcp" => Do::AddMcp {
                                observe,
                                manage,
                                all_sessions,
                                sessions,
                                url,
                                allow_local_testing,
                                categories,
                                urgencies,
                                event_types,
                            },
                            _ => Do::AddSubscription {
                                new: latch::cli::attention::destinations::NewDestination {
                                    kind: if kind == "webhook" {
                                        latch::attention::contract::AttentionDestinationKind::Webhook
                                    } else {
                                        latch::attention::contract::AttentionDestinationKind::LocalStream
                                    },
                                    url,
                                    allow_local_testing,
                                    observe,
                                    all_sessions,
                                    sessions,
                                    categories,
                                    urgencies,
                                    event_types,
                                },
                                manage,
                            },
                        },
                        AttentionDestinationsCommand::Test { id } => Do::Test { id },
                        AttentionDestinationsCommand::Pause { id } => Do::SetState {
                            id,
                            state: State::Paused,
                        },
                        AttentionDestinationsCommand::Resume { id } => Do::SetState {
                            id,
                            state: State::Active,
                        },
                        AttentionDestinationsCommand::Revoke { id } => Do::SetState {
                            id,
                            state: State::Revoked,
                        },
                    })
                }
                AttentionCommand::Clear { history, all, yes } => attention_cli::Action::Clear {
                    scope: match (history, all) {
                        (true, _) => Some(latch::cli::json::AttentionClearScope::History),
                        (_, true) => Some(latch::cli::json::AttentionClearScope::All),
                        _ => None,
                    },
                    yes,
                },
            };
            let code = attention_cli::main(&home, json, action);
            // After the command has let go of the gateway lock it may have
            // taken, so the owner it starts can take the lock itself.
            latch::watchdog::owner::ensure_owner_for_command(&home);
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Some(Command::Mcp { destination }) => {
            let home = LatchHome::from_env()?;
            let code = attention_cli::mcp::stdio::main(home, &destination);
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
        Some(Command::CommitMessage { command }) => {
            use latch::cli::commit_message::{configure, Action};
            configure(match command {
                CommitMessageCommand::SetKey { stdin, provider } => {
                    Action::SetKey { provider, stdin }
                }
                CommitMessageCommand::RemoveKey { provider } => Action::RemoveKey { provider },
                CommitMessageCommand::Status { json } => Action::Status { json },
                CommitMessageCommand::Provider { value } => Action::Provider { value },
                CommitMessageCommand::Model {
                    value,
                    provider,
                    reset,
                } => Action::Model {
                    value,
                    provider,
                    reset,
                },
                CommitMessageCommand::Routing {
                    order,
                    allow_fallbacks,
                    reset,
                } => Action::Routing {
                    order,
                    allow_fallbacks,
                    reset,
                },
            })
        }
        Some(Command::RemoteAccess { command }) => {
            let home = LatchHome::from_env()?;
            match command {
                RemoteAccessCommand::Enable => {
                    remote_access::set_enabled(&home, true)?;
                    println!("remote access enabled");
                    Ok(())
                }
                RemoteAccessCommand::Status { json } => {
                    let status = remote_access::status(&home)?;
                    if json {
                        print_json(&status)?;
                    } else {
                        println!(
                            "remote access {}\ndevice {}\npaired {} ({} revoked)",
                            if status.enabled {
                                "enabled"
                            } else {
                                "disabled"
                            },
                            status.device_id.as_deref().unwrap_or("none"),
                            status.paired_devices,
                            status.revoked_devices,
                        );
                    }
                    Ok(())
                }
                RemoteAccessCommand::Disable => {
                    remote_access::set_enabled(&home, false)?;
                    println!("remote access disabled");
                    Ok(())
                }
                RemoteAccessCommand::Devices { json } => {
                    let devices = remote_access::list_devices(&home)?;
                    if json {
                        print_json(&devices)?;
                    } else {
                        for device in devices {
                            println!(
                                "{} {} {:?}{}",
                                device.device_id,
                                device.name,
                                device.permission,
                                if device.revoked { " revoked" } else { "" }
                            );
                        }
                    }
                    Ok(())
                }
                RemoteAccessCommand::Grant {
                    device_id,
                    permission,
                } => {
                    remote_access::grant(&home, &device_id, permission)?;
                    println!("permission updated");
                    Ok(())
                }
                RemoteAccessCommand::Revoke { device_id } => {
                    remote_access::revoke(&home, &device_id)?;
                    println!("device revoked");
                    Ok(())
                }
                RemoteAccessCommand::ShareRoot { device_id, path } => {
                    let grant = remote_access::share_root(&home, &device_id, &path)?;
                    println!("{}", grant.root_id);
                    Ok(())
                }
                RemoteAccessCommand::SharedRoots { json } => {
                    let grants = remote_access::list_shared_roots(&home)?;
                    if json {
                        print_json(&grants)?;
                    } else {
                        for grant in grants {
                            println!("{} {} {:?}", grant.root_id, grant.device_id, grant.path);
                        }
                    }
                    Ok(())
                }
                RemoteAccessCommand::RevokeRoot { root_id } => {
                    remote_access::revoke_shared_root(&home, &root_id)?;
                    println!("shared root revoked");
                    Ok(())
                }
                RemoteAccessCommand::AttentionEvents { json } => {
                    // The JSON reader is Desktop's forwarder: reading claims
                    // the single-forwarder lease for it (W8b).
                    let events = if json {
                        latch::cli::serve::attention::forward::desktop_poll(&home)?
                    } else {
                        latch::cli::serve::pending_attention_events(&home)?
                    };
                    if json {
                        print_json(&events)?;
                    } else {
                        for event in events {
                            println!("{} {} {:?}", event.event_id, event.device_id, event.kind);
                        }
                    }
                    Ok(())
                }
                RemoteAccessCommand::AttentionAck { event_id } => {
                    latch::cli::serve::acknowledge_attention(&home, &event_id)?;
                    Ok(())
                }
                RemoteAccessCommand::RotateDeviceKey {
                    device_id,
                    public_key,
                } => {
                    remote_access::rotate_device_key(&home, &device_id, &public_key)?;
                    println!("device key rotated");
                    Ok(())
                }
                RemoteAccessCommand::Audit { json } => {
                    let events = remote_access::read_audit(&home)?;
                    if json {
                        print_json(&events)?;
                    } else {
                        for event in events {
                            println!("{event}");
                        }
                    }
                    Ok(())
                }
            }
        }
        Some(Command::Capabilities { json }) => {
            let report = manage::capabilities();
            if json {
                print_json(&report)?;
            } else {
                println!(
                    "protocol {} product {} create={} localAttach={} cloudAttach={}",
                    report.protocol_version,
                    report.product_version,
                    report.capabilities.create,
                    report.capabilities.local_attach,
                    report.capabilities.cloud_attach
                );
            }
            Ok(())
        }
        Some(Command::Launch { manifest_fifo }) => {
            latch::engine::launch_from_fifo(std::path::Path::new(&manifest_fifo))
        }
        Some(Command::ConversationHook { observer_version }) => {
            if let Some(output) = latch::observer::capture_claude_hook(
                &LatchHome::from_env()?,
                std::io::stdin(),
                observer_version,
            )? {
                println!("{output}");
            }
            Ok(())
        }
        Some(Command::ConversationBridge { action }) => {
            let answer = latch::observer::serve_claude_bridge(
                &LatchHome::from_env()?,
                &action,
                std::io::stdin(),
            )?;
            println!("{answer}");
            Ok(())
        }
        Some(Command::CodexConversationHook) => {
            latch::observer::capture_codex_hook(&LatchHome::from_env()?, std::io::stdin())
        }
        Some(Command::CodexHost { program, socket }) => {
            latch::observer::codex::host::run(&program, &socket)
        }
        Some(Command::CodexSession { session_dir, argv }) => {
            std::process::exit(latch::observer::codex::run(&session_dir, argv)?)
        }
        Some(Command::CursorConversationHook) => {
            latch::observer::capture_cursor_hook(&LatchHome::from_env()?, std::io::stdin())?;
            println!("{{}}");
            Ok(())
        }
        Some(Command::WatchdogOwner) => {
            latch::watchdog::owner::run_headless(LatchHome::from_env()?)
        }
    }
}

fn shell_options(display: DisplayMetadata) -> Result<CreateOptions> {
    Ok(CreateOptions {
        home: LatchHome::from_env()?,
        manifest: create::shell_manifest(ManifestOptions {
            cwd: std::env::current_dir().context("cannot determine current directory")?,
            size: terminal_size(),
            display,
        }),
    })
}

fn run_options(argv: Vec<String>, display: DisplayMetadata) -> Result<CreateOptions> {
    Ok(CreateOptions {
        home: LatchHome::from_env()?,
        manifest: create::run_manifest(
            argv,
            ManifestOptions {
                cwd: std::env::current_dir().context("cannot determine current directory")?,
                size: terminal_size(),
                display,
            },
        ),
    })
}

fn create_and_attach(options: CreateOptions) -> Result<()> {
    match nesting::nesting_decision(create::enclosing_session_id().as_deref()) {
        NestingDecision::Allow => {
            let home = options.home.clone();
            let outcome = create::create_session(options)?;
            latch::watchdog::owner::ensure_owner(&home);
            attach_created_session(outcome.id.as_str())
        }
        NestingDecision::AttachToEnclosing { session_id } => {
            if options.manifest.display.name.is_some() || options.manifest.display.title.is_some() {
                bail!(
                    "refusing to create a nested Latch session (already inside {session_id}); \
                     named `latch shell` cannot nest — exit the enclosing session or attach to it first"
                );
            }
            attach_created_session(&session_id)
        }
    }
}

/// `latch create` cannot be satisfied by attaching to the enclosing session —
/// the caller supplied a different launch. Decline rather than nest.
fn refuse_nested_create() -> Result<()> {
    match nesting::nesting_decision(create::enclosing_session_id().as_deref()) {
        NestingDecision::Allow => Ok(()),
        NestingDecision::AttachToEnclosing { session_id } => bail!(
            "refusing to create a nested Latch session (already inside {session_id}); \
             run `latch attach` or exit the enclosing session first"
        ),
    }
}

fn new_operation_id() -> Result<String> {
    let mut bytes = [0; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut id = String::with_capacity(36);
    for (index, byte) in bytes.iter().enumerate() {
        use std::fmt::Write;
        if matches!(index, 4 | 6 | 8 | 10) {
            id.push('-');
        }
        write!(id, "{byte:02x}")?;
    }
    Ok(id)
}

fn attach_created_session(session: &str) -> Result<()> {
    let release = attach::attach(AttachOptions {
        home: LatchHome::from_env()?,
        session: Some(session.to_owned()),
    })?;
    finish_attach(release)
}

/// Ends the process carrying the kernel's release reason.
///
/// Attach is always the last thing these paths do, so exiting here is not
/// skipping later work. The exit code is the contract: a supervising process —
/// a terminal profile, or the gateway's PTY host — learns why the surface
/// ended without parsing output, and the human message says what to do next.
fn finish_attach(release: SurfaceRelease) -> ! {
    let message = match release {
        SurfaceRelease::Normal => None,
        SurfaceRelease::Stolen => Some(
            "latch: another terminal took this session's surface; \
             run `latch attach` to take it back",
        ),
        SurfaceRelease::SlowClient => Some(
            "latch: detached because this terminal could not keep up with the \
             session's output; the session kept running",
        ),
        SurfaceRelease::SessionExited => Some("latch: the session's program exited"),
    };
    if let Some(message) = message {
        // Deliberately not `eprintln!`, which panics when the write fails.
        // The terminal being unwritable is precisely the `SlowClient` case, so
        // reporting it must never be what destroys the exit code that names
        // it: a supervisor would see a panic's 101 and read `kernel_error`
        // where the truth was `slow_client`.
        let _ = writeln!(std::io::stderr(), "{message}");
    }
    std::process::exit(release.exit_code())
}

fn terminal_size() -> TerminalSize {
    let size = latch::cli::term::terminal_size(libc::STDOUT_FILENO);
    TerminalSize::new(size.cols, size.rows)
}

/// Exit status of `latch create --request-id` when the id itself refused the
/// launch (invalid, conflicting, or already spent on a removed session).
/// Nothing was started and retrying the same id will not change that.
const CREATE_REQUEST_ID_REFUSED_EXIT: i32 = 65;

/// Reports a `latch create --request-id` that started nothing, then exits.
///
/// Under `--json` the error goes to standard output as a
/// [`CreateErrorReport`], so the caller reads a stable code instead of prose.
/// A plain creation failure exits 1, after which the same id may be retried.
fn exit_create_refused(error: &create::LocalCreateError, json: bool) -> Result<()> {
    if json {
        let session_id = match error {
            create::LocalCreateError::SessionRemoved { session_id } => session_id.clone(),
            _ => None,
        };
        print_json(&CreateErrorReport {
            protocol_version: PROTOCOL_VERSION,
            error: CreateError {
                code: error.code().to_owned(),
                message: error.to_string(),
                session_id,
            },
        })?;
    }
    eprintln!("latch: {error}");
    let _ = std::io::stdout().flush();
    std::process::exit(match error {
        create::LocalCreateError::Failed(_) => 1,
        _ => CREATE_REQUEST_ID_REFUSED_EXIT,
    })
}

/// Prints one report as the single line of JSON every `--json` verb emits.
fn print_json(report: &impl serde::Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(report)?);
    Ok(())
}

fn print_list_human(report: &latch::cli::json::ListReport) {
    if report.sessions.is_empty() {
        println!("no sessions");
        return;
    }
    for session in &report.sessions {
        let idle = session
            .idle_ms
            .map(|ms| format!("{}s", ms / 1000))
            .unwrap_or_else(|| "-".to_owned());
        println!(
            "{}\t{}\t{}\tidle {}\t{}",
            session.id, session.name, session.state, idle, session.command_label
        );
    }
}

/// The human form says what happened and, when something is available, how to
/// get it — a check that only prints a version number leaves the reader to
/// guess the command.
fn print_update_human(report: &latch::cli::json::UpdateReport) {
    let latest = report.latest_version.as_deref().unwrap_or("unknown");
    match report.status.as_str() {
        "installed" => {
            println!("updated {} to {latest}", report.current_version);
            if let Some(path) = &report.installed_path {
                println!("{}", path.display());
            }
        }
        "available" => {
            println!(
                "latch {latest} is available (this is {}); run `latch update` to install it",
                report.current_version
            );
            if let Some(url) = &report.release_url {
                println!("{url}");
            }
        }
        _ => println!("latch {} is the latest release", report.current_version),
    }
}

fn print_inspect_human(report: &latch::cli::json::InspectReport) {
    println!("id:\t\t{}", report.id);
    println!("name:\t\t{}", report.name);
    if let Some(title) = &report.title {
        println!("title:\t\t{title}");
    }
    println!("state:\t\t{}", report.state);
    println!("kernel:\t\t{}", report.kernel);
    println!("cwd:\t\t{}", report.cwd.display());
    println!("command:\t{}", report.command_label);
    println!("created:\t{}", report.created_at);
    println!(
        "size:\t\t{}x{}",
        report.initial_size.cols, report.initial_size.rows
    );
    if let Some(size) = &report.size {
        println!("current:\t{}x{}", size.cols, size.rows);
    }
    if let Some(exit) = &report.exit {
        println!("exited:\t\t{}", exit.exited_at);
    }
    if let Some(surface_attached) = report.surface_attached {
        println!("surface attached:\t{surface_attached}");
    }
}
