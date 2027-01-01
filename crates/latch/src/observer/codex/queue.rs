//! The private TUI connection is the only turn starter for this hosted thread.
//! Its requests and the local FIFO pass through the same event loop.
use super::*;
use crate::conversation::{ApplyResult, ConversationItemId, QueueDelivery};
use std::collections::VecDeque;
use std::io::Read;

const OWNER: &str = "codex-queue-owner";
const RPC_PREFIX: &str = "latch-host-queue-";
const MAX_HELD: usize = 64;
const POLL: Duration = Duration::from_millis(12);
const RPC_DEADLINE: Duration = Duration::from_secs(3);
/// Shared with `scripts/qualify-codex-queue.py`, which tests new releases.
const QUALIFIED_CODEX_VERSIONS: &str = include_str!("qualified-versions.txt");
/// Left in a hosted session's directory, holding the version, when its queue
/// is off because that version is unqualified. `latch doctor` reads it.
pub(crate) const UNQUALIFIED_MARKER: &str = "codex-queue-unqualified";

pub(crate) fn qualified_version(version: &str) -> bool {
    let version = version.trim();
    !version.starts_with('#')
        && !version.is_empty()
        && QUALIFIED_CODEX_VERSIONS
            .lines()
            .any(|line| line.trim() == version)
}

/// What `program --version` prints, if it runs and answers in time.
pub(crate) fn codex_version(program: &str) -> Option<String> {
    let (status, output) = crate::util::run_bounded(
        Command::new(program).arg("--version"),
        crate::observer::CLAUDE_VERSION_TIMEOUT,
        64 * 1024,
    )?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&output).trim().to_owned())
}

pub(super) struct Proxy {
    pub address: String,
    _terminal: answers::Endpoint,
    _control: answers::Endpoint,
}

pub(super) fn launch(program: &str, path: &Path, relay: &mut Relay) -> Option<Proxy> {
    // This is the app-server/TUI pair whose scheduling and item ordering
    // have been verified. Other pairs keep their existing direct connection.
    let version = codex_version(program)?;
    relay.replay = version == "codex-cli 0.179.0";
    relay.historical_previews = preview::qualified_version(&version);
    if !qualified_version(&version) {
        let marker = relay
            .home
            .session(&relay.session)
            .dir()
            .join(UNQUALIFIED_MARKER);
        let _ = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .mode(FILE_MODE)
            .open(marker)
            .and_then(|mut file| file.write_all(version.as_bytes()));
        return None;
    }
    let tui_path = answers::socket_path(&relay.home, &relay.session, "tui").ok()?;
    let tui = answers::Endpoint::bind_at(tui_path.clone()).ok()?;
    let control = answers::Endpoint::bind_at(
        answers::socket_path(&relay.home, &relay.session, "queue").ok()?,
    )
    .ok()?;
    let mut upstream = connect_transport(path).ok()?;
    upstream.get_mut().set_read_timeout(Some(POLL)).ok()?;
    tui.listener.set_nonblocking(false).ok()?;
    let terminal_listener = tui.listener.try_clone().ok()?;
    let control_listener = control.listener.try_clone().ok()?;
    let mut owner = Owner::new(
        relay.home.session(&relay.session).dir().join(OWNER),
        relay.journal.clone(),
    );
    owner.correlate = relay.replay;
    thread::Builder::new()
        .name("codex-turn-owner".into())
        .spawn(move || {
            let mut run = || -> Result<()> {
                let (stream, _) = terminal_listener.accept()?;
                latchd::peer::require_same_user(&stream)?;
                stream.set_read_timeout(Some(IO_TIMEOUT))?;
                stream.set_write_timeout(Some(IO_TIMEOUT))?;
                let mut terminal = tungstenite::accept_with_config(
                    stream,
                    Some(
                        WebSocketConfig::default()
                            .max_message_size(Some(MAX_FRAME))
                            .max_frame_size(Some(MAX_FRAME)),
                    ),
                )
                .map_err(|_| anyhow::anyhow!("Codex terminal handshake failed"))?;
                terminal.get_mut().set_read_timeout(Some(POLL))?;
                owner.run(&mut terminal, &mut upstream, &control_listener)
            };
            let _ = run();
        })
        .ok()?;
    Some(Proxy {
        address: format!("unix://{}", tui_path.display()),
        _terminal: tui,
        _control: control,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnerStatus {
    Unsupported,
    Live,
    Lost,
}

/// The thread and lock identify this exact incarnation. The file remains
/// after owner loss so a later connector can settle retained Hub rows.
pub(crate) fn status(paths: &SessionPaths, thread: &str) -> OwnerStatus {
    let path = paths.dir().join(OWNER);
    let Ok(file) = File::open(&path) else {
        return OwnerStatus::Unsupported;
    };
    if fs::read_to_string(path).ok().as_deref() != Some(thread) {
        return OwnerStatus::Unsupported;
    }
    match crate::session::lifecycle::try_lock(&file, libc::LOCK_SH) {
        Err(error) if error.kind() == ErrorKind::WouldBlock => OwnerStatus::Live,
        _ => OwnerStatus::Lost,
    }
}

pub(crate) fn submit(
    home: &LatchHome,
    session: &SessionId,
    selection: Value,
    timeout: Duration,
) -> Result<ApplyResult> {
    let refused = |reason: &str| ApplyResult::Refused {
        reason: reason.into(),
    };
    let end = Instant::now() + timeout;
    let expiry =
        answers::uptime_ms().saturating_add(timeout.min(Duration::from_secs(1)).as_millis() as u64);
    let body = serde_json::to_vec(&json!({"notAfter":expiry,"selection":selection}))?;
    let Ok(mut stream) = answers::connect(&answers::socket_path(home, session, "queue")?) else {
        return Ok(refused("The Codex host queue is unavailable."));
    };
    let remaining = end.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Ok(refused("The Codex queue operation expired."));
    }
    stream.set_write_timeout(Some(remaining))?;
    stream.set_read_timeout(Some(remaining))?;
    let mut frame = (body.len() as u32).to_be_bytes().to_vec();
    frame.extend(body);
    stream.write_all(&frame)?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    match reply[0] {
        b'Q' => Ok(ApplyResult::HostQueued),
        b'Y' => Ok(ApplyResult::Accepted { correlation: None }),
        b'B' => Ok(refused("Resolve the current Codex request first.")),
        b'F' => Ok(refused("The Codex host queue is full.")),
        b'S' => Ok(refused("The selected turn can no longer be steered.")),
        b'N' => Ok(refused(
            "This Codex message can no longer be changed or queued.",
        )),
        _ => bail!("Codex queue operation outcome is unknown"),
    }
}

#[derive(Debug)]
struct Held {
    id: String,
    text: String,
}

struct Attempt {
    client_id: Option<String>,
    rpc_id: String,
    item: Option<String>,
    kind: AttemptKind,
    deadline: Instant,
}

#[derive(Default)]
enum Source {
    #[default]
    Waiting,
    Unique(String, String),
    Ambiguous,
}

impl Source {
    fn observe(&mut self, turn: &str, id: &str, valid: bool) {
        match self {
            Self::Waiting if valid && !turn.is_empty() && !id.is_empty() => {
                *self = Self::Unique(turn.into(), id.into())
            }
            Self::Unique(t, i) if valid && t == turn && i == id => (),
            _ => *self = Self::Ambiguous,
        }
    }

    fn receipt(&self, acknowledged: &str) -> QueueDelivery {
        match self {
            Self::Unique(turn, id) if turn == acknowledged => QueueDelivery::Delivered {
                source_item_id: ConversationItemId::native(id),
            },
            _ => QueueDelivery::Uncertain,
        }
    }
}

enum AttemptKind {
    Start {
        // User-item completion may arrive before the start acknowledgement.
        first_user: Source,
        acknowledged_turn: Option<String>,
    },
    Steer {
        turn: String,
        reply: UnixStream,
        source: Source,
    },
}

struct PendingSteer {
    turn: String,
    item: String,
    source: Source,
}

struct Owner {
    correlate: bool,
    marker: PathBuf,
    lock: Option<File>,
    journal: ActivityJournal,
    candidate_thread: Option<String>,
    root: Option<String>,
    idle: bool,
    active: Option<String>,
    last_closed_turn: Option<String>,
    host_turn: bool,
    terminal_calls: HashMap<String, (String, bool)>,
    server_requests: HashSet<String>,
    deferred_starts: VecDeque<Value>,
    held: VecDeque<Held>,
    steers: HashMap<String, PendingSteer>,
    attempt: Option<Attempt>,
    next_rpc: u64,
}

impl Owner {
    fn new(marker: PathBuf, journal: ActivityJournal) -> Self {
        Self {
            correlate: false,
            marker,
            journal,
            lock: None,
            candidate_thread: None,
            root: None,
            idle: false,
            active: None,
            last_closed_turn: None,
            host_turn: false,
            terminal_calls: HashMap::new(),
            server_requests: HashSet::new(),
            deferred_starts: VecDeque::new(),
            held: VecDeque::new(),
            steers: HashMap::new(),
            attempt: None,
            next_rpc: 0,
        }
    }

    fn run(
        &mut self,
        terminal: &mut Socket,
        upstream: &mut Socket,
        control: &UnixListener,
    ) -> Result<()> {
        loop {
            let mut drained = true;
            for from_terminal in [true, false] {
                let (input, output) = if from_terminal {
                    (&mut *terminal, &mut *upstream)
                } else {
                    (&mut *upstream, &mut *terminal)
                };
                for index in 0..32 {
                    let Some(event) = receive(input)? else { break };
                    if from_terminal {
                        self.terminal_event(event, output)?;
                    } else {
                        self.provider_event(event, output)?;
                    }
                    drained &= index != 31;
                }
            }
            // Give already admitted local withdrawals/steers their claim
            // before considering automatic release.
            let mut commands_drained = false;
            for _ in 0..32 {
                match control.accept() {
                    Ok((stream, _)) => self.command(stream, upstream)?,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        commands_drained = true;
                        break;
                    }
                    Err(error) => return Err(error.into()),
                }
            }

            self.expire_attempt(Instant::now())?;
            let waiting =
                !self.deferred_starts.is_empty() || (self.lock.is_some() && !self.held.is_empty());
            if waiting && drained && commands_drained && self.ready() {
                if let Some(event) = receive(terminal)? {
                    self.terminal_event(event, upstream)?;
                    continue;
                }
                if let Some(event) = self.deferred_starts.pop_front() {
                    self.forward_terminal(event, upstream)?;
                } else if self.lock.is_some() {
                    self.release(upstream)?;
                }
            }
        }
    }

    fn expire_attempt(&mut self, now: Instant) -> Result<()> {
        if self
            .attempt
            .as_ref()
            .is_some_and(|attempt| now >= attempt.deadline)
        {
            let attempt = self.attempt.take().expect("checked above");
            if let Some(item) = attempt.item {
                self.record(&item, QueueDelivery::Uncertain)?;
            }
            // A missing start acknowledgement invalidates the boundary.
            if matches!(
                attempt.kind,
                AttemptKind::Start {
                    acknowledged_turn: None,
                    ..
                }
            ) {
                self.disable()?;
            }
        }
        Ok(())
    }

    fn ready(&self) -> bool {
        self.idle
            && self.active.is_none()
            && !self.host_turn
            && self.server_requests.is_empty()
            && self.terminal_calls.is_empty()
            && self.attempt.is_none()
    }

    fn terminal_event(&mut self, event: Value, upstream: &mut Socket) -> Result<()> {
        let method = event["method"].as_str().unwrap_or_default();
        if method.is_empty() && !event["id"].is_null() {
            // The provider confirms request resolution separately. Do not
            // mark a request ready merely because the TUI sent a response.
            return send(upstream, event);
        }
        let target = event["params"]["threadId"].as_str();
        // The TUI can create a placeholder thread before the first prompt.
        // Bind only when a native start actually uses the latest thread.
        if self.root.is_none() && method == "turn/start" {
            if let Some(thread) =
                target.filter(|thread| Some(*thread) == self.candidate_thread.as_deref())
            {
                self.root = Some(thread.to_owned());
                self.lock = self.bind(thread).ok();
            }
        }
        let same_thread = target == self.root.as_deref();
        if self.host_turn && same_thread && method == "turn/start" {
            // The native client can submit a queued prompt while it is still
            // catching up on the new host turn. Keep it a fresh start.
            if self.deferred_starts.len() == MAX_HELD {
                bail!("too many pending Codex terminal starts");
            }
            self.deferred_starts.push_back(event);
            return Ok(());
        }
        if self.lock.is_some()
            && (matches!(method, "account/login/start" | "account/logout")
                || (method == "thread/unsubscribe" && same_thread)
                || method == "thread/realtime/start")
        {
            self.disable()?;
        }
        if self.host_turn
            && same_thread
            && matches!(
                method,
                "turn/steer" | "thread/shellCommand" | "review/start" | "thread/compact/start"
            )
            && self
                .attempt
                .as_ref()
                .is_some_and(|attempt| matches!(attempt.kind, AttemptKind::Start { .. }))
        {
            // Concurrent in-turn input would invalidate sole-input proof.
            let attempt = self.attempt.as_mut().expect("checked above");
            if let Some(item) = attempt.item.take() {
                self.record(&item, QueueDelivery::Uncertain)?;
            }
        }
        self.forward_terminal(event, upstream)
    }

    fn forward_terminal(&mut self, mut event: Value, upstream: &mut Socket) -> Result<()> {
        // Preserve the TUI's own optimistic message identity, including on deferred starts.
        if self.correlate
            && matches!(event["method"].as_str(), Some("turn/start" | "turn/steer"))
            && event["params"].is_object()
            && event["params"]["clientUserMessageId"].is_null()
        {
            event["params"]["clientUserMessageId"] = crate::util::random_hex(16)?.into();
        }
        if let Some(method) = event["method"].as_str() {
            if !event["id"].is_null() {
                if event["id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with(RPC_PREFIX))
                {
                    bail!("reserved Codex request id");
                }
                let on_root = self.root.is_some()
                    && event["params"]["threadId"].as_str() == self.root.as_deref();
                self.terminal_calls
                    .insert(event["id"].to_string(), (method.to_owned(), on_root));
                if matches!(
                    method,
                    "turn/start" | "review/start" | "thread/compact/start" | "thread/shellCommand"
                ) && on_root
                {
                    self.idle = false;
                }
            }
        }
        send(upstream, event)
    }

    fn provider_event(&mut self, event: Value, terminal: &mut Socket) -> Result<()> {
        let params = &event["params"];
        if let Some(method) = event["method"].as_str() {
            if !event["id"].is_null() {
                self.server_requests.insert(event["id"].to_string());
            }
            if method == "serverRequest/resolved" {
                self.server_requests
                    .remove(&params["requestId"].to_string());
            }
            if params["threadId"]
                .as_str()
                .is_some_and(|thread| Some(thread) == self.root.as_deref())
            {
                match method {
                    "thread/status/changed" => self.idle = params["status"]["type"] == "idle",
                    "turn/started" => {
                        self.idle = false;
                        self.active = params["turn"]["id"].as_str().map(str::to_owned);
                    }
                    "turn/completed" if params["turn"]["id"].as_str() == self.active.as_deref() => {
                        self.last_closed_turn = self.active.take();
                        for (_, pending) in std::mem::take(&mut self.steers) {
                            self.record(
                                &pending.item,
                                pending
                                    .source
                                    .receipt(self.last_closed_turn.as_deref().unwrap_or_default()),
                            )?;
                        }
                        self.host_turn = false;
                    }
                    "thread/closed" => self.disable()?,
                    "item/completed" if params["item"]["type"] == "userMessage" => {
                        let turn = params["turnId"].as_str().unwrap_or_default();
                        let id = params["item"]["id"].as_str().unwrap_or_default();
                        let echo = params["item"]["clientId"].as_str();
                        if let Some(pending) = echo.and_then(|key| self.steers.get_mut(key)) {
                            pending.source.observe(turn, id, turn == pending.turn);
                        }
                        if let Some(attempt) = &mut self.attempt {
                            let expected = attempt.client_id.as_deref();
                            match &mut attempt.kind {
                                AttemptKind::Start { first_user, .. } => first_user.observe(
                                    turn,
                                    id,
                                    expected.is_none() || expected == echo,
                                ),
                                AttemptKind::Steer { source, .. }
                                    if expected.is_some() && expected == echo =>
                                {
                                    source.observe(turn, id, true)
                                }
                                _ => (),
                            }
                        }
                    }
                    _ => {}
                }
            }
        } else if event["id"]
            .as_str()
            .is_some_and(|id| id.starts_with(RPC_PREFIX))
        {
            if self
                .attempt
                .as_ref()
                .is_some_and(|attempt| event["id"] == attempt.rpc_id)
            {
                self.acknowledge(&event)?;
            }
            return Ok(());
        } else if let Some((method, on_root)) = self.terminal_calls.remove(&event["id"].to_string())
        {
            if matches!(method.as_str(), "thread/start" | "thread/resume") && self.root.is_none() {
                if let Some(thread) = event["result"]["thread"]["id"].as_str() {
                    self.candidate_thread = Some(thread.to_owned());
                }
            }
            if method == "turn/start" && on_root {
                if let Some(turn) = event["result"]["turn"]["id"].as_str() {
                    if self.last_closed_turn.as_deref() != Some(turn) {
                        self.active = Some(turn.into());
                        self.idle = false;
                    }
                }
            }
        }
        self.confirm_source()?;
        send(terminal, event)
    }

    fn bind(&self, thread: &str) -> Result<File> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(FILE_MODE)
            .open(&self.marker)?;
        crate::session::lifecycle::try_lock(&file, libc::LOCK_EX)?;
        file.write_all(thread.as_bytes())?;
        Ok(file)
    }

    fn disable(&mut self) -> Result<()> {
        let reason = "The Codex queue lost its live thread. Recover this message to send it again.";
        while let Some(item) = self.held.pop_front() {
            self.record(
                &item.id,
                QueueDelivery::Refused {
                    reason: reason.into(),
                },
            )?;
        }
        for (_, pending) in std::mem::take(&mut self.steers) {
            self.record(&pending.item, QueueDelivery::Uncertain)?;
        }
        self.lock.take();
        self.idle = false;
        Ok(())
    }

    fn command(&mut self, mut stream: UnixStream, upstream: &mut Socket) -> Result<()> {
        let Ok(payload) = answers::read_selection(&mut stream) else {
            return Ok(());
        };
        // A caller can disappear after submitting. The owner still decides
        // the command, and its journal preserves the reply's outcome.
        let _ = stream.set_write_timeout(Some(POLL));
        let reply = |stream: &mut UnixStream, byte| {
            let _ = stream.write_all(&[byte]);
        };
        let Some(root) = self
            .root
            .as_deref()
            .filter(|root| self.lock.is_some() && payload["threadId"].as_str() == Some(root))
        else {
            reply(&mut stream, b'N');
            return Ok(());
        };
        let item = payload["itemId"].as_str();
        let held = item.and_then(|id| self.held.iter().position(|item| item.id == id));
        match payload["action"].as_str() {
            Some("enqueue") => {
                let Some((id, text)) = item
                    .filter(|id| valid_id(id))
                    .zip(payload["text"].as_str().filter(|text| plain_text(text)))
                else {
                    reply(&mut stream, b'N');
                    return Ok(());
                };
                if !self.server_requests.is_empty() {
                    reply(&mut stream, b'B');
                } else if self.steers.values().any(|pending| pending.item == id)
                    || held.is_some()
                    || self.attempt.as_ref().and_then(|a| a.item.as_deref()) == Some(id)
                {
                    reply(&mut stream, b'N');
                } else if self.held.len() >= MAX_HELD {
                    reply(&mut stream, b'F');
                } else {
                    self.record(id, QueueDelivery::Held)?;
                    self.held.push_back(Held {
                        id: id.into(),
                        text: text.into(),
                    });
                    reply(&mut stream, b'Q');
                }
            }
            Some("withdraw") if held.is_some() => {
                let index = held.expect("checked above");
                self.record(&self.held[index].id, QueueDelivery::Withdrawn)?;
                self.held.remove(index);
                reply(&mut stream, b'Y');
            }
            Some("steer") => {
                let Some(turn) = payload["turnId"].as_str().filter(|turn| {
                    self.active.as_deref() == Some(turn)
                        && self.attempt.is_none()
                        && self.server_requests.is_empty()
                }) else {
                    reply(&mut stream, b'S');
                    return Ok(());
                };
                let text = if let Some(index) = held {
                    Some(self.held[index].text.as_str())
                } else if item.is_none() {
                    payload["text"].as_str().filter(|text| plain_text(text))
                } else {
                    None
                };
                let Some(text) = text else {
                    reply(&mut stream, b'N');
                    return Ok(());
                };
                let mut params = steer_params(root, turn, text);
                let client_id = self.tag(&mut params)?;
                let turn = turn.to_owned();
                if let Some(index) = held {
                    self.record(&self.held[index].id, QueueDelivery::HandoffPending)?;
                    self.held.remove(index);
                }
                let rpc_id = self.rpc_id();
                self.attempt = Some(Attempt {
                    client_id,
                    rpc_id: rpc_id.clone(),
                    item: item.map(str::to_owned),
                    kind: AttemptKind::Steer {
                        turn,
                        reply: stream,
                        source: Source::Waiting,
                    },
                    deadline: Instant::now() + RPC_DEADLINE,
                });
                send(
                    upstream,
                    json!({"id": rpc_id,"method":"turn/steer","params":params}),
                )?;
            }
            _ => reply(&mut stream, b'N'),
        }
        Ok(())
    }

    fn tag(&self, params: &mut Value) -> Result<Option<String>> {
        if !self.correlate {
            return Ok(None);
        }
        let id = crate::util::random_hex(16)?;
        params["clientUserMessageId"] = json!(id);
        Ok(Some(id))
    }

    fn release(&mut self, upstream: &mut Socket) -> Result<()> {
        let Some(item) = self.held.pop_front() else {
            return Ok(());
        };
        let mut params = json!({"threadId":self.root, "input":text_input(&item.text)});
        let client_id = self.tag(&mut params)?;
        self.record(&item.id, QueueDelivery::HandoffPending)?;
        self.host_turn = true;
        self.idle = false;
        let rpc_id = self.rpc_id();
        self.attempt = Some(Attempt {
            rpc_id: rpc_id.clone(),
            client_id,
            item: Some(item.id),
            kind: AttemptKind::Start {
                first_user: Source::Waiting,
                acknowledged_turn: None,
            },
            deadline: Instant::now() + RPC_DEADLINE,
        });
        send(
            upstream,
            json!({"id":rpc_id,"method":"turn/start","params":params}),
        )
    }

    fn acknowledge(&mut self, event: &Value) -> Result<()> {
        let Some(mut attempt) = self.attempt.take() else {
            return Ok(());
        };
        match &mut attempt.kind {
            AttemptKind::Start {
                acknowledged_turn, ..
            } => {
                if let Some(turn) = event["result"]["turn"]["id"].as_str() {
                    if self.last_closed_turn.as_deref() != Some(turn) {
                        self.active = Some(turn.into());
                        self.idle = false;
                    }
                    *acknowledged_turn = Some(turn.into());
                    self.attempt = Some(attempt);
                    self.confirm_source()?;
                    return Ok(());
                }
                let refused = event.get("error").is_some();
                if let Some(item) = attempt.item {
                    self.record(
                        &item,
                        if refused {
                            QueueDelivery::Refused {
                                reason: "Codex refused to start a turn for this queued message."
                                    .into(),
                            }
                        } else {
                            QueueDelivery::Uncertain
                        },
                    )?;
                }
                self.host_turn = false;
                // Require a new provider readiness observation after failure.
                if !refused {
                    self.disable()?;
                }
            }
            AttemptKind::Steer {
                turn,
                reply,
                source,
            } => {
                let refused = event.get("error").is_some();
                let accepted = !refused && event["result"]["turnId"].as_str() == Some(turn);
                if let Some(item) = attempt.item {
                    // Acknowledgement accepts the operation. Only close the source join
                    // at turn completion, after competing in-turn echoes are visible.
                    if refused {
                        self.record(
                            &item,
                            QueueDelivery::Refused {
                                reason: "Codex could not steer the selected turn.".into(),
                            },
                        )?;
                    } else if let Some(key) = attempt
                        .client_id
                        .filter(|_| accepted && self.lock.is_some())
                    {
                        if self.last_closed_turn.as_ref() == Some(turn) {
                            self.record(&item, source.receipt(turn))?;
                        } else if self.active.as_ref() == Some(turn) && self.steers.len() < MAX_HELD
                        {
                            self.steers.insert(
                                key,
                                PendingSteer {
                                    turn: turn.clone(),
                                    item,
                                    source: std::mem::take(source),
                                },
                            );
                        } else {
                            self.record(&item, QueueDelivery::Uncertain)?;
                        }
                    } else {
                        self.record(&item, QueueDelivery::Uncertain)?;
                    }
                }
                let _ = reply.write_all(&[if accepted {
                    b'Y'
                } else if refused {
                    b'S'
                } else {
                    b'?'
                }]);
            }
        }
        Ok(())
    }

    fn confirm_source(&mut self) -> Result<()> {
        let Some(Attempt {
            kind:
                AttemptKind::Start {
                    first_user,
                    acknowledged_turn: Some(ack_turn),
                },
            item,
            ..
        }) = &self.attempt
        else {
            return Ok(());
        };
        if matches!(first_user, Source::Waiting) {
            return Ok(());
        }
        if let Some(item) = item {
            self.record(item, first_user.receipt(ack_turn))?;
        }
        self.attempt = None;
        Ok(())
    }

    fn record(&self, item: &str, delivery: QueueDelivery) -> Result<()> {
        let mut bytes = serde_json::to_vec(&json!({"method":"latch/codex/queue","params":{
            "threadId":self.root,"itemId":item,"delivery":delivery
        }}))?;
        bytes.push(b'\n');
        write_record(&self.journal, &bytes)
    }

    fn rpc_id(&mut self) -> String {
        self.next_rpc += 1;
        format!("{RPC_PREFIX}{}", self.next_rpc)
    }
}

pub(crate) fn valid_id(id: &str) -> bool {
    id.strip_prefix("derived-")
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

fn plain_text(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= 16 * 1024 && !text.trim_start().starts_with(['/', '!'])
}

#[cfg(test)]
mod tests {
    use super::*;
    use tungstenite::protocol::Role;

    struct Fixture {
        _dir: tempfile::TempDir,
        owner: Owner,
        server: Socket,
        wire: Socket,
    }

    impl Fixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let journal = Arc::new(Mutex::new(
                File::create(dir.path().join("activity")).unwrap(),
            ));
            let mut owner = Owner::new(dir.path().join(OWNER), journal);
            owner.root = Some("root".into());
            owner.lock = Some(owner.bind("root").unwrap());
            let (send, receive) = UnixStream::pair().unwrap();
            receive.set_read_timeout(Some(POLL)).unwrap();
            Self {
                _dir: dir,
                owner,
                server: WebSocket::from_raw_socket(send, Role::Client, None),
                wire: WebSocket::from_raw_socket(receive, Role::Server, None),
            }
        }

        fn command(&mut self, action: &str, item: &str, turn: &str) -> UnixStream {
            let (mut client, owner) = UnixStream::pair().unwrap();
            let payload = json!({"notAfter":answers::uptime_ms()+1000, "selection":{
                "action":action,"threadId":"root","itemId":item,"turnId":turn,"text":"equal"
            }});
            let body = serde_json::to_vec(&payload).unwrap();
            client
                .write_all(&(body.len() as u32).to_be_bytes())
                .unwrap();
            client.write_all(&body).unwrap();
            self.owner.command(owner, &mut self.server).unwrap();
            client
        }

        fn command_result(&mut self, action: &str, item: &str, turn: &str) -> u8 {
            let mut reply = [0];
            let mut socket = self.command(action, item, turn);
            socket.read_exact(&mut reply).unwrap();
            reply[0]
        }

        fn transcript(&self) -> Vec<Value> {
            fs::read_to_string(self._dir.path().join("activity"))
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<Value>(line).unwrap()["params"].clone())
                .collect()
        }
    }

    #[test]
    fn only_explicitly_qualified_versions_enable_the_queue() {
        assert!(qualified_version("codex-cli 0.177.3\n"));
        assert!(qualified_version("codex-cli 0.178.0\n"));
        assert!(qualified_version("codex-cli 0.179.0\n"));
        for version in [
            "codex-cli 0.177.2",
            "codex-cli 0.178.1",
            "codex-cli 0.179.1",
            "codex-cli 0.179.0-dev",
            "codex-cli 0.178.0-dev",
            "0.178.0",
            "# Codex versions whose host queue passed scripts/qualify-codex-queue.py, one",
            "",
        ] {
            assert!(
                !qualified_version(version),
                "unexpected qualification: {version}"
            );
        }
    }

    #[test]
    fn fifo_survives_client_disconnect_and_resolves_equal_text_by_turn_item() {
        let mut f = Fixture::new();
        let first = format!("derived-{:064x}", 1);
        let second = format!("derived-{:064x}", 2);
        let third = format!("derived-{:064x}", 3);
        assert_eq!(f.command_result("enqueue", &first, ""), b'Q');
        assert_eq!(f.command_result("enqueue", &second, ""), b'Q');
        assert_eq!(f.command_result("enqueue", &third, ""), b'Q');
        assert_eq!(f.command_result("withdraw", &second, ""), b'Y');
        f.owner.idle = true;
        f.owner.release(&mut f.server).unwrap();
        assert_eq!(f.command_result("withdraw", &first, ""), b'N');
        let rpc = receive(&mut f.wire).unwrap().unwrap();
        assert_eq!(rpc["method"], "turn/start");
        assert_eq!(rpc["params"]["input"][0]["text"], "equal");
        let native = json!({"id":17, "method":"turn/start", "params":{"threadId":"root"}});
        f.owner
            .terminal_event(native.clone(), &mut f.server)
            .unwrap();
        assert_eq!(f.owner.deferred_starts.front(), Some(&native));
        assert!(receive(&mut f.wire).unwrap().is_none());

        let (send, _recv) = UnixStream::pair().unwrap();
        let mut tui = WebSocket::from_raw_socket(send, Role::Server, None);
        f.owner.provider_event(json!({"method":"item/completed","params":{
            "threadId":"root","turnId":"fresh-1","item":{"type":"userMessage","id":"source-1"}
        }}), &mut tui).unwrap();
        f.owner
            .provider_event(
                json!({"id":rpc["id"], "result":{"turn":{"id":"fresh-1"}}}),
                &mut tui,
            )
            .unwrap();
        assert!(!f.owner.ready());
        assert_eq!(f.owner.held.front().unwrap().id, third);
        let records = f.transcript();
        assert_eq!(records[3]["itemId"], second);
        assert_eq!(records[3]["delivery"], "Withdrawn");
        assert_eq!(records[5]["itemId"], first);
        assert_eq!(
            records[5]["delivery"]["Delivered"]["source_item_id"],
            "source-1"
        );
    }

    #[test]
    fn native_starts_and_requests_fence_release_and_steer_claims_the_held_id() {
        let mut f = Fixture::new();
        let item = format!("derived-{:064x}", 7);
        f.owner.idle = true;
        assert!(f.owner.ready());
        f.owner
            .terminal_event(
                json!({"id": 41,"method":"turn/start","params":{"threadId":"root"}}),
                &mut f.server,
            )
            .unwrap();
        assert!(!f.owner.ready());
        assert_eq!(receive(&mut f.wire).unwrap().unwrap()["id"], 41);
        f.owner.active = Some("current".into());
        f.owner.server_requests.insert("42".into());
        assert_eq!(f.command_result("enqueue", &item, ""), b'B');
        f.owner.server_requests.clear();
        assert_eq!(f.command_result("enqueue", &item, ""), b'Q');
        assert_eq!(f.command_result("steer", &item, "stale"), b'S');
        let mut steer = f.command("steer", &item, "current");
        let rpc = receive(&mut f.wire).unwrap().unwrap();
        assert_eq!(rpc["method"], "turn/steer");
        assert_eq!(rpc["params"]["expectedTurnId"], "current");
        assert_eq!(f.command_result("withdraw", &item, ""), b'N');
        f.owner
            .acknowledge(&json!({"result":{"turnId":"current"}}))
            .unwrap();
        let mut reply = [0];
        steer.read_exact(&mut reply).unwrap();
        assert_eq!(reply, *b"Y");
        assert_eq!(f.transcript()[2]["delivery"], "Uncertain");
    }
    #[test]
    fn send_preserves_native_identity_and_tags_missing_ids_independently() {
        let mut f = Fixture::new();
        f.owner.correlate = true;
        let mut ids = HashSet::new();
        for n in 1..=3 {
            let mut event = json!({"method":"turn/start","id":n,"params":{"threadId":"root","input":text_input("equal")}});
            if n == 3 {
                event["params"]["clientUserMessageId"] = json!("native");
            }
            f.owner.terminal_event(event, &mut f.server).unwrap();
            let rpc = receive(&mut f.wire).unwrap().unwrap();
            let id = rpc["params"]["clientUserMessageId"].as_str().unwrap();
            if n == 3 {
                assert_eq!(id, "native");
            }
            assert!(ids.insert(id.to_owned()));
        }
        assert!(f.transcript().is_empty());
    }

    fn user(turn: &str, source: &str, client: &Value) -> Value {
        json!({"method":"item/completed","params":{"threadId":"root","turnId":turn,"item":{
            "type":"userMessage","id":source,"clientId":client,"content":text_input("equal")
        }}})
    }

    #[test]
    fn queue_requires_matching_ack_and_unambiguous_source() {
        for case in [
            "match",
            "missing",
            "other",
            "duplicate",
            "conflict",
            "lost",
            "wrong-turn",
        ] {
            let mut f = Fixture::new();
            f.owner.correlate = true;
            let item = format!("derived-{:064x}", 1);
            assert_eq!(f.command_result("enqueue", &item, ""), b'Q');
            f.owner.release(&mut f.server).unwrap();
            let rpc = receive(&mut f.wire).unwrap().unwrap();
            let id = &rpc["params"]["clientUserMessageId"];
            assert_ne!(id, &item);
            assert_eq!(id.as_str().unwrap().len(), 32);
            let (send, _recv) = UnixStream::pair().unwrap();
            let mut tui = WebSocket::from_raw_socket(send, Role::Server, None);
            let echo = match case {
                "missing" => Value::Null,
                "other" => json!("unknown"),
                _ => id.clone(),
            };
            let row = user("fresh", "one", &echo);
            f.owner.provider_event(row.clone(), &mut tui).unwrap();
            if case == "duplicate" {
                f.owner.provider_event(row.clone(), &mut tui).unwrap();
            }
            if case == "conflict" {
                f.owner
                    .provider_event(user("fresh", "two", id), &mut tui)
                    .unwrap();
            }
            let turn = if case == "wrong-turn" {
                "other"
            } else {
                "fresh"
            };
            let ack = json!({"id":rpc["id"],"result":{"turn":{"id":turn}}});
            if case == "lost" {
                f.owner
                    .expire_attempt(Instant::now() + RPC_DEADLINE)
                    .unwrap();
            }
            f.owner.provider_event(ack, &mut tui).unwrap();
            f.owner.provider_event(row, &mut tui).unwrap();
            let records = f.transcript();
            assert_eq!(records.len(), 3, "{case}");
            let expected = if matches!(case, "match" | "duplicate") {
                json!({"Delivered":{"source_item_id":"one"}})
            } else {
                json!("Uncertain")
            };
            assert_eq!(records[2]["delivery"], expected, "{case}");
            assert!(f.owner.held.is_empty());
            assert!(receive(&mut f.wire).unwrap().is_none());
        }
    }

    #[test]
    fn steer_joins_only_unique_echo_on_acknowledged_turn() {
        for case in ["before", "after", "conflict", "missing", "lost", "wrong"] {
            let mut f = Fixture::new();
            f.owner.correlate = true;
            f.owner.active = Some("current".into());
            let item = format!("derived-{:064x}", 7);
            assert_eq!(f.command_result("enqueue", &item, ""), b'Q');
            let _reply = f.command("steer", &item, "current");
            let rpc = receive(&mut f.wire).unwrap().unwrap();
            let id = &rpc["params"]["clientUserMessageId"];
            assert_eq!(id.as_str().unwrap().len(), 32);
            let (send, _recv) = UnixStream::pair().unwrap();
            let mut tui = WebSocket::from_raw_socket(send, Role::Server, None);
            let row = user("current", "source", id);
            f.owner
                .provider_event(user("current", "native", &json!("other")), &mut tui)
                .unwrap();
            if case == "before" || case == "lost" {
                f.owner.provider_event(row.clone(), &mut tui).unwrap();
            }
            if case == "lost" {
                f.owner
                    .expire_attempt(Instant::now() + RPC_DEADLINE)
                    .unwrap();
            }
            let turn = if case == "wrong" { "stale" } else { "current" };
            f.owner
                .provider_event(json!({"id":rpc["id"],"result":{"turnId":turn}}), &mut tui)
                .unwrap();
            if case != "missing" {
                f.owner.provider_event(row, &mut tui).unwrap();
            }
            if case == "conflict" {
                f.owner
                    .provider_event(user("current", "second", id), &mut tui)
                    .unwrap();
            }
            f.owner.provider_event(json!({"method":"turn/completed","params":{"threadId":"root","turn":{"id":"current"}}}),&mut tui).unwrap();
            let expected = if matches!(case, "before" | "after") {
                json!({"Delivered":{"source_item_id":"source"}})
            } else {
                json!("Uncertain")
            };
            assert_eq!(f.transcript()[2]["delivery"], expected, "{case}");
            assert!(f.owner.held.is_empty());
            assert!(receive(&mut f.wire).unwrap().is_none());
        }
    }
}
