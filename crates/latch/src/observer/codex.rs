//! Own the private Codex server used by the terminal and relay its observation
//! notifications into the session's append-only conversation source.
use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Seek, SeekFrom, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{
    atomic::{AtomicI32, Ordering},
    Arc, Mutex,
};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};
use tungstenite::{protocol::WebSocketConfig, Message, WebSocket};

use super::{write_private, PrivateWrite, FILE_MODE};
use crate::session::{
    manifest::LaunchManifest,
    paths::{LatchHome, SessionId, SessionPaths, SESSION_ID_ENV},
    timing,
};

pub(crate) const ACTIVITY_JOURNAL: &str = "codex-activity.jsonl";
use transcript::MAX_RECORD_BYTES as MAX_RECORD;
const MAX_FRAME: usize = 8 * MAX_RECORD;
const IO_TIMEOUT: Duration = Duration::from_millis(250);
const SUBSCRIBE_INTERVAL: Duration = Duration::from_millis(350);
const MAX_SUBAGENTS: usize = 128;
const CHILD_POLL_INTERVAL: Duration = Duration::from_millis(40);
static STOP_SIGNAL: AtomicI32 = AtomicI32::new(0);
type Socket = WebSocket<UnixStream>;

mod answers;
pub mod host;
mod live_requests;
pub(crate) mod metadata;
pub(crate) mod preview;
pub(crate) mod queue;
mod requests;
pub(crate) mod transcript;
pub(crate) use answers::submit as submit_answer;
pub(crate) use requests::decode_presentation;

/// Prepares a hosted Codex TUI to use its own app-server.
pub(crate) fn wrap_launch(paths: &SessionPaths, manifest: &mut LaunchManifest) -> Result<bool> {
    if crate::session::meta::launch_harness(&manifest.launch) != Some("codex")
        || manifest.launch.env.contains_key(super::CODEX_SOURCE_ENV)
    {
        return Ok(false);
    }
    if let Err(reason) = server_config_flags(&manifest.launch.argv[1..]) {
        timing::record(paths, "codex.hosting", Duration::ZERO, Some(reason));
        return Ok(false);
    }
    let executable = fs::canonicalize(std::env::current_exe()?)?;
    let dir = fs::canonicalize(paths.dir())?;
    manifest.launch.argv.splice(
        ..0,
        [
            executable.to_string_lossy().into_owned(),
            "__codex-session".to_owned(),
            dir.to_string_lossy().into_owned(),
            "--".to_owned(),
        ],
    );
    // The launcher already persisted the actual agent identity. The FIFO
    // now names a Latch wrapper, which cannot claim to be the Codex binary.
    manifest.launch.agent = None;
    Ok(true)
}

/// The TUI sends -m, -a and -s as thread/start choices. Don't turn them into
/// deprecated server overrides. Only explicit legacy configuration is shared;
/// the opening prompt belongs to the terminal alone.
fn server_config_flags(args: &[String]) -> Result<Vec<String>, &'static str> {
    if let [command, thread] = args {
        if command == "resume" && crate::cli::create::is_request_id(thread) {
            return Ok(Vec::new());
        }
    }
    let mut remaining = args;
    let mut config = Vec::new();
    let (mut model, mut approval, mut sandbox) = (false, false, false);
    while let [arg, tail @ ..] = remaining {
        match remaining {
            // Overlord sends its opening instructions as one positional
            // argument. A bare word can also be a Codex subcommand.
            [prompt] if !prompt.starts_with('-') && prompt.contains(char::is_whitespace) => break,
            [separator, _prompt] if separator == "--" => break,
            _ => {}
        }
        let (flag, value, rest) =
            if let Some(attached) = arg.strip_prefix("-c").filter(|s| !s.is_empty()) {
                ("-c", attached.strip_prefix('=').unwrap_or(attached), tail)
            } else if let Some((flag, value)) = arg.split_once('=') {
                (flag, value, tail)
            } else if let [value, rest @ ..] = tail {
                (arg.as_str(), value.as_str(), rest)
            } else {
                return Err("unsupported Codex arguments or ambiguous prompt");
            };
        if value.is_empty() || value.starts_with('-') {
            return Err("invalid Codex option value");
        }
        match flag {
            "-c" | "--config" => {
                config.extend(["-c".to_owned(), value.to_owned()]);
            }
            "-m" | "--model" if !model => model = true,
            "-a" | "--ask-for-approval" if !approval && matches!(value, "on-request" | "never") => {
                approval = true;
            }
            "-s" | "--sandbox"
                if !sandbox
                    && matches!(
                        value,
                        "read-only" | "workspace-write" | "danger-full-access"
                    ) =>
            {
                sandbox = true;
            }
            _ => return Err("unsupported Codex option or subcommand"),
        }
        remaining = rest;
    }
    Ok(config)
}

/// Ask this exact Codex release to check its frozen field vocabulary, including
/// nested TOML tables and dynamic map keys. The CLI validates overrides before
/// dispatching `completion`, which needs no login, server or config file. Help
/// exits before validation and --print-startup-config skips it on 0.177.3.
fn validate_overrides(program: &str, config: &[String]) -> Result<()> {
    if config.is_empty() {
        return Ok(());
    }
    for entry in config.chunks_exact(2) {
        anyhow::ensure!(
            entry[1]
                .split_once('=')
                .is_some_and(|(key, _)| !key.trim().is_empty()),
            "expected key=value for Codex -c/--config"
        );
    }
    let status = Command::new(program)
        .args(config)
        .args(["completion", "bash"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        // Leave Codex's field-specific diagnostic on the terminal.
        .status()
        .context("validate Codex -c/--config overrides")?;
    anyhow::ensure!(
        status.success(),
        "Codex rejected -c/--config. Only legacy keys are supported. Use a dedicated flag or config.toml."
    );
    Ok(())
}

/// Runs the session's Codex terminal and supervises its private app-server.
pub fn run(dir: &Path, mut argv: Vec<String>) -> Result<i32> {
    let (program, args) = argv.split_first().context("Codex command is missing")?;
    let config = server_config_flags(args).map_err(anyhow::Error::msg)?;
    // Refused overrides must never fall back to an unhosted terminal.
    validate_overrides(program, &config)?;
    let paths = SessionPaths::new(dir);
    let started = Instant::now();
    let socket = dir.join("codex.sock");
    let address = format!("unix://{}", socket.display());
    // Keep the supervisor alive through a graceful group stop. Codex may
    // handle SIGTERM asynchronously, while Latch considers the session stopped
    // as soon as its leader exits. Reap the server before reporting that exit
    // so the next terminal can acquire the same thread's native writer lock.
    for signal in [libc::SIGTERM, libc::SIGHUP] {
        anyhow::ensure!(
            unsafe { libc::signal(signal, request_stop as *const () as libc::sighandler_t) }
                != libc::SIG_ERR,
            "cannot install Codex shutdown handler"
        );
    }

    // Both children inherit the session process group for forced shutdown.
    // The server has no PTY streams and gets no external listener.
    let server = Command::new(program)
        .args(["app-server", "--listen", &address])
        .args(config)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if let Ok(server) = server {
        let mut server = ManagedChild(server);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && server.0.try_wait()?.is_none() {
            let signal = STOP_SIGNAL.load(Ordering::Relaxed);
            if signal != 0 {
                return Ok(128 + signal);
            }
            if let Ok(connection) = connect(&socket) {
                if let Ok(mut relay) = Relay::new(dir) {
                    let proxy = queue::launch(program, &socket, &mut relay);
                    let terminal_address = proxy
                        .as_ref()
                        .map_or(address.as_str(), |proxy| &proxy.address);
                    let endpoint = answers::Endpoint::bind(&relay.home, &relay.session).ok();
                    let listener = endpoint
                        .as_ref()
                        .and_then(|endpoint| endpoint.listener.try_clone().ok());
                    // Queue launch checks the exact 0.179.0 binary for replay.
                    let refresh = relay
                        .replay
                        .then(|| metadata::start(&socket, relay.journal.clone()))
                        .flatten();
                    let observer = thread::Builder::new().name("codex-activity".into());
                    if observer
                        .spawn(move || {
                            relay.observe(connection, &socket, listener.as_ref(), refresh)
                        })
                        .is_ok()
                    {
                        let mut terminal = ManagedChild(
                            Command::new(program)
                                .args(["--remote", terminal_address])
                                .args(args)
                                .spawn()
                                .context("launch remote Codex terminal")?,
                        );
                        timing::record(&paths, "codex.hosting", started.elapsed(), Some("hosted"));
                        loop {
                            let signal = STOP_SIGNAL.load(Ordering::Relaxed);
                            if signal != 0 {
                                return Ok(128 + signal);
                            }
                            if let Some(exit) = terminal.0.try_wait()? {
                                return Ok(exit
                                    .code()
                                    .unwrap_or_else(|| 128 + exit.signal().unwrap_or(0)));
                            }
                            if server.0.try_wait()?.is_some() {
                                timing::record(
                                    &paths,
                                    "codex.hosting",
                                    started.elapsed(),
                                    Some("private server exited during hosted session"),
                                );
                                bail!("Codex app server exited during the hosted session");
                            }
                            thread::sleep(CHILD_POLL_INTERVAL);
                        }
                    }
                }
                break;
            }
            thread::sleep(CHILD_POLL_INTERVAL);
        }
    }
    let signal = STOP_SIGNAL.load(Ordering::Relaxed);
    if signal != 0 {
        return Ok(128 + signal);
    }
    // Older Codex versions and unavailable listeners keep the original TUI.
    timing::record(
        &paths,
        "codex.hosting",
        started.elapsed(),
        Some("private server unavailable before terminal launch"),
    );
    super::install_codex_hook(&mut argv)?;
    Err(Command::new(&argv[0]).args(&argv[1..]).exec()).context("launch local Codex terminal")
}

extern "C" fn request_stop(signal: libc::c_int) {
    STOP_SIGNAL.store(signal, Ordering::Relaxed);
}

struct ManagedChild(Child);
impl Drop for ManagedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn connect(path: &Path) -> Result<Socket> {
    let mut socket = connect_transport(path)?;
    send(
        &mut socket,
        json!({"id": 1, "method":"initialize","params":{
            "clientInfo":{"name":"latch","title":"Latch","version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"experimentalApi":true,"mcpServerOpenaiFormElicitation":true,"requiredHumanApproval":true}
        }}),
    )?;
    let deadline = Instant::now() + IO_TIMEOUT;
    while Instant::now() < deadline {
        if let Some(value) = receive(&mut socket)? {
            if value["id"] == 1 && value.get("result").is_some() {
                send(&mut socket, json!({"method":"initialized"}))?;
                return Ok(socket);
            }
        }
    }
    bail!("Codex app-server did not initialize")
}

fn connect_transport(path: &Path) -> Result<Socket> {
    // Codex may expose a short socket via a symlink for Darwin's sockaddr_un limit.
    let path = fs::canonicalize(path)?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
    {
        bail!("Codex app-server socket is not private");
    }
    let stream = UnixStream::connect(path)?;
    latchd::peer::require_same_user(&stream)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    let (socket, _) = tungstenite::client::client_with_config(
        "ws://localhost/",
        stream,
        Some(
            WebSocketConfig::default()
                .max_message_size(Some(MAX_FRAME))
                .max_frame_size(Some(MAX_FRAME)),
        ),
    )
    .map_err(|_| anyhow::anyhow!("Codex app-server handshake failed"))?;
    Ok(socket)
}

fn send(socket: &mut Socket, message: Value) -> Result<()> {
    socket.send(Message::Text(message.to_string().into()))?;
    Ok(())
}

fn receive(socket: &mut Socket) -> Result<Option<Value>> {
    match socket.read() {
        Ok(Message::Text(raw)) => Ok(serde_json::from_str(&raw).ok()),
        Ok(Message::Close(_)) => bail!("Codex app-server disconnected"),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(error))
            if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
        {
            Ok(None)
        }
        Err(error) => Err(error.into()),
    }
}

/// Send an in-turn message through the private session server. The server
/// compares the turn id atomically, even if the TUI has moved on since
/// Latch last observed it.
pub(crate) fn steer(
    paths: &SessionPaths,
    thread_id: &str,
    turn_id: &str,
    text: &str,
    timeout: Duration,
) -> Result<crate::conversation::ApplyResult> {
    use crate::conversation::ApplyResult;

    let deadline = Instant::now() + timeout;
    let Ok(mut socket) = connect(&paths.dir().join("codex.sock")) else {
        return Ok(ApplyResult::Refused {
            reason: "The Codex app-server is unavailable.".into(),
        });
    };
    if deadline.saturating_duration_since(Instant::now()) <= IO_TIMEOUT {
        return Ok(ApplyResult::Refused {
            reason: "Connecting to Codex took too long.".into(),
        });
    }
    send(
        &mut socket,
        json!({"id": 2, "method": "turn/steer", "params": steer_params(thread_id, turn_id, text)}),
    )?;
    while Instant::now() < deadline {
        // The socket already has a bounded timeout. A server may send the
        // final frame and close before another setsockopt, leaving a valid
        // acknowledgement readable on a disconnected Darwin socket.
        let Some(reply) = receive(&mut socket)? else {
            continue;
        };
        if Instant::now() >= deadline {
            break;
        }
        if reply["id"] != 2 || reply.get("method").is_some() {
            continue;
        }
        if reply["result"]["turnId"].as_str() == Some(turn_id) {
            return Ok(ApplyResult::Accepted { correlation: None });
        }
        if reply.get("error").is_some() {
            return Ok(ApplyResult::Refused {
                reason: "Codex could not steer the selected turn.".into(),
            });
        }
        bail!("Codex returned an unexpected steering acknowledgement");
    }
    bail!("Codex did not acknowledge steering before the deadline")
}

fn steer_params(thread: &str, turn: &str, text: &str) -> Value {
    json!({"threadId": thread, "expectedTurnId": turn, "input": text_input(text)})
}

fn text_input(text: &str) -> Value {
    json!([{"type": "text", "text": text, "text_elements": []}])
}

type ItemKey = (String, String, String);

fn item_key(thread: &Value, turn: &Value, item: &Value) -> Option<ItemKey> {
    let id = |v: &Value| {
        v.as_str()
            .filter(|s| !s.is_empty() && s.len() <= 128)
            .map(str::to_owned)
    };
    Some((id(thread)?, id(turn)?, id(&item["id"])?))
}

// Connection-local only. A resume response establishes the rollout prefix
// before any racing item notifications enter the journal.
#[derive(Default)]
struct EarlyItems {
    events: Vec<Value>,
    bytes: usize,
}

impl EarlyItems {
    fn push(&mut self, mut event: Value) -> Result<()> {
        trim_live_item(&mut event);
        let p = &event["params"];
        if let Some(key) = item_key(&p["threadId"], &p["turnId"], &p["item"]) {
            if let Some(index) = self.events.iter().position(|old| {
                let prior = &old["params"];
                old["method"] == "item/started"
                    && item_key(&prior["threadId"], &prior["turnId"], &prior["item"]).as_ref()
                        == Some(&key)
            }) {
                self.bytes -= serde_json::to_vec(&self.events.remove(index))?.len();
            }
        }
        self.bytes += serde_json::to_vec(&event)?.len();
        if self.bytes > MAX_FRAME || self.events.len() >= 512 {
            bail!("Codex resume backlog exceeded");
        }
        self.events.push(event);
        Ok(())
    }

    fn flush(
        &mut self,
        relay: &mut Relay,
        thread: &str,
        subscribed: &HashSet<String>,
    ) -> Result<()> {
        for event in std::mem::take(&mut self.events) {
            if event["params"]["threadId"] == thread {
                self.bytes -= serde_json::to_vec(&event)?.len();
                relay.notification(event, subscribed)?;
            } else {
                self.events.push(event);
            }
        }
        Ok(())
    }
}

struct Relay {
    replay: bool,
    completed: std::collections::VecDeque<ItemKey>,
    home: LatchHome,
    session: SessionId,
    binding: PathBuf,
    journal_path: PathBuf,
    journal: ActivityJournal,
    root: Option<String>,
    children: HashMap<String, ChildThread>,
    child_offsets: HashMap<String, u64>,
    rollout: Option<PathBuf>,
    rollout_offset: u64,
    rollout_prefix_done: bool,
    historical_previews: bool,
}

struct ChildThread {
    parent: String,
    has_activity: bool,
}

impl Relay {
    fn new(dir: &Path) -> Result<Self> {
        let root = dir
            .parent()
            .and_then(Path::parent)
            .context("missing Latch home")?;
        let home = LatchHome::new(root);
        let session = SessionId::parse(&std::env::var(SESSION_ID_ENV)?)?;
        if home.session(&session).dir() != dir {
            bail!("Codex launch directory does not match its session");
        }
        let journal_path = dir.join(ACTIVITY_JOURNAL);
        Ok(Self {
            home,
            session,
            binding: dir.join("conversation-source-binding.json"),
            journal: Arc::new(Mutex::new(
                OpenOptions::new()
                    .create_new(true)
                    .write(true)
                    .mode(FILE_MODE)
                    .open(&journal_path)?,
            )),
            journal_path,
            root: None,
            children: HashMap::new(),
            child_offsets: HashMap::new(),
            rollout: None,
            rollout_offset: 0,
            rollout_prefix_done: false,
            historical_previews: false,
            replay: false,
            completed: Default::default(),
        })
    }

    fn observe(
        &mut self,
        mut socket: Socket,
        path: &Path,
        listener: Option<&UnixListener>,
        refresh: Option<metadata::Refresh>,
    ) {
        loop {
            let Ok(mut requests) = live_requests::LiveRequests::new() else {
                return;
            };
            let _ = self.stream(&mut socket, listener, &mut requests, refresh.as_ref());
            let _ = requests.disconnected(self);
            // A replacement connection has to subscribe again. Replay the
            // uncertain rollout suffix before admitting more live events.
            loop {
                let _ = self.catch_up_rollout();
                thread::sleep(SUBSCRIBE_INTERVAL);
                if let Ok(connection) = connect(path) {
                    socket = connection;
                    break;
                }
            }
        }
    }

    fn stream(
        &mut self,
        socket: &mut Socket,
        listener: Option<&UnixListener>,
        requests: &mut live_requests::LiveRequests,
        refresh: Option<&metadata::Refresh>,
    ) -> Result<()> {
        let mut early = EarlyItems::default();
        let mut next_id = 2u64;
        let mut pending: HashMap<u64, String> = HashMap::new();
        let mut subscribed = HashSet::new();
        let mut retry = Instant::now();
        let mut events_since_handoff = 0;
        loop {
            if Instant::now() >= retry {
                if self.root.is_none() {
                    send(
                        socket,
                        json!({"id":0,"method":"thread/loaded/list","params":{"limit":1}}),
                    )?;
                }
                let children = self.rollout_prefix_done.then_some(&self.children);
                for id in self
                    .root
                    .iter()
                    .chain(children.into_iter().flat_map(HashMap::keys))
                {
                    if !subscribed.contains(id) && !pending.values().any(|p| p == id) {
                        send(
                            socket,
                            json!({
                                "id":next_id,"method":"thread/resume",
                                "params":{"threadId":id,"excludeTurns":true}
                            }),
                        )?;
                        pending.insert(next_id, id.clone());
                        next_id += 1;
                    }
                }
                retry = Instant::now() + SUBSCRIBE_INTERVAL;
            }
            let Some(event) = receive(socket)? else {
                // Process queued Codex resolutions before checking for a
                // phone answer. Also give active streams a bounded cadence.
                requests.accept(listener, socket)?;
                events_since_handoff = 0;
                continue;
            };
            let method = event["method"].as_str();
            let params = &event["params"];
            let thread = params["threadId"]
                .as_str()
                .or_else(|| params["conversationId"].as_str());
            let known_thread = thread.is_some_and(|thread| {
                self.root.as_deref() == Some(thread) || self.children.contains_key(thread)
            });
            if method.is_some() && event.get("id").is_some() {
                if known_thread {
                    requests.open(self, &event, listener.is_some())?;
                }
            } else if method == Some("serverRequest/resolved") {
                requests.resolved(self, params)?;
            } else if let Some(id) = event.get("id").and_then(Value::as_u64) {
                if id == 0 && self.root.is_none() {
                    self.root = event
                        .pointer("/result/data/0")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                if let Some(thread) = pending.remove(&id) {
                    if let Some(metadata) = event.pointer("/result/thread") {
                        subscribed.insert(thread.clone());
                        if self.root.as_ref() == Some(&thread) {
                            self.bootstrap(metadata, &thread)?;
                            if let Some(tx) = refresh {
                                let _ = tx.try_send((thread.clone(), None));
                            }
                        } else if self.rollout_prefix_done {
                            self.bootstrap_child(metadata, &thread)?;
                        }
                        early.flush(self, &thread, &subscribed)?;
                    }
                }
            } else {
                if known_thread {
                    requests.activity(self, &event)?;
                }
                if method == Some("turn/completed")
                    && thread.is_some()
                    && thread == self.root.as_deref()
                    && self.rollout_prefix_done
                {
                    if let (Some(tx), Some(root), Some(turn)) =
                        (refresh, thread, params["turn"]["id"].as_str())
                    {
                        let _ = tx.try_send((root.to_owned(), Some(turn.to_owned())));
                    }
                }
                if self.replay
                    && known_thread
                    && matches!(method, Some("item/started" | "item/completed"))
                    && thread.is_some_and(|id| !subscribed.contains(id))
                {
                    early.push(event)?;
                } else {
                    self.notification(event, &subscribed)?;
                }
            }
            events_since_handoff += 1;
            if events_since_handoff == 32 {
                requests.accept(listener, socket)?;
                events_since_handoff = 0;
            }
        }
    }

    fn bootstrap(&mut self, metadata: &Value, thread: &str) -> Result<()> {
        if let Some(path) = metadata
            .get("path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
        {
            self.rollout = Some(path);
        }
        self.catch_up_rollout()?;
        if !self.rollout_prefix_done {
            if let Some(rollout) = &self.rollout {
                if !crate::cli::create::saved_chat::observe(
                    &self.home,
                    &self.session,
                    "codex",
                    Some(thread),
                    rollout,
                )? {
                    bail!("Codex thread does not match the saved chat");
                }
            }
            write_private(PrivateWrite {
                path: &self.binding,
                contents: &serde_json::to_vec(&json!({
                    "connector":"codex","source":self.journal_path,"agentSessionId":thread,
                    "nativeTranscriptPath":self.rollout,
                    "historicalPreviews":self.historical_previews
                }))?,
                mode: FILE_MODE,
            })?;
            self.rollout_prefix_done = true;
        }
        self.append(json!({"method":"latch/codex/status","params":{
            "threadId":thread, "status":metadata["status"]
        }}))
    }

    fn bootstrap_child(&mut self, metadata: &Value, thread: &str) -> Result<()> {
        let Some(path) = metadata["path"]
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
        else {
            return Ok(());
        };
        let mut offset = self.child_offsets.get(thread).copied().unwrap_or(0);
        if offset == 0
            && !self
                .children
                .get(thread)
                .is_some_and(|child| child.has_activity)
        {
            let parent = self
                .children
                .get(thread)
                .map(|child| &child.parent)
                .filter(|parent| self.children.contains_key(*parent));
            self.append(
                json!({"method":"thread/started","latchParentSubagentId":parent,
                    "params":{"thread":{
                        "id":thread,"parentThreadId":metadata["parentThreadId"],
                        "source":metadata["source"],"agentRole":metadata["agentRole"],
                        "agentNickname":metadata["agentNickname"]
                    }}
                }),
            )?;
        }
        // Spawn and subscribe are separate operations. Recover child items
        // that completed before the observer joined the child thread.
        let result = self.read_rollout(path, &mut offset, Some(thread));
        self.child_offsets.insert(thread.to_owned(), offset);
        result
    }

    fn notification(&mut self, mut event: Value, subscribed: &HashSet<String>) -> Result<()> {
        let method = event["method"].as_str().unwrap_or_default();
        if method == "thread/started" {
            let thread = &event["params"]["thread"];
            let Some(id) = thread["id"].as_str() else {
                return Ok(());
            };
            let parent = thread["parentThreadId"].as_str().or_else(|| {
                thread
                    .pointer("/source/subAgent/thread_spawn/parent_thread_id")
                    .and_then(Value::as_str)
            });
            if let Some(parent) = parent {
                if self.children.len() < MAX_SUBAGENTS
                    && (self.root.as_deref() == Some(parent) || self.children.contains_key(parent))
                {
                    self.remember_child(parent, id, false);
                    if self.rollout_prefix_done
                        && !self
                            .children
                            .get(id)
                            .is_some_and(|child| child.has_activity)
                    {
                        let parent = self.children.contains_key(parent).then_some(parent);
                        event["latchParentSubagentId"] = json!(parent);
                        self.append(event)?;
                    }
                }
            } else if self.root.is_none() && thread.pointer("/source/subAgent").is_none() {
                self.root = Some(id.to_owned());
            }
            return Ok(());
        }
        if !self.rollout_prefix_done || !observed_method(method) {
            return Ok(());
        }
        let Some(id) = event["params"]["threadId"].as_str() else {
            return Ok(());
        };
        if self.root.as_deref() == Some(id) && subscribed.contains(id) {
            if method == "turn/started" {
                // The previous turn is now known live and persisted. Keep
                // this turn eligible for rollout recovery if the socket drops.
                if let Some(length) = self
                    .rollout
                    .as_ref()
                    .and_then(|path| fs::metadata(path).ok())
                    .map(|m| m.len())
                {
                    // A file length can point into a concurrently written line.
                    // Recover from the next complete line at or before it.
                    self.rollout_offset = self.rollout_offset.max(
                        self.rollout
                            .as_ref()
                            .and_then(|path| line_boundary(path, length).ok())
                            .unwrap_or(self.rollout_offset),
                    );
                }
            }
            let item = &event["params"]["item"];
            if item["type"] == "collabAgentToolCall" {
                for child in item["receiverThreadIds"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    if self.children.len() >= MAX_SUBAGENTS {
                        break;
                    }
                    self.remember_child(id, child, false);
                }
            }
            self.append(event)?;
        } else if self.children.contains_key(id) {
            event["latchParentSubagentId"] = json!(id);
            self.append(event)?;
        }
        Ok(())
    }

    fn remember_child(&mut self, parent: &str, id: &str, has_activity: bool) {
        if id.is_empty() || id == parent || self.root.as_deref() == Some(id) {
            return;
        }
        if let Some(child) = self.children.get_mut(id) {
            if child.parent == parent {
                child.has_activity |= has_activity;
            }
        } else if self.children.len() < MAX_SUBAGENTS {
            self.children.insert(
                id.to_owned(),
                ChildThread {
                    parent: parent.to_owned(),
                    has_activity,
                },
            );
        }
    }

    fn catch_up_rollout(&mut self) -> Result<()> {
        let Some(path) = self.rollout.clone() else {
            return Ok(());
        };
        let mut offset = self.rollout_offset;
        let result = self.read_rollout(&path, &mut offset, None);
        self.rollout_offset = offset;
        result
    }

    fn read_rollout(&mut self, path: &Path, offset: &mut u64, parent: Option<&str>) -> Result<()> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        if !metadata.is_file() {
            bail!("Codex rollout is not a regular file");
        }
        let limit = metadata.len();
        let mut reader = BufReader::new(file);
        *offset = (*offset).min(limit);
        reader.seek(SeekFrom::Start(*offset))?;
        let mut position = *offset;
        let mut line = Vec::new();
        let mut oversized = false;
        while position < limit {
            let chunk = reader.fill_buf()?;
            let remaining = (limit - position).min(chunk.len() as u64) as usize;
            let chunk = &chunk[..remaining];
            if chunk.is_empty() {
                break;
            }
            let newline = chunk.iter().position(|byte| *byte == b'\n');
            let count = newline.map_or(chunk.len(), |index| index + 1);
            let next_len = line.len() + count;
            oversized |= next_len > transcript::MAX_CODEX_ROW_BYTES;
            if !oversized {
                if next_len > MAX_RECORD && next_len > line.capacity() {
                    line.reserve_exact(next_len.next_power_of_two() - line.len());
                }
                line.extend_from_slice(&chunk[..count]);
            }
            reader.consume(count);
            position += count as u64;
            if newline.is_some() {
                if !oversized {
                    if let Some(mut value) = transcript::parse_row(&line) {
                        if observed_rollout(&value) {
                            if let Some(parent) = parent {
                                value["latchParentSubagentId"] = json!(parent);
                            }
                            self.append(value)?;
                        }
                    }
                }
                oversized = false;
                line.clear();
                *offset = position;
            }
        }
        Ok(())
    }

    fn append(&mut self, mut value: Value) -> Result<()> {
        // The connector upserts by item ID. Never let a late replay
        // downgrade a durable completion. Keep no content or RPC handles.
        let mut finished = None;
        if self.replay {
            let p = &value["params"];
            let disk = &value["payload"];
            if value["method"] == "item/started" {
                if item_key(&p["threadId"], &p["turnId"], &p["item"])
                    .is_some_and(|key| self.completed.contains(&key))
                {
                    return Ok(());
                }
            } else if value["method"] == "item/completed" {
                finished = item_key(&p["threadId"], &p["turnId"], &p["item"]);
            } else if disk["type"] == "item_completed" {
                finished = item_key(&disk["thread_id"], &disk["turn_id"], &disk["item"]);
            }
            // Codex 0.179 MultiAgentV2 announces the child through an item on
            // its parent thread, including in the parent's rollout.
            let link = match (value["method"].as_str(), p["item"]["type"].as_str()) {
                (Some("item/started" | "item/completed"), Some("subAgentActivity")) => {
                    (&p["threadId"], &p["item"]["agentThreadId"])
                }
                _ if disk["type"] == "item_completed"
                    && disk["item"]["type"] == "SubAgentActivity" =>
                {
                    (&disk["thread_id"], &disk["item"]["agent_thread_id"])
                }
                _ => (&Value::Null, &Value::Null),
            };
            if let (Some(parent), Some(child)) = (link.0.as_str(), link.1.as_str()) {
                if self.root.as_deref() == Some(parent) || self.children.contains_key(parent) {
                    self.remember_child(parent, child, true);
                }
            }
        }
        if value["type"] == "compacted" {
            if let Some(record) = value.as_object_mut() {
                record.remove("payload");
            }
        }
        if let Some(item) = value
            .pointer_mut("/payload/item")
            .and_then(Value::as_object_mut)
        {
            item.remove("raw_content");
            if item
                .get("type")
                .and_then(Value::as_str)
                .is_some_and(transcript::is_user_message)
            {
                trim_image_blocks(item);
            }
        }
        trim_live_item(&mut value);
        if let Some(turn) = value
            .pointer_mut("/params/turn")
            .and_then(Value::as_object_mut)
        {
            turn.remove("items");
        }
        if value.get("timestamp").is_none() {
            value["timestamp"] = json!(crate::time::now_rfc3339_secs());
        }
        let mut bytes = serde_json::to_vec(&value)?;
        bytes.push(b'\n');
        if bytes.len() <= MAX_RECORD {
            write_record(&self.journal, &bytes)?;
            if let Some(key) = finished {
                if self.completed.len() == 512 {
                    self.completed.pop_front();
                }
                self.completed.push_back(key);
            }
        }
        Ok(())
    }
}

fn trim_live_item(value: &mut Value) {
    if let Some(item) = value
        .pointer_mut("/params/item")
        .and_then(Value::as_object_mut)
    {
        // Payloads such as MCP results and image attachments can dwarf the
        // visible summary. The projection consumes only these fields.
        item.retain(|key, _| {
            matches!(
                key.as_str(),
                "type"
                    | "id"
                    | "text"
                    | "content"
                    | "summary"
                    | "plan"
                    | "command"
                    | "cwd"
                    | "exitCode"
                    | "aggregatedOutput"
                    | "status"
                    | "changes"
                    | "server"
                    | "tool"
                    | "success"
                    | "query"
                    | "path"
                    | "savedPath"
                    | "receiverThreadIds"
                    | "agentsStates"
                    | "agentThreadId"
                    | "agentPath"
                    | "kind"
            )
        });
        if item
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(transcript::is_user_message)
        {
            trim_image_blocks(item);
        } else {
            item.remove("content");
        }
        if let Some(output) = item.get_mut("aggregatedOutput") {
            if let Some(text) = output.as_str() {
                if let Some((end, _)) = text.char_indices().nth(1024) {
                    *output = json!(&text[..end]);
                }
            }
        }
    }
}

fn trim_image_blocks(item: &mut serde_json::Map<String, Value>) {
    if let Some(content) = item.get_mut("content").and_then(Value::as_array_mut) {
        for part in content {
            if part["type"].as_str().is_some_and(transcript::is_image) {
                *part = json!({"type":"image"});
            }
        }
    }
}

type ActivityJournal = Arc<Mutex<File>>;

fn write_record(journal: &ActivityJournal, bytes: &[u8]) -> Result<()> {
    let mut journal = journal.lock().expect("Codex journal writer poisoned");
    let start = journal.stream_position()?;
    if let Err(error) = journal.write_all(bytes) {
        journal.set_len(start)?;
        journal.seek(SeekFrom::Start(start))?;
        return Err(error.into());
    }
    Ok(())
}

fn line_boundary(path: &Path, length: u64) -> std::io::Result<u64> {
    use std::io::Read;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            ErrorKind::InvalidData,
            "Codex rollout is not a regular file",
        ));
    }
    let start = length.saturating_sub(MAX_RECORD as u64);
    file.seek(SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.take(length - start).read_to_end(&mut bytes)?;
    Ok(bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map_or(0, |index| start + index as u64 + 1))
}

fn observed_rollout(value: &Value) -> bool {
    match value["type"].as_str() {
        Some("event_msg") => matches!(
            value["payload"]["type"].as_str(),
            Some(
                "item_completed"
                    | "task_started"
                    | "task_complete"
                    | "turn_aborted"
                    | "error"
                    | "model_reroute"
                    | "token_count"
                    | "plan_update"
                    | "context_compacted"
            )
        ),
        Some("compacted" | "token_usage_record") => true,
        _ => false,
    }
}

fn observed_method(method: &str) -> bool {
    matches!(
        method,
        "item/started"
            | "item/completed"
            | "item/fileChange/patchUpdated"
            | "turn/started"
            | "turn/completed"
            | "turn/plan/updated"
            | "thread/status/changed"
            | "thread/tokenUsage/updated"
            | "thread/compacted"
            | "model/rerouted"
            | "error"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::manifest::{self, AgentKind, LaunchRequest, TerminalSize};

    #[test]
    fn steering_sends_only_one_turn_bound_request_and_requires_acknowledgement() {
        // AF_UNIX's path limit is shorter than some test workspaces.
        let dir = tempfile::Builder::new()
            .prefix("latch-steer-")
            .tempdir_in("/tmp")
            .unwrap();
        let paths = SessionPaths::new(dir.path());
        let socket_path = paths.dir().join("codex.sock");
        let listener = UnixListener::bind(&socket_path).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)).unwrap();

        let server = thread::spawn(move || {
            for reply in [
                json!({"id": 2, "result": {"turnId": "turn-1"}}),
                json!({"id": 2, "error": {"code": -32602, "message": "turn changed"}}),
            ] {
                let (stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut socket = tungstenite::accept(stream).unwrap();
                assert_eq!(
                    receive(&mut socket).unwrap().unwrap()["method"],
                    "initialize"
                );
                send(&mut socket, json!({"id": 1, "result": {}})).unwrap();
                assert_eq!(
                    receive(&mut socket).unwrap().unwrap()["method"],
                    "initialized"
                );
                assert_eq!(
                    receive(&mut socket).unwrap().unwrap(),
                    json!({"id": 2, "method": "turn/steer", "params": {
                        "threadId": "thread-1", "expectedTurnId": "turn-1",
                        "input": [{"type": "text", "text": "Finish the tests", "text_elements": []}],
                    }})
                );
                send(&mut socket, reply).unwrap();
            }
        });
        let steer = || {
            steer(
                &paths,
                "thread-1",
                "turn-1",
                "Finish the tests",
                Duration::from_secs(2),
            )
        };
        assert!(matches!(
            steer().unwrap(),
            crate::conversation::ApplyResult::Accepted { .. }
        ));
        assert!(matches!(
            steer().unwrap(),
            crate::conversation::ApplyResult::Refused { .. }
        ));
        server.join().unwrap();
    }

    #[test]
    fn hosted_model_and_configuration_survive_the_private_launch_handoff() {
        let temp = tempfile::tempdir().unwrap();
        let cwd = temp.path().to_owned();
        let args = vec![
            "codex".to_owned(),
            "--model".to_owned(),
            "gpt-fixture".to_owned(),
            "-c".to_owned(),
            "model_reasoning_effort=\"high\"".to_owned(),
        ];
        let mut manifest = LaunchManifest::new(LaunchRequest {
            argv: args.clone(),
            cwd,
            size: TerminalSize::new(100, 30),
        });
        manifest.launch.agent = Some(AgentKind::Codex);
        let paths = SessionPaths::new(temp.path());
        assert!(wrap_launch(&paths, &mut manifest).unwrap());
        assert_eq!(manifest.launch.argv[4..], args);
        assert_eq!(
            server_config_flags(&args[1..]).unwrap(),
            ["-c", "model_reasoning_effort=\"high\"",],
        );
        let mut fifo_contents = Vec::new();
        manifest::write(&mut fifo_contents, &manifest).unwrap();
        assert_eq!(manifest::read(&fifo_contents[..]).unwrap(), manifest);
    }

    #[test]
    fn only_explicit_overrides_go_to_the_server_in_input_order() {
        let args = [
            "-m",
            "fixture",
            "-s=read-only",
            "--ask-for-approval=never",
            "--config=model=first",
            "-cmodel=second",
            "-c",
            "developer_instructions=key=value",
            "--",
            "-c unknown=only-a-prompt",
        ]
        .map(str::to_owned);
        assert_eq!(
            server_config_flags(&args).unwrap(),
            [
                "-c",
                "model=first",
                "-c",
                "model=second",
                "-c",
                "developer_instructions=key=value",
            ]
        );
        assert!(server_config_flags(&args[..4]).unwrap().is_empty());
        assert!(validate_overrides("unused", &[]).is_ok());
    }

    #[test]
    fn refused_overrides_do_not_retry_as_a_local_tui() {
        for entry in ["missing", " =private", "unknown=private"] {
            let error = run(
                Path::new("."),
                vec!["/usr/bin/false".into(), "-c".into(), entry.into()],
            )
            .unwrap_err()
            .to_string();
            assert!(error.contains("-c/--config"));
            assert!(!error.contains("private"));
        }
    }

    #[test]
    fn hosts_only_exact_id_codex_resumes() {
        let flags = |args: &[&str]| {
            server_config_flags(&args.iter().map(|arg| (*arg).to_owned()).collect::<Vec<_>>())
        };
        let id = "a62041a7-aabc-4cc8-ae96-18464e2d5a5a";
        assert_eq!(flags(&["resume", id]), Ok(Vec::new()));
        assert!(flags(&["resume", "--last"]).is_err());
        assert!(flags(&["resume", id, "prompt"]).is_err());
        assert!(flags(&["resume", "a named chat"]).is_err());
    }

    #[test]
    fn opening_prompt_and_dedicated_policy_flags_stay_on_the_terminal() {
        let args = [
            "codex",
            "--model=gpt-fixture",
            "-c",
            "model_reasoning_effort=\"high\"",
            "-c",
            "sandbox_mode=\"workspace-write\"",
            "--sandbox",
            "read-only",
            "-a",
            "on-request",
            "Read the objective.\nUse the literal text \"$(pwd)\".",
        ]
        .map(str::to_owned);
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path());
        let mut manifest = LaunchManifest::new(LaunchRequest {
            argv: args.to_vec(),
            cwd: temp.path().to_owned(),
            size: TerminalSize::new(100, 30),
        });
        manifest.launch.login_shell = Some(manifest::LoginShell {
            path: "/bin/zsh".into(),
            prelude: Some("export OVLD_FIXTURE=from-prelude".to_owned()),
        });
        manifest
            .launch
            .env
            .insert("OVERLORD_OBJECTIVE_ID".to_owned(), "coo:1.test".to_owned());
        let env = manifest.launch.env.clone();
        assert!(wrap_launch(&paths, &mut manifest).unwrap());
        assert_eq!(manifest.launch.argv[4..], args);
        manifest.launch.apply_login_shell();
        assert_eq!(manifest.launch.argv[0], "/bin/zsh");
        assert_eq!(
            manifest.launch.argv[2],
            "export OVLD_FIXTURE=from-prelude\nexec \"$@\""
        );
        assert_eq!(manifest.launch.argv[8..], args);
        assert_eq!(manifest.launch.env, env);
        assert_eq!(
            server_config_flags(&args[1..]).unwrap(),
            [
                "-c",
                "model_reasoning_effort=\"high\"",
                "-c",
                "sandbox_mode=\"workspace-write\"",
            ]
        );
    }

    #[test]
    fn unsupported_launch_is_untouched_and_diagnostic_omits_arguments() {
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path());
        for args in [
            &["--remote", "unix:///private/other", "Open this task."][..],
            &["exec", "Run this task."],
            &["update"],
            &["--sandbox", "unexpected", "Run this task."],
            &["--unknown=secret", "Run this task."],
        ] {
            let mut manifest = LaunchManifest::new(LaunchRequest {
                argv: std::iter::once("codex")
                    .chain(args.iter().copied())
                    .map(str::to_owned)
                    .collect(),
                cwd: temp.path().to_owned(),
                size: TerminalSize::new(100, 30),
            });
            let original = manifest.clone();
            assert!(!wrap_launch(&paths, &mut manifest).unwrap());
            assert_eq!(manifest, original);
        }
        let phases = timing::read(&paths);
        assert_eq!(phases.len(), 5);
        assert!(phases.iter().all(|phase| phase.phase == "codex.hosting"));
        assert!(!format!("{phases:?}").contains("secret"));
        assert_eq!(
            server_config_flags(&["--".into(), "exec".into()]),
            Ok(Vec::new())
        );
    }

    #[test]
    fn externally_managed_codex_is_not_wrapped() {
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path());
        let mut manifest = LaunchManifest::new(LaunchRequest {
            argv: vec!["codex".into(), "Open the objective.".into()],
            cwd: temp.path().to_owned(),
            size: TerminalSize::new(100, 30),
        });
        manifest.launch.env.insert(
            super::super::CODEX_SOURCE_ENV.to_owned(),
            "/path/to/external/source.jsonl".to_owned(),
        );
        let original = manifest.clone();
        assert!(!wrap_launch(&paths, &mut manifest).unwrap());
        assert_eq!(manifest, original);
    }
}
