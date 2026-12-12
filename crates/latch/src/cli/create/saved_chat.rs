//! Durable host chat identity and resume generation journal.
//! Only the launch observer can establish a native binding. The gateway never
//! takes a native ID, path, or executable from the caller.
use super::*;
use crate::cli::serve::{SavedChatStatus, SavedChatSummary, SavedChatTarget};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::DirBuilderExt;

const MAX_ATTEMPTS: usize = 128;
const HISTORY_PREFIX_BYTES: u64 = 8 * 1024 * 1024;
pub(super) const RESUME_SOURCE_KIND: &str = "saved-chat-resume";

#[derive(Debug, Serialize, Deserialize)]
struct Chat {
    #[serde(default)]
    device: Option<String>,
    #[serde(default)]
    mobile: bool,
    cwd: PathBuf,
    agent: SessionAgent,
    original: Option<String>,
    #[serde(default)]
    display: Option<ChatDisplay>,
    attempts: Vec<Attempt>,
}

#[derive(Debug, Serialize, Deserialize)]
struct ChatDisplay {
    name: String,
    title: Option<String>,
    created_at: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Attempt {
    request_id: String,
    session_id: Option<String>,
    failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Binding {
    native_id: String,
    history: PathBuf,
}

impl Binding {
    fn plain_history(&self, agent: SessionAgent) -> PathBuf {
        match agent {
            SessionAgent::Codex => codex_plain_path(&self.history),
            SessionAgent::Claude => self.history.clone(),
        }
    }

    fn matches(&self, agent: SessionAgent, other: &Self) -> bool {
        self.native_id == other.native_id
            && (self.history == other.history
                || agent == SessionAgent::Codex
                    && codex_plain_path(&self.history) == codex_plain_path(&other.history))
    }
}

#[derive(Debug, Serialize, Deserialize)]
enum Observation {
    Bound(Binding),
    Ambiguous,
}

#[derive(Debug)]
/// A denied, unavailable or uncertain saved chat operation.
pub(crate) enum ResumeError {
    Unknown,
    Unavailable(&'static str),
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for ResumeError {
    fn from(error: E) -> Self {
        Self::Failed(error.into())
    }
}

type Version = (u64, u64, u64);

fn version_policy(agent: SessionAgent) -> Option<(Version, &'static [Version])> {
    match agent {
        SessionAgent::Claude => Some(((2, 1, 330), &[])),
        SessionAgent::Codex => Some(((0, 177, 3), &[])),
    }
}

fn parse_version(version: &str) -> Option<Version> {
    let mut parts = version.split('.');
    let mut next = || {
        let part = parts.next()?;
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse::<u64>().ok()
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

fn check_version(
    version: Version,
    minimum: Version,
    blocked: &[Version],
) -> Result<(), &'static str> {
    if blocked.contains(&version) {
        return Err("This harness version is blocked for resume.");
    }
    if version < minimum {
        return Err("The installed harness version is below the minimum for resume.");
    }
    Ok(())
}

fn resume_args(agent: SessionAgent, native_id: &str) -> Vec<String> {
    let prefix = match agent {
        SessionAgent::Claude => "--resume",
        SessionAgent::Codex => "resume",
    };
    vec![prefix.to_owned(), native_id.to_owned()]
}

fn private_dir(home: &LatchHome, name: &str) -> anyhow::Result<PathBuf> {
    let dir = home.root().join("saved-chats").join(name);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(crate::session::paths::DIR_MODE)
        .create(&dir)?;
    Ok(dir)
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> anyhow::Result<Option<T>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(serde_json::from_slice(&bytes)?)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn write<T: Serialize>(path: &Path, data: &T) -> anyhow::Result<()> {
    let temporary = path.with_extension("tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&temporary)?;
    file.write_all(&serde_json::to_vec(data)?)?;
    file.sync_all()?;
    fs::rename(temporary, path)?;
    Ok(())
}

fn chat_path(home: &LatchHome, id: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(is_request_id(id), "invalid saved chat id");
    Ok(private_dir(home, "records")?.join(format!("{}.json", id.to_ascii_lowercase())))
}

fn reservation(home: &LatchHome, id: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(is_request_id(id), "invalid resume operation id");
    Ok(private_dir(home, "operations")?.join(format!("{}.json", id.to_ascii_lowercase())))
}

pub(super) fn request_reserved(home: &LatchHome, id: &str) -> anyhow::Result<bool> {
    Ok(reservation(home, id)?.exists())
}

fn observation_path(home: &LatchHome, id: &SessionId) -> anyhow::Result<PathBuf> {
    Ok(private_dir(home, "observations")?.join(format!("{id}.json")))
}

/// Called with the creation lock held, before the daemon can start.
pub(super) fn register(request: &RemoteSessionRequest, cwd: &Path) -> anyhow::Result<()> {
    let Some(agent) = request.agent else {
        return Ok(());
    };
    let path = chat_path(&request.home, &request.request_id)?;
    if let Some(existing) = read::<Chat>(&path)? {
        anyhow::ensure!(
            existing.device == request.device && existing.cwd == cwd && existing.agent == agent,
            "saved chat owner or launch changed"
        );
        return Ok(());
    }
    write(
        &path,
        &Chat {
            device: request.device.clone(),
            mobile: true,
            cwd: cwd.to_owned(),
            agent,
            original: None,
            display: None,
            attempts: Vec::new(),
        },
    )
}

fn session_agent(metadata: &meta::SessionMeta) -> Option<SessionAgent> {
    match metadata.harness.as_deref() {
        Some("claude") => Some(SessionAgent::Claude),
        Some("codex") => Some(SessionAgent::Codex),
        _ => None,
    }
}

fn chat_id_for_session(metadata: &meta::SessionMeta) -> String {
    if metadata.source.kind == MOBILE_SOURCE_KIND {
        if let Some(id) = metadata
            .source
            .external_run_id
            .as_deref()
            .filter(|id| is_request_id(id))
        {
            return id.to_ascii_lowercase();
        }
    }

    // Local terminal IDs are not UUIDs. Derive a stable chat ID so backfill
    // and launch registration agree without using an integration's request ID.
    use sha2::{Digest, Sha256};
    let hash = Sha256::digest(format!("latch:saved-chat:{}", metadata.id));
    let hex: String = hash[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "{}-{}-8{}-a{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

impl From<meta::SessionMeta> for ChatDisplay {
    fn from(metadata: meta::SessionMeta) -> Self {
        Self {
            name: metadata.name,
            title: metadata.title,
            created_at: metadata.created_at,
        }
    }
}

fn register_session(
    home: &LatchHome,
    metadata: meta::SessionMeta,
    agent: SessionAgent,
) -> anyhow::Result<()> {
    let path = chat_path(home, &chat_id_for_session(&metadata))?;
    if let Some(mut chat) = read::<Chat>(&path)? {
        // A mobile launch has a receipt before we can know its terminal ID.
        if metadata.source.kind == MOBILE_SOURCE_KIND
            && chat.original.is_none()
            && chat.agent == agent
            && chat.cwd == metadata.cwd
        {
            chat.original = Some(metadata.id.clone());
            chat.display = Some(metadata.into());
            write(&path, &chat)?;
        }
        return Ok(());
    }
    write(
        &path,
        &Chat {
            device: None,
            mobile: metadata.source.kind == MOBILE_SOURCE_KIND,
            cwd: metadata.cwd.clone(),
            agent,
            original: Some(metadata.id.clone()),
            display: Some(metadata.into()),
            attempts: Vec::new(),
        },
    )
}

/// Called before launch metadata is published. Gateway creation already
/// reserves a chat ID, and a resume belongs to its existing record.
pub(crate) fn register_host_launch(
    home: &LatchHome,
    metadata: &meta::SessionMeta,
) -> anyhow::Result<()> {
    if !matches!(
        metadata.source.kind.as_str(),
        MOBILE_SOURCE_KIND | RESUME_SOURCE_KIND
    ) {
        if let Some(agent) = session_agent(metadata) {
            let mut metadata = metadata.clone();
            metadata.cwd = metadata.cwd.canonicalize()?;
            register_session(home, metadata, agent)?;
        }
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceBinding {
    connector: String,
    agent_session_id: Option<String>,
    source: PathBuf,
    native_transcript_path: Option<PathBuf>,
}

fn backfill_binding(home: &LatchHome, id: &SessionId, agent: SessionAgent) -> anyhow::Result<()> {
    if !home.session(id).conversation_source_binding().is_file() {
        return Ok(());
    }
    let path = observation_path(home, id)?;
    let _lock = lock_observation(&path)?;
    if read::<Observation>(&path)?.is_none() {
        if let Some(observation) = legacy_observation(home, id, agent)? {
            write(&path, &observation)?;
        }
    }
    Ok(())
}

fn legacy_observation(
    home: &LatchHome,
    id: &SessionId,
    agent: SessionAgent,
) -> anyhow::Result<Option<Observation>> {
    let paths = home.session(id);
    let Some(source) = read::<SourceBinding>(&paths.conversation_source_binding())? else {
        return Ok(None);
    };
    let Some(native_id) = source.agent_session_id.filter(|id| is_request_id(id)) else {
        return Ok(None);
    };
    let binding = Binding {
        native_id,
        history: source.native_transcript_path.unwrap_or(source.source),
    };
    if source.connector != agent.harness()
        || !binding.history.is_absolute()
        || !history_named(agent, &binding.native_id, &binding.plain_history(agent))
    {
        return Ok(None);
    }
    if agent == SessionAgent::Claude {
        // The legacy sidecar kept only the most recent binding. Earlier hook
        // records may show this terminal had switched to a different chat.
        let prior_records = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
            .open(paths.conversation_source_hooks())
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Some(Observation::Bound(binding)))
            }
            Err(error) => return Err(error.into()),
        };
        use std::io::BufRead;
        // Bound memory per record and scan only the file's current length.
        // Long, valid hook logs still participate in backfill.
        const MAX_HOOK_RECORD_BYTES: u64 = 8 * 1024 * 1024;
        let metadata = prior_records.metadata()?;
        anyhow::ensure!(metadata.is_file(), "Claude hook log must be a regular file");
        let mut records = io::BufReader::new(prior_records.take(metadata.len()));
        let mut line = Vec::new();
        loop {
            line.clear();
            let count = (&mut records)
                .take(MAX_HOOK_RECORD_BYTES)
                .read_until(b'\n', &mut line)?;
            if count == 0 {
                break;
            }
            if count as u64 == MAX_HOOK_RECORD_BYTES && !line.ends_with(b"\n") {
                return Ok(Some(Observation::Ambiguous));
            }
            let Ok(record) = serde_json::from_slice::<serde_json::Value>(&line) else {
                continue;
            };
            let Some(object) = record.as_object() else {
                continue;
            };
            if let (Some(prior_id), Some(prior_path)) = (
                crate::observer::native_id_from_record(object),
                crate::observer::binding_from_record(object),
            ) {
                if prior_id != binding.native_id || prior_path != binding.history {
                    return Ok(Some(Observation::Ambiguous));
                }
            }
        }
    }
    Ok(Some(Observation::Bound(binding)))
}

fn backfill(home: &LatchHome) -> anyhow::Result<()> {
    home.ensure()?;
    let _lock = CreationLock::acquire(home)?;
    for id in home.session_ids()? {
        let Ok(metadata) = meta::read(&home.session(&id)) else {
            continue;
        };
        if session_agent(&metadata).is_some()
            && !chat_path(home, &chat_id_for_session(&metadata))?.exists()
        {
            backfill_session(home, &id, metadata)?;
        }
    }
    Ok(())
}

fn backfill_session(
    home: &LatchHome,
    id: &SessionId,
    metadata: meta::SessionMeta,
) -> anyhow::Result<()> {
    let Some(agent) = session_agent(&metadata) else {
        return Ok(());
    };
    if metadata.source.kind == RESUME_SOURCE_KIND || resume_operation(home, &metadata)?.is_some() {
        return Ok(());
    }
    if let Err(error) = backfill_binding(home, id, agent) {
        eprintln!("latch: cannot backfill saved chat binding for {id}: {error}");
    }
    if observation(home, id.as_str())?.is_some() {
        register_session(home, metadata, agent)?;
    }
    Ok(())
}

/// Preserve a legacy binding before removing the only copy of its sidecar.
pub(crate) fn preserve_before_remove(home: &LatchHome, id: &SessionId) -> anyhow::Result<()> {
    let metadata = meta::read(&home.session(id))?;
    let _lock = CreationLock::acquire(home)?;
    backfill_session(home, id, metadata)
}

fn backfill_mobile_chat(home: &LatchHome, chat_id: &str) -> anyhow::Result<()> {
    if request_reserved(home, chat_id)? {
        return Ok(());
    }
    if let Some(session) = find_remote_session(home, chat_id)? {
        let id = SessionId::parse(&session.id)?;
        let metadata = meta::read(&home.session(&id))?;
        backfill_session(home, &id, metadata)?;
    }
    Ok(())
}

pub(super) fn record_original(
    home: &LatchHome,
    request_id: &str,
    session_id: &str,
) -> anyhow::Result<()> {
    let path = chat_path(home, request_id)?;
    if let Some(mut chat) = read::<Chat>(&path)? {
        if chat.original.is_none() {
            let id = SessionId::parse(session_id)?;
            let metadata = meta::read(&home.session(&id))?;
            chat.original = Some(session_id.to_owned());
            chat.display = Some(metadata.into());
            write(&path, &chat)?;
        }
    }
    Ok(())
}

pub(super) fn has_original(home: &LatchHome, request_id: &str) -> anyhow::Result<bool> {
    Ok(read::<Chat>(&chat_path(home, request_id)?)?.is_some_and(|chat| chat.original.is_some()))
}

/// Each terminal can witness one exact native conversation. Codex may report
/// either storage form of the same rollout.
pub(crate) fn observe(
    home: &LatchHome,
    session: &SessionId,
    harness: &str,
    id: Option<&str>,
    source: &Path,
) -> anyhow::Result<bool> {
    let meta = meta::read(&home.session(session))?;
    let Some(agent) = session_agent(&meta).filter(|agent| agent.harness() == harness) else {
        return Ok(true);
    };
    let expected = resume_operation(home, &meta)?;
    let is_resumed = expected.is_some();
    if meta.source.kind == RESUME_SOURCE_KIND && !is_resumed {
        return Ok(false);
    }
    let Some(id) = id else {
        return Ok(!is_resumed);
    };
    let binding = Binding {
        native_id: id.to_owned(),
        history: source.to_owned(),
    };
    let accepted = if let Some(chat_id) = expected {
        match read::<Chat>(&chat_path(home, &chat_id)?)? {
            Some(chat) => original_binding(home, &chat, &chat_id)?
                .is_some_and(|original| original.matches(agent, &binding)),
            None => false,
        }
    } else {
        true
    };
    let path = observation_path(home, session)?;
    let _lock = lock_observation(&path)?;
    let mut previous = read::<Observation>(&path)?;
    if previous.is_none() && !is_resumed {
        if let Some(legacy) = legacy_observation(home, session, agent)? {
            write(&path, &legacy)?;
            previous = Some(legacy);
        }
    }
    if matches!(previous, Some(Observation::Ambiguous)) {
        return Ok(!is_resumed);
    }
    let valid = accepted && is_request_id(id) && source.is_absolute();
    let verified = match &previous {
        Some(Observation::Bound(current)) => valid && current.matches(agent, &binding),
        None => valid,
        Some(Observation::Ambiguous) => false,
    };
    match previous {
        Some(_) if verified => {}
        None if valid => write(&path, &Observation::Bound(binding))?,
        Some(_) => write(&path, &Observation::Ambiguous)?,
        None if is_resumed => write(&path, &Observation::Ambiguous)?,
        None => {}
    }
    Ok(!is_resumed || verified)
}

fn resume_operation(home: &LatchHome, meta: &meta::SessionMeta) -> anyhow::Result<Option<String>> {
    if matches!(
        meta.source.kind.as_str(),
        MOBILE_SOURCE_KIND | RESUME_SOURCE_KIND
    ) {
        if let Some(request_id) = meta
            .source
            .external_run_id
            .as_deref()
            .filter(|id| is_request_id(id))
        {
            return read(&reservation(home, request_id)?);
        }
    }
    Ok(None)
}

fn lock_observation(path: &Path) -> anyhow::Result<File> {
    let lock = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(FILE_MODE)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path.with_extension("lock"))?;
    // Observer callbacks can overlap. This lock is independent of creation.
    anyhow::ensure!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) } == 0,
        "cannot lock chat observation"
    );
    Ok(lock)
}

fn observation(home: &LatchHome, session_id: &str) -> anyhow::Result<Option<Observation>> {
    let id = SessionId::parse(session_id)?;
    read(&observation_path(home, &id)?)
}

fn latest_session(home: &LatchHome, chat: &Chat, id: &str) -> anyhow::Result<Option<String>> {
    if let Some(attempt) = chat.attempts.iter().rev().find(|attempt| !attempt.failed) {
        if let Some(session) = &attempt.session_id {
            return Ok(Some(session.clone()));
        }
        if let Some(session) = find_resumed_session(home, &attempt.request_id)? {
            return Ok(Some(session.id));
        }
        // The id was accepted durably and its outcome still cannot be proven.
        // Starting another process here could produce a second active chat.
        anyhow::bail!("a previous resume launch has no recoverable outcome");
    }
    if chat.original.is_some() {
        return Ok(chat.original.clone());
    }
    Ok(find_remote_session(home, id)?.map(|session| session.id))
}

fn original_binding(home: &LatchHome, chat: &Chat, id: &str) -> anyhow::Result<Option<Binding>> {
    let session = match &chat.original {
        Some(session) => session.clone(),
        None => match find_remote_session(home, id)? {
            Some(session) => session.id,
            None => return Ok(None),
        },
    };
    let observed = match observation(home, &session)? {
        None => {
            let session_id = SessionId::parse(&session)?;
            if let Err(error) = backfill_binding(home, &session_id, chat.agent) {
                eprintln!("latch: cannot backfill saved chat binding for {session_id}: {error}");
            }
            observation(home, &session)?
        }
        observed => observed,
    };
    Ok(match observed {
        Some(Observation::Bound(binding)) => Some(binding),
        _ => None,
    })
}

fn original_directory(chat: &Chat) -> bool {
    chat.cwd.canonicalize().is_ok_and(|path| path == chat.cwd) && chat.cwd.is_dir()
}

fn codex_plain_path(path: &Path) -> PathBuf {
    if path.extension() == Some(OsStr::new("zst"))
        && path
            .file_stem()
            .is_some_and(|stem| Path::new(stem).extension() == Some(OsStr::new("jsonl")))
    {
        path.with_extension("")
    } else {
        path.to_owned()
    }
}

fn history_named(agent: SessionAgent, id: &str, history: &Path) -> bool {
    let name = history
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or_default();
    match agent {
        SessionAgent::Claude => name == format!("{id}.jsonl"),
        SessionAgent::Codex => {
            name.starts_with("rollout-") && name.ends_with(&format!("-{id}.jsonl"))
        }
    }
}

/// A filename and UUID alone do not prove that a usable native record remains.
/// Check one bounded prefix for the exact transcript identity and a prior turn.
fn history_available(agent: SessionAgent, binding: &Binding) -> bool {
    let history = binding.plain_history(agent);
    if !history_named(agent, &binding.native_id, &history) {
        return false;
    }

    let open = |path: &Path| {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other("native history must be a regular file"));
        }
        Ok(file)
    };
    match open(&history) {
        Ok(file) => {
            history_has_user_turn(agent, &binding.native_id, file.take(HISTORY_PREFIX_BYTES))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && agent == SessionAgent::Codex => {
            let Ok(file) = open(&history.with_extension("jsonl.zst")) else {
                return false;
            };
            let Ok(mut decoder) = zstd::stream::read::Decoder::new(file) else {
                return false;
            };
            // Bound the decoder's window as well as the decompressed prefix.
            if decoder.window_log_max(27).is_err() {
                return false;
            }
            let mut prefix = Vec::new();
            let Ok(bytes) = decoder.take(HISTORY_PREFIX_BYTES).read_to_end(&mut prefix) else {
                return false;
            };
            if bytes as u64 == HISTORY_PREFIX_BYTES {
                // The limit may split a record. Only examine complete lines.
                prefix.truncate(
                    prefix
                        .iter()
                        .rposition(|byte| *byte == b'\n')
                        .map_or(0, |i| i + 1),
                );
            }
            history_has_user_turn(agent, &binding.native_id, prefix.as_slice())
        }
        Err(_) => false,
    }
}

fn history_has_user_turn(agent: SessionAgent, id: &str, prefix: impl Read) -> bool {
    use std::io::BufRead;
    let records = io::BufReader::new(prefix)
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok());
    let mut codex_identity = false;
    for record in records {
        let kind = record["type"].as_str();
        match agent {
            SessionAgent::Claude => {
                if kind == Some("user") && record["sessionId"].as_str() == Some(id) {
                    return true;
                }
            }
            SessionAgent::Codex => {
                if kind == Some("session_meta") {
                    if record["payload"]["id"].as_str() != Some(id) {
                        return false;
                    }
                    codex_identity = true;
                } else if codex_identity
                    && kind == Some("event_msg")
                    && (record["payload"]["type"] == "user_message"
                        || (record["payload"]["type"] == "item_completed"
                            && record["payload"]["item"]["type"] == "UserMessage"))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn qualified_program(agent: SessionAgent) -> Result<PathBuf, &'static str> {
    const UNKNOWN_VERSION: &str = "Latch could not determine the installed harness version.";
    let (minimum, blocked) =
        version_policy(agent).ok_or("Codex resume has not been verified by Latch.")?;
    let program =
        resolve_agent_program(agent).ok_or("The harness executable is unavailable on the host.")?;
    let mut child = Command::new(&program)
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|_| UNKNOWN_VERSION)?;
    let deadline = Instant::now() + AGENT_LOOKUP_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(UNKNOWN_VERSION);
            }
        }
    }
    let mut output = String::new();
    child
        .stdout
        .take()
        .ok_or(UNKNOWN_VERSION)?
        .take(128)
        .read_to_string(&mut output)
        .map_err(|_| UNKNOWN_VERSION)?;
    let mut parts = output.split_whitespace();
    let version = match agent {
        SessionAgent::Claude => parts.next(),
        SessionAgent::Codex => parts.nth(1),
    }
    .and_then(parse_version)
    .ok_or(UNKNOWN_VERSION)?;
    check_version(version, minimum, blocked)?;
    Ok(program)
}

fn load_chat(home: &LatchHome, id: &str) -> Result<(PathBuf, Chat), ResumeError> {
    let path = chat_path(home, id)?;
    let Some(chat) = read::<Chat>(&path)? else {
        return Err(ResumeError::Unknown);
    };
    Ok((path, chat))
}

fn ended(
    home: &LatchHome,
    id: &str,
    states: &HashMap<String, engine::SessionState>,
) -> anyhow::Result<bool> {
    let id = SessionId::parse(id)?;
    let paths = home.session(&id);
    // A daemon may have shut down after recording the child's exit.
    // Missing live state alone is insufficient while metadata remains.
    Ok(match states.get(id.as_str()) {
        Some(state) => *state == engine::SessionState::Exited,
        None => !paths.meta().exists() || matches!(engine::retained_exit(&paths), Ok(Some(_))),
    })
}

fn terminal_states(home: &LatchHome) -> anyhow::Result<HashMap<String, engine::SessionState>> {
    Ok(engine::list(home)?
        .into_iter()
        .map(|entry| (entry.id, entry.state))
        .collect())
}

fn unavailable_reason(chat: &Chat, binding: Option<&Binding>) -> Option<&'static str> {
    if chat.attempts.len() >= MAX_ATTEMPTS {
        Some("This saved chat has reached its resume limit.")
    } else if !original_directory(chat) {
        Some("Restore the original working directory or worktree on the host.")
    } else if version_policy(chat.agent).is_none() {
        Some("Codex resume has not been verified by Latch.")
    } else if binding.is_none() {
        Some("The host could not verify an exact native conversation for this chat.")
    } else if !binding.is_some_and(|binding| history_available(chat.agent, binding)) {
        Some("The original native history is unavailable. Check it on the host.")
    } else {
        None
    }
}

pub(crate) fn list(home: &LatchHome) -> anyhow::Result<Vec<SavedChatSummary>> {
    backfill(home)?;
    let dir = home.root().join("saved-chats").join("records");
    let records = match fs::read_dir(&dir) {
        Ok(records) => records,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let states = terminal_states(home)?;
    let mut programs = HashMap::new();
    let mut chats = Vec::new();
    for record in records {
        let record = record?;
        let path = record.path();
        let Some(id) = path.file_stem().and_then(OsStr::to_str) else {
            continue;
        };
        if path.extension().and_then(OsStr::to_str) != Some("json") || !is_request_id(id) {
            continue;
        }
        let Some(chat) = read::<Chat>(&path)? else {
            continue;
        };
        // A partially written launch receipt can block the individual chat.
        // Keep discovering other saved chats even when this one cannot resume.
        let Ok(Some(session_id)) = latest_session(home, &chat, id) else {
            continue;
        };
        if !ended(home, &session_id, &states)? {
            continue;
        }
        let binding = original_binding(home, &chat, id)?;
        let session = SessionId::parse(&session_id)?;
        if binding.is_none()
            && !home.session(&session).meta().exists()
            && !matches!(
                observation(home, chat.original.as_deref().unwrap_or(&session_id))?,
                Some(Observation::Ambiguous)
            )
        {
            continue;
        }
        let reason = unavailable_reason(&chat, binding.as_ref()).or_else(|| {
            *programs
                .entry(chat.agent.harness())
                .or_insert_with(|| qualified_program(chat.agent).err())
        });
        let display = meta::read(&home.session(&session))
            .ok()
            .map(ChatDisplay::from)
            .or(chat.display)
            .unwrap_or_else(|| ChatDisplay {
                name: format!(
                    "{} chat",
                    if chat.agent == SessionAgent::Claude {
                        "Claude"
                    } else {
                        "Codex"
                    }
                ),
                title: None,
                created_at: record
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .map(engine::format_rfc3339)
                    .unwrap_or_default(),
            });
        chats.push(SavedChatSummary {
            chat_id: id.to_owned(),
            session_id,
            name: display.name,
            title: display.title,
            created_at: display.created_at,
            cwd: chat.cwd.to_string_lossy().into_owned(),
            agent: chat.agent,
            can_resume: reason.is_none(),
            reason: reason.map(str::to_owned),
        });
    }
    chats.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then(a.chat_id.cmp(&b.chat_id))
    });
    Ok(chats)
}

pub(crate) fn status(home: &LatchHome, id: &str) -> Result<SavedChatStatus, ResumeError> {
    if !chat_path(home, id)?.exists() {
        let _lock = CreationLock::acquire(home)?;
        backfill_mobile_chat(home, id)?;
    }
    let (_, chat) = load_chat(home, id)?;
    let session_id = latest_session(home, &chat, id)?;
    let mut result = SavedChatStatus {
        target: None,
        session_id,
        verified: false,
        can_resume: false,
        reason: None,
    };
    let original = original_binding(home, &chat, id)?;
    if let Some(session_id) = &result.session_id {
        if ended(home, session_id, &terminal_states(home)?)? {
            result.reason = unavailable_reason(&chat, original.as_ref())
                .or_else(|| qualified_program(chat.agent).err())
                .map(str::to_owned);
            result.can_resume = result.reason.is_none();
        }
        if let Some(Observation::Bound(actual)) = observation(home, session_id)? {
            result.verified = original
                .as_ref()
                .is_some_and(|original| original.matches(chat.agent, &actual));
        }
    }
    let Some(original) = original else {
        result.reason.get_or_insert_with(|| {
            "The host could not verify an exact native conversation for this chat.".to_owned()
        });
        return Ok(result);
    };
    result.target = Some(SavedChatTarget {
        native_id: original.native_id,
        cwd: chat
            .cwd
            .to_str()
            .context("non-UTF-8 saved chat directory")?
            .to_owned(),
        agent: chat.agent,
    });
    Ok(result)
}

pub(crate) fn resume(
    home: &LatchHome,
    id: &str,
    request_id: &str,
) -> Result<RemoteSessionOutcome, ResumeError> {
    let _lock = CreationLock::acquire(home)?;
    if !chat_path(home, id)?.exists() {
        backfill_mobile_chat(home, id)?;
    }
    let (path, mut chat) = load_chat(home, id)?;
    if let Some(attempt) = chat.attempts.iter().find(|a| a.request_id == request_id) {
        return match find_resumed_session(home, request_id)? {
            Some(session) => Ok(RemoteSessionOutcome {
                id: session.id,
                name: session.name,
                created_at: session.created_at,
                reused: true,
            }),
            None => Err(ResumeError::Unavailable(if attempt.failed {
                "This resume attempt could not start. Try again."
            } else {
                "The earlier resume attempt could not be recovered. Check the chat on its host."
            })),
        };
    }
    if request_id == id
        || chat.attempts.len() >= MAX_ATTEMPTS
        || chat_path(home, request_id)?.exists()
        || request_reserved(home, request_id)?
        || read_receipt(home, request_id)?.is_some()
        || find_remote_session(home, request_id)?.is_some()
        || find_resumed_session(home, request_id)?.is_some()
    {
        return Err(ResumeError::Unavailable(
            "This resume request cannot be used. Check the chat on its host.",
        ));
    }
    let Some(session) = latest_session(home, &chat, id)? else {
        return Err(ResumeError::Unknown);
    };
    if !ended(home, &session, &terminal_states(home)?)? {
        return Err(ResumeError::Unavailable(
            "The previous terminal has not confirmed it ended. Check it on the host.",
        ));
    }
    let binding = original_binding(home, &chat, id)?;
    if let Some(reason) = unavailable_reason(&chat, binding.as_ref()) {
        return Err(ResumeError::Unavailable(reason));
    }
    let binding = binding.expect("available saved chat has a binding");
    let program = qualified_program(chat.agent).map_err(ResumeError::Unavailable)?;
    let mut argv = vec![program.display().to_string()];
    argv.extend(resume_args(chat.agent, &binding.native_id));
    let mut manifest = run_manifest(
        argv,
        ManifestOptions {
            cwd: chat.cwd.clone(),
            size: REMOTE_INITIAL_SIZE,
            display: DisplayMetadata {
                name: chat.display.as_ref().map(|display| display.name.clone()),
                title: chat
                    .display
                    .as_ref()
                    .and_then(|display| display.title.clone()),
                source: crate::session::manifest::SourceInfo {
                    kind: if chat.mobile || chat.device.is_some() {
                        // Freeform phone clients use mobile provenance to
                        // reconcile a lost response against the terminal list.
                        MOBILE_SOURCE_KIND
                    } else {
                        RESUME_SOURCE_KIND
                    }
                    .to_owned(),
                    external_run_id: Some(request_id.to_owned()),
                    request_id: None,
                },
                ..DisplayMetadata::default()
            },
        },
    );
    manifest.launch.agent = Some(hosted_agent_kind(chat.agent));
    manifest.launch.login_shell = Some(LoginShell {
        path: login_shell_path(),
        prelude: None,
    });
    write(&reservation(home, request_id)?, &id)?;
    chat.attempts.push(Attempt {
        request_id: request_id.to_owned(),
        session_id: None,
        failed: false,
    });
    write(&path, &chat)?;

    let outcome = create_session_detached(CreateOptions {
        home: home.clone(),
        manifest,
    });
    let attempt = chat.attempts.last_mut().expect("accepted attempt");
    match outcome {
        Ok(created) => {
            let meta = meta::read(&created.paths)?;
            attempt.session_id = Some(created.id.to_string());
            write(&path, &chat)?;
            Ok(RemoteSessionOutcome {
                id: meta.id,
                name: meta.name,
                created_at: meta.created_at,
                reused: false,
            })
        }
        Err(error) => {
            if find_resumed_session(home, request_id)?.is_none() {
                attempt.failed = true;
                write(&path, &chat)?;
            }
            Err(ResumeError::Failed(error))
        }
    }
}

pub(super) fn resume_local(
    home: &LatchHome,
    id: &str,
    request_id: &str,
) -> anyhow::Result<RemoteSessionOutcome> {
    let map_error = |error| match error {
        ResumeError::Unknown => anyhow::anyhow!("saved chat could not be found"),
        ResumeError::Unavailable(reason) => anyhow::anyhow!("{reason}"),
        ResumeError::Failed(error) => error,
    };
    anyhow::ensure!(
        is_request_id(id) && is_request_id(request_id),
        "saved chat and operation identifiers must be UUIDs"
    );
    let id = id.to_ascii_lowercase();
    let request_id = request_id.to_ascii_lowercase();
    let outcome = resume(home, &id, &request_id).map_err(map_error)?;
    let (_, chat) = load_chat(home, &id).map_err(map_error)?;
    let deadline = Instant::now() + Duration::from_secs(15);
    let expected =
        original_binding(home, &chat, &id)?.context("original binding is no longer available")?;
    loop {
        match observation(home, &outcome.id)? {
            Some(Observation::Bound(actual)) if expected.matches(chat.agent, &actual) => {
                anyhow::ensure!(
                    terminal_states(home)?.get(&outcome.id) == Some(&engine::SessionState::Running),
                    "the verified terminal has already stopped"
                );
                return Ok(outcome);
            }
            Some(_) => {
                anyhow::bail!("the relaunched terminal did not verify the saved chat identity")
            }
            None if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(200)),
            None => anyhow::bail!("still waiting to verify the relaunched chat identity"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    const NATIVE_ID: &str = "a62041a7-aabc-4cc8-ae96-18464e2d5a5a";
    const CODEX_USER_TURN: &str =
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\"}}\n";

    fn codex_binding(dir: &Path) -> Binding {
        Binding {
            native_id: NATIVE_ID.to_owned(),
            history: dir.join(format!("rollout-2026-12-12T12-00-00-{NATIVE_ID}.jsonl")),
        }
    }

    fn codex_meta(id: &str) -> String {
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n")
    }

    fn compress_history(path: &Path, content: &[u8]) {
        fs::write(path, zstd::stream::encode_all(content, 0).unwrap()).unwrap();
    }

    #[test]
    fn codex_history_prefers_plain_and_falls_back_to_the_compressed_sibling() {
        let temp = tempfile::tempdir().unwrap();
        let binding = codex_binding(temp.path());
        let archive = binding.history.with_extension("jsonl.zst");
        let content = codex_meta(NATIVE_ID)
            + "{\"type\":\"event_msg\",\"payload\":{\"type\":\"item_completed\",\"item\":{\"type\":\"UserMessage\"}}}\n";
        fs::write(&binding.history, &content).unwrap();
        assert!(history_available(SessionAgent::Codex, &binding));

        fs::write(&archive, "corrupt archive").unwrap();
        assert!(history_available(SessionAgent::Codex, &binding));
        fs::remove_file(&binding.history).unwrap();
        assert!(!history_available(SessionAgent::Codex, &binding));
        compress_history(&archive, content.as_bytes());
        let before = fs::read(&archive).unwrap();
        assert!(history_available(SessionAgent::Codex, &binding));
        assert!(!binding.history.exists());
        assert_eq!(fs::read(&archive).unwrap(), before);

        fs::write(&binding.history, "unusable plain history").unwrap();
        assert!(!history_available(SessionAgent::Codex, &binding));
    }

    #[test]
    fn compressed_history_requires_the_same_identity_and_a_user_turn_within_the_limit() {
        let temp = tempfile::tempdir().unwrap();
        let binding = codex_binding(temp.path());
        let archive = binding.history.with_extension("jsonl.zst");
        let wrong_thread = codex_meta("dbb1e799-2371-4ccd-861e-44ceaa200ff6") + CODEX_USER_TURN;
        compress_history(&archive, wrong_thread.as_bytes());
        assert!(!history_available(SessionAgent::Codex, &binding));

        let mut content = codex_meta(NATIVE_ID);
        compress_history(&archive, content.as_bytes());
        assert!(!history_available(SessionAgent::Codex, &binding));
        content.push_str(&" ".repeat(HISTORY_PREFIX_BYTES as usize));
        content.push('\n');
        content.push_str(CODEX_USER_TURN);
        compress_history(&archive, content.as_bytes());
        assert!(!history_available(SessionAgent::Codex, &binding));

        let valid = codex_meta(NATIVE_ID) + CODEX_USER_TURN;
        let mut truncated = zstd::stream::encode_all(valid.as_bytes(), 0).unwrap();
        truncated.pop();
        fs::write(&archive, truncated).unwrap();
        assert!(!history_available(SessionAgent::Codex, &binding));
    }

    #[test]
    fn codex_binding_accepts_the_same_rollout_in_either_storage_form() {
        let binding = codex_binding(Path::new("/history"));
        let mut observed = Binding {
            history: binding.history.with_extension("jsonl.zst"),
            ..binding.clone()
        };
        assert!(binding.matches(SessionAgent::Codex, &observed));
        assert!(observed.matches(SessionAgent::Codex, &binding));
        assert!(!binding.matches(SessionAgent::Claude, &observed));
        observed.history =
            Path::new("/different-history").join(observed.history.file_name().unwrap());
        assert!(!binding.matches(SessionAgent::Codex, &observed));
        observed.history = binding.history.clone();
        observed.native_id = "dbb1e799-2371-4ccd-861e-44ceaa200ff6".to_owned();
        assert!(!binding.matches(SessionAgent::Codex, &observed));
    }

    #[test]
    fn legacy_directory_identity_is_ignored_but_redirects_and_missing_paths_fail() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let cwd = root.join("work");
        fs::create_dir(&cwd).unwrap();
        // These deliberately bogus values simulate a previous boot's device
        // number and inode. Old records must deserialize without migration.
        let chat: Chat = serde_json::from_value(serde_json::json!({
            "device": "phone", "cwd": cwd,
            "device_number": 0, "inode": 0, "agent": "claude",
            "original": null, "attempts": []
        }))
        .unwrap();
        assert!(original_directory(&chat));
        let moved = root.join("moved");
        fs::rename(&cwd, &moved).unwrap();
        assert!(!original_directory(&chat));
        symlink(&moved, &cwd).unwrap();
        assert!(!original_directory(&chat));
        fs::remove_file(&cwd).unwrap();
        fs::write(&cwd, "").unwrap();
        assert!(!original_directory(&chat));
        fs::remove_file(&cwd).unwrap();
        fs::create_dir(&cwd).unwrap();
        assert!(original_directory(&chat));
    }

    #[test]
    fn versions_are_compared_numerically_with_a_blocklist() {
        let (minimum, blocked) = version_policy(SessionAgent::Claude).unwrap();
        let allowed = |version| check_version(parse_version(version).unwrap(), minimum, blocked);
        assert!(allowed("2.1.329").is_err());
        assert!(allowed("2.1.330").is_ok());
        assert!(allowed("2.1.331").is_ok());
        assert!(allowed("2.1.1000").is_ok());
        assert!(check_version((2, 1, 331), minimum, &[(2, 1, 331)]).is_err());
        assert!(parse_version("2.1.330-preview").is_none());
        let (minimum, blocked) = version_policy(SessionAgent::Codex).unwrap();
        assert!(check_version((0, 177, 2), minimum, blocked).is_err());
        assert!(check_version((0, 177, 3), minimum, blocked).is_ok());
    }

    fn session(home: &LatchHome, kind: &str, harness: &str, cwd: &Path) -> meta::SessionMeta {
        let manifest = run_manifest(
            vec![harness.to_owned()],
            ManifestOptions {
                cwd: cwd.to_owned(),
                size: REMOTE_INITIAL_SIZE,
                display: DisplayMetadata {
                    source: crate::session::manifest::SourceInfo {
                        kind: kind.to_owned(),
                        external_run_id: Some("dcfebbde-af2d-4c8d-b271-3002f55f4f3d".to_owned()),
                        request_id: None,
                    },
                    ..DisplayMetadata::default()
                },
            },
        );
        let id = SessionId::generate();
        let metadata = meta::derive(meta::MetaRequest {
            id: id.as_str(),
            launch: &manifest.launch,
            display: &manifest.display,
            created_at: "2026-12-12T12:00:00Z",
        });
        let paths = home.session(&id);
        paths.ensure().unwrap();
        meta::write_once(&paths, &metadata).unwrap();
        metadata
    }

    #[test]
    fn host_launchers_register_agents_and_never_treat_external_ids_as_resume_operations() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path().join("latch"));
        home.ensure().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        for kind in ["cli", "desktop", "overlord"] {
            for agent in [SessionAgent::Claude, SessionAgent::Codex] {
                let metadata = session(&home, kind, agent.harness(), &cwd);
                let session_id = SessionId::parse(&metadata.id).unwrap();
                let chat_id = chat_id_for_session(&metadata);
                assert_ne!(
                    Some(chat_id.as_str()),
                    metadata.source.external_run_id.as_deref()
                );
                register_host_launch(&home, &metadata).unwrap();
                write(
                    &reservation(&home, metadata.source.external_run_id.as_deref().unwrap())
                        .unwrap(),
                    &chat_id,
                )
                .unwrap();
                let path = cwd.join(format!("{NATIVE_ID}.jsonl"));
                assert!(
                    observe(&home, &session_id, agent.harness(), Some(NATIVE_ID), &path).unwrap()
                );
                let (_, chat) = load_chat(&home, &chat_id).unwrap();
                assert_eq!(chat.original.as_deref(), Some(metadata.id.as_str()));
                assert_eq!(chat.agent, agent);
                assert_eq!(
                    original_binding(&home, &chat, &chat_id)
                        .unwrap()
                        .unwrap()
                        .native_id,
                    NATIVE_ID
                );
            }
        }
        let shell = session(&home, "desktop", "zsh", &cwd);
        register_host_launch(&home, &shell).unwrap();
        assert!(matches!(
            load_chat(&home, &chat_id_for_session(&shell)),
            Err(ResumeError::Unknown)
        ));
    }

    #[test]
    fn legacy_binding_backfills_after_a_retained_exit_and_preserves_ambiguity() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path().join("latch"));
        home.ensure().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        let metadata = session(&home, "overlord", "claude", &cwd);
        let id = SessionId::parse(&metadata.id).unwrap();
        let paths = home.session(&id);
        let source = cwd.join(format!("{NATIVE_ID}.jsonl"));
        write(
            &paths.conversation_source_binding(),
            &serde_json::json!({
                "connector": "claude", "agentSessionId": NATIVE_ID, "source": source
            }),
        )
        .unwrap();
        write(
            &paths.dir().join(latchd::paths::EXIT_RECORD),
            &serde_json::json!({
                "status": 0, "signal": null, "exited_at": 1
            }),
        )
        .unwrap();

        let chats = list(&home).unwrap();
        assert_eq!(chats.len(), 1);
        assert_eq!(chats[0].chat_id, chat_id_for_session(&metadata));
        assert_eq!(chats[0].session_id, metadata.id);
        assert_eq!(
            status(&home, &chats[0].chat_id)
                .unwrap()
                .target
                .unwrap()
                .native_id,
            NATIVE_ID
        );

        // Simulate older on-disk hook records where the sidecar was overwritten.
        fs::remove_file(observation_path(&home, &id).unwrap()).unwrap();
        fs::write(
            paths.conversation_source_hooks(),
            format!(
                "{}\n",
                serde_json::json!({
                    "session_id": "dbb1e799-2371-4ccd-861e-44ceaa200ff6", "transcript_path": source
                })
            ),
        )
        .unwrap();
        assert!(status(&home, &chats[0].chat_id).unwrap().target.is_none());
        assert!(matches!(
            observation(&home, &metadata.id).unwrap(),
            Some(Observation::Ambiguous)
        ));

        let unlisted = session(&home, "desktop", "claude", &cwd);
        let unlisted_id = SessionId::parse(&unlisted.id).unwrap();
        let unlisted_paths = home.session(&unlisted_id);
        write(
            &unlisted_paths.conversation_source_binding(),
            &serde_json::json!({"connector": "claude", "agentSessionId": NATIVE_ID, "source": source}),
        )
        .unwrap();
        preserve_before_remove(&home, &unlisted_id).unwrap();
        unlisted_paths.remove().unwrap();
        let status = status(&home, &chat_id_for_session(&unlisted)).unwrap();
        assert_eq!(status.target.unwrap().native_id, NATIVE_ID);
    }

    #[test]
    fn resume_recovery_accepts_host_and_legacy_mobile_provenance_only() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path().join("latch"));
        home.ensure().unwrap();
        let cwd = temp.path().canonicalize().unwrap();
        let unrelated = session(&home, "overlord", "claude", &cwd);
        let request_id = unrelated.source.external_run_id.unwrap();
        assert!(find_resumed_session(&home, &request_id).unwrap().is_none());
        let host_resume = session(&home, RESUME_SOURCE_KIND, "claude", &cwd);
        assert_eq!(
            find_resumed_session(&home, &request_id)
                .unwrap()
                .unwrap()
                .id,
            host_resume.id
        );
        assert!(find_remote_session(&home, &request_id).unwrap().is_none());
        home.session(&SessionId::parse(&host_resume.id).unwrap())
            .remove()
            .unwrap();
        let mobile = session(&home, MOBILE_SOURCE_KIND, "claude", &cwd);
        assert_eq!(
            find_resumed_session(&home, &request_id)
                .unwrap()
                .unwrap()
                .id,
            mobile.id
        );
    }
}
