//! Raw, bounded agent hook capture used by future conversation connectors.
//!
//! This module deliberately performs no normalization and exposes no client
//! event contract. Agent-owned source data remains authoritative.

use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use serde_json::Value;

use crate::session::manifest::LaunchManifest;
use crate::session::paths::{LatchHome, SessionId, SessionPaths, DIR_MODE, FILE_MODE};

pub mod codex;
use crate::util::shell_quote;

const MAX_HOOK_BYTES: usize = 1024 * 1024;
const CLAUDE_PLUGIN_NAME: &str = "latch-conversation-observer";
/// Version 3 adds the `Elicitation`, `ElicitationResult` and `Notification`
/// hooks. Version 4 adds the activity hooks: `SubagentStart`, `SubagentStop`,
/// `TaskCreated`, `TaskCompleted`, `PreCompact`, `PostCompact`, `StopFailure`
/// and `PostModelSwitch`. Version 5 adds `SessionEnd`, so pending background
/// work is cleared when the session exits. Version 6 adds `Interrupt`, where
/// Claude knows it, and `UserPromptSubmit` for the files sent with a prompt. A
/// running Claude keeps the hook set of the plugin directory it launched with,
/// so the connector never relies on them for older launches.
const OBSERVER_VERSION: u32 = 6;
/// The first Claude Code with the `Interrupt` hook event. An older one may
/// open a dialog at start over a hook event it does not know, so it is given a
/// plugin directory without that event.
const INTERRUPT_HOOK_MIN_CLAUDE: (u32, u32, u32) = (2, 1, 335);
/// How long a launch waits for `claude --version`.
const CLAUDE_VERSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);
/// Files of one prompt that its record names.
const MAX_PROMPT_ATTACHMENTS: usize = 16;
/// Free-text hook fields the connector shows at most a summary of. They are
/// cut before the record reaches the sidecar, so one long subagent answer or
/// compaction summary cannot crowd the hook source.
const BOUNDED_HOOK_FIELDS: [&str; 5] = [
    "last_assistant_message",
    "compact_summary",
    "task_description",
    "error_details",
    "custom_instructions",
];
const MAX_HOOK_FIELD_BYTES: usize = 4 * 1024;
const CODEX_SOURCE_ENV: &str = "LATCH_CODEX_CONVERSATION_SOURCE";
const CLAUDE_BRIDGE_PLUGIN_NAME: &str = "latch-conversation-bridge";
/// Version of the bridge module and of the records and commands it exchanges
/// with the connector. The plugin directory is stamped with it, for the same
/// reason the observer's is: a running Claude keeps the module it loaded.
/// Version 4 adds the `session.usage` record (model, context, rate limits,
/// cost) after each main-loop turn. Version 5 settles a permission for a call
/// inside a Code Mode script through the permission hook (`in_script` on
/// `permission.open`), so a phone answer allows or refuses that call alone.
/// Version 6 holds a message sent mid-turn inside the module until the turn
/// ends, so `withdraw_prompt` can take it back and `steer_prompt` can send it
/// into the running turn. Version 8 takes who asked for a stop with
/// `abort_turn` and reports it as `stopped_by` on that turn's `turn.complete`.
pub const CLAUDE_BRIDGE_VERSION: u32 = 8;
/// Set to `0` to launch Claude with the observer alone.
const CLAUDE_BRIDGE_ENV: &str = "LATCH_CLAUDE_BRIDGE";
/// `hook_event_name` of every record the bridge module writes.
pub const CLAUDE_BRIDGE_EVENT: &str = "LatchBridge";
const CLAUDE_BRIDGE_MODULE: &str = include_str!("../assets/claude-bridge/hooks/register.ts");
const MAX_BRIDGE_COMMAND_BYTES: usize = 1024 * 1024 + 4096;

/// The observer version that first registers a `Stop` hook. A session whose
/// Claude process was launched with an older plugin directory never emits
/// `Stop`, so the connector must not treat its silence as a turn boundary.
/// Compare a hook record's stamped `latch_observer_version` against this
/// constant rather than assuming the currently running `latch` binary's
/// compiled `OBSERVER_VERSION` describes every already-running session: the
/// binary can be upgraded in place while an older Claude process keeps
/// running against the plugin directory (and hook set) it was launched with.
pub const STOP_HOOK_MIN_OBSERVER_VERSION: u32 = 2;

struct PrivateWrite<'a> {
    path: &'a Path,
    contents: &'a [u8],
    mode: u32,
}

/// Injects Latch's private raw-source observer into a directly launched Claude process.
pub fn prepare_claude_launch(
    home: &LatchHome,
    manifest: &mut LaunchManifest,
) -> anyhow::Result<()> {
    if crate::session::meta::launch_harness(&manifest.launch) != Some("claude") {
        return Ok(());
    }
    let interrupts = claude_version(&manifest.launch)
        .is_some_and(|version| version >= INTERRUPT_HOOK_MIN_CLAUDE);
    let mut plugins = vec![ensure_claude_plugin(home, interrupts)?];
    if std::env::var(CLAUDE_BRIDGE_ENV).as_deref() != Ok("0") {
        // A second, separate plugin: a Claude build that cannot load function
        // hooks skips it and still runs the observer's command hooks.
        plugins.push(ensure_claude_bridge(home)?);
    }
    let mut at = 1;
    for plugin in plugins {
        if manifest
            .launch
            .argv
            .windows(2)
            .any(|pair| pair[0] == "--plugin-dir" && Path::new(&pair[1]) == plugin)
        {
            continue;
        }
        manifest.launch.argv.splice(
            at..at,
            ["--plugin-dir".to_owned(), plugin.display().to_string()],
        );
        at += 2;
    }
    Ok(())
}

/// The version of the Claude this launch starts, or `None` when it cannot be
/// told or does not answer in time.
fn claude_version(launch: &crate::session::manifest::LaunchSpec) -> Option<(u32, u32, u32)> {
    use std::process::{Command, Stdio};
    let program = launch.argv.first()?;
    let mut command = match &launch.login_shell {
        // The shell's own PATH decides what a bare name means, so the shell is
        // asked. Its prelude may act, and is left to the launch itself.
        Some(shell) if !Path::new(program).is_absolute() => {
            let mut command = Command::new(&shell.path);
            command.args(["-ilc", "exec \"$@\"", "latch", program]);
            command
        }
        _ => Command::new(program),
    };
    if !launch.inherit_env {
        command.env_clear();
    }
    let mut child = command
        .arg("--version")
        .envs(&launch.env)
        .current_dir(&launch.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + CLAUDE_VERSION_TIMEOUT;
    // A short answer, so the pipe does not fill while the child is waited for;
    // a login shell noisy enough to fill it runs into the deadline.
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut output = String::new();
    child
        .stdout
        .take()?
        .take(64 * 1024)
        .read_to_string(&mut output)
        .ok()?;
    // Last, after anything a login shell's startup files print.
    parse_claude_version(output.lines().rev().find(|line| !line.trim().is_empty())?)
}

/// `2.1.353 (Claude Code)` as numbers.
fn parse_claude_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split_whitespace().next()?.splitn(3, '.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?;
    let digits = patch
        .find(|c: char| !c.is_ascii_digit())
        .map_or(patch, |end| &patch[..end]);
    Some((major, minor, digits.parse().ok()?))
}

/// Answers one request from the bridge module, which reaches the host only by
/// running this binary. `hello` and `event` take one JSON record on stdin and
/// append it to the session's hook sidecar; `hello` answers where commands
/// are queued and `take` hands over, exactly once, every command queued so far.
pub fn serve_claude_bridge(
    home: &LatchHome,
    action: &str,
    reader: impl Read,
) -> anyhow::Result<String> {
    let latch_id = std::env::var(crate::session::paths::SESSION_ID_ENV)
        .context("the Claude bridge did not inherit LATCH_SESSION_ID")?;
    serve_claude_bridge_for(home, &SessionId::parse(&latch_id)?, action, reader)
}

fn serve_claude_bridge_for(
    home: &LatchHome,
    id: &SessionId,
    action: &str,
    reader: impl Read,
) -> anyhow::Result<String> {
    let inbox = home.session(id).conversation_bridge_inbox();
    match action {
        "hello" | "event" => {
            let mut record: Value = serde_json::from_slice(&read_bounded_hook(reader)?)
                .context("Claude bridge record is not JSON")?;
            let object = record
                .as_object_mut()
                .context("Claude bridge record must be an object")?;
            object.insert(
                "hook_event_name".to_owned(),
                Value::from(CLAUDE_BRIDGE_EVENT),
            );
            if action == "hello" {
                object.insert("bridge_event".to_owned(), Value::from("hello"));
                fs::create_dir_all(&inbox)?;
                fs::set_permissions(&inbox, fs::Permissions::from_mode(DIR_MODE))?;
            }
            capture_record(home, id, record, "claude", Some(OBSERVER_VERSION))?;
            Ok(serde_json::json!({ "inbox": inbox }).to_string())
        }
        "take" => {
            let mut names: Vec<_> = match fs::read_dir(&inbox) {
                Ok(entries) => entries
                    .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
                    .filter(|name| name.ends_with(".json"))
                    .collect(),
                Err(_) => Vec::new(),
            };
            names.sort();
            let mut commands = Vec::new();
            for name in names {
                let path = inbox.join(&name);
                let raw = fs::read(&path);
                // Removal is the hand-over. A command that cannot be removed
                // was taken by someone else and must not run twice.
                if fs::remove_file(&path).is_err() {
                    continue;
                }
                if let Some(command) = raw
                    .ok()
                    .filter(|raw| raw.len() <= MAX_BRIDGE_COMMAND_BYTES)
                    .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
                {
                    commands.push(command);
                }
            }
            Ok(Value::Array(commands).to_string())
        }
        _ => bail!("unknown Claude bridge action {action}"),
    }
}

/// Queues one command for the session's bridge module and returns where it
/// was written. The module takes it by removing the file, so its absence is
/// the caller's proof the command was handed over.
pub fn queue_claude_bridge_command(
    paths: &SessionPaths,
    id: &str,
    kind: &str,
    mut payload: serde_json::Map<String, Value>,
) -> anyhow::Result<PathBuf> {
    let inbox = paths.conversation_bridge_inbox();
    fs::create_dir_all(&inbox)?;
    fs::set_permissions(&inbox, fs::Permissions::from_mode(DIR_MODE))?;
    payload.insert("id".to_owned(), Value::from(id));
    payload.insert("kind".to_owned(), Value::from(kind));
    let nanos = crate::util::unix_nanos();
    let name = format!("{nanos:032}-{}", std::process::id());
    let path = inbox.join(format!("{name}.json"));
    // The module may take the command the instant it carries its final name,
    // so everything, its mode included, is settled before the rename.
    let staged = inbox.join(format!(".{name}.staged"));
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(FILE_MODE)
        .open(&staged)
        .with_context(|| format!("cannot write {}", staged.display()))?;
    file.write_all(&serde_json::to_vec(&Value::Object(payload))?)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&staged, &path)?;
    Ok(path)
}

/// Install a session-scoped Codex SessionStart hook. Codex supplies the exact
/// transcript path and thread id to this hook; Latch never searches rollouts.
pub fn prepare_codex_launch(manifest: &mut LaunchManifest) -> anyhow::Result<()> {
    if crate::session::meta::launch_harness(&manifest.launch) != Some("codex") {
        return Ok(());
    }
    install_codex_hook(&mut manifest.launch.argv)
}

fn install_codex_hook(argv: &mut Vec<String>) -> anyhow::Result<()> {
    let executable = fs::canonicalize(std::env::current_exe()?)?;
    let command = format!("{} __codex-conversation-hook", shell_quote(&executable));
    let hook = format!(
        "hooks.SessionStart=[{{hooks=[{{type=\"command\",command={}}}]}}]",
        serde_json::to_string(&command)?
    );
    // Resume has its own CLI argument parser. Put its config and hook flags
    // after the subcommand, where they configure the resumed TUI.
    let flags_at = if argv.get(1).is_some_and(|arg| arg == "resume") {
        2
    } else {
        1
    };
    argv.splice(
        flags_at..flags_at,
        [
            // Codex otherwise pauses at a terminal-only hook review prompt
            // before its first message. This flag also affects other hooks
            // enabled for this one Codex process; keep the observer command
            // fixed and scoped to this launch.
            "--dangerously-bypass-hook-trust".to_owned(),
            "-c".to_owned(),
            hook,
        ],
    );
    Ok(())
}

/// How long an `Elicitation` hook holds the terminal's form for the phone.
/// `LATCH_ELICITATION_WAIT_SECS=0` never waits.
const ELICITATION_WAIT_ENV: &str = "LATCH_ELICITATION_WAIT_SECS";
const ELICITATION_WAIT_DEFAULT_SECS: u64 = 120;
/// The hook's own timeout in `hooks.json`, a little past the wait.
const ELICITATION_HOOK_TIMEOUT_SECS: u64 = 135;
const MAX_ELICITATION_ANSWER_BYTES: u64 = 64 * 1024;

/// The id the phone answers an elicitation by. The hook and the connector
/// both compute it from the hook payload, so neither has to tell the other.
pub fn elicitation_request_id(object: &serde_json::Map<String, Value>) -> String {
    use std::hash::{Hash, Hasher};
    let text = |key: &str| object.get(key).and_then(Value::as_str).unwrap_or("");
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for part in [
        text("prompt_id"),
        text("mcp_server_name"),
        text("mode"),
        text("message"),
        text("elicitation_id"),
        text("url"),
        text("timestamp"),
    ] {
        part.hash(&mut hasher);
    }
    format!("elicitation:{:016x}", hasher.finish())
}

fn elicitation_answer_file(paths: &SessionPaths, id: &str) -> PathBuf {
    let safe: String = id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    paths
        .conversation_elicitation_answers()
        .join(format!("{safe}.json"))
}

/// Hands the phone's answer to the `Elicitation` hook waiting on `id`.
/// `action` is `accept`, `decline` or `cancel`; `content` accompanies accept.
pub fn queue_elicitation_answer(
    paths: &SessionPaths,
    id: &str,
    action: &str,
    content: Option<Value>,
) -> anyhow::Result<()> {
    let directory = paths.conversation_elicitation_answers();
    fs::create_dir_all(&directory)?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(DIR_MODE))?;
    let mut answer = serde_json::json!({ "action": action });
    if let Some(content) = content {
        answer["content"] = content;
    }
    let bytes = serde_json::to_vec(&answer)?;
    if bytes.len() as u64 > MAX_ELICITATION_ANSWER_BYTES {
        bail!("the form answer is too large");
    }
    write_private(PrivateWrite {
        path: &elicitation_answer_file(paths, id),
        contents: &bytes,
        mode: FILE_MODE,
    })
}

/// What the `Elicitation` hook prints for the phone's answer, or nothing.
fn read_elicitation_answer(path: &Path) -> Option<String> {
    let raw = fs::read(path).ok()?;
    // Removal is the hand-over, exactly as for bridge commands.
    fs::remove_file(path).ok()?;
    if raw.len() as u64 > MAX_ELICITATION_ANSWER_BYTES {
        return None;
    }
    let answer: Value = serde_json::from_slice(&raw).ok()?;
    let action = answer.get("action")?.as_str()?;
    if !matches!(action, "accept" | "decline" | "cancel") {
        return None;
    }
    let mut output = serde_json::json!({
        "hookEventName": "Elicitation",
        "action": action,
    });
    if action == "accept" {
        if let Some(content) = answer.get("content").filter(|c| c.is_object()) {
            output["content"] = content.clone();
        }
    }
    Some(serde_json::json!({ "hookSpecificOutput": output }).to_string())
}

/// Captures one bounded Claude hook payload in the hosted session's raw
/// sidecar. `observer_version` is the version baked into the invoking hook
/// command at plugin-generation time (see `ensure_claude_plugin`), not the
/// running binary's compiled `OBSERVER_VERSION` — it tells the connector
/// which hook set this specific Claude launch actually has.
pub fn capture_claude_hook(
    home: &LatchHome,
    reader: impl Read,
    observer_version: u32,
) -> anyhow::Result<Option<String>> {
    let raw = read_bounded_hook(reader)?;
    let mut record: Value =
        serde_json::from_slice(&raw).context("conversation hook payload is not JSON")?;
    let latch_id = std::env::var(crate::session::paths::SESSION_ID_ENV)
        .context("conversation hook did not inherit LATCH_SESSION_ID")?;
    let id = SessionId::parse(&latch_id)?;
    let event = record.get("hook_event_name").and_then(Value::as_str);
    let is_elicitation = event == Some("Elicitation");
    let is_interrupt = event == Some("Interrupt");
    if event == Some("UserPromptSubmit") {
        let Some(attachments) = prompt_attachments_record(&record) else {
            return Ok(None);
        };
        record = attachments;
    }
    if let Some(object) = record.as_object_mut() {
        bound_hook_fields(object);
        if is_interrupt {
            // The next prompt may be sent within the same second. Milliseconds
            // keep this stop from closing the turn that prompt opens.
            object.entry("timestamp").or_insert_with(|| {
                Value::String(crate::time::rfc3339(
                    (crate::util::unix_nanos() / 1_000_000) as u64,
                ))
            });
        }
    }
    let mut waiting_on = None;
    if is_elicitation {
        let object = record
            .as_object_mut()
            .context("conversation hook payload must be an object")?;
        object
            .entry("timestamp")
            .or_insert_with(|| Value::String(crate::time::now_rfc3339_secs()));
        let request = elicitation_request_id(object);
        object.insert(
            "latch_elicitation_id".to_owned(),
            Value::from(request.clone()),
        );
        waiting_on = Some(request);
    }
    capture_record(home, &id, record, "claude", Some(observer_version))?;
    let Some(request) = waiting_on else {
        return Ok(None);
    };
    let wait = std::env::var(ELICITATION_WAIT_ENV)
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(ELICITATION_WAIT_DEFAULT_SECS)
        .min(ELICITATION_HOOK_TIMEOUT_SECS - 5);
    let answer = elicitation_answer_file(&home.session(&id), &request);
    let _ = fs::remove_file(&answer);
    let started = std::time::Instant::now();
    while started.elapsed().as_secs() < wait {
        if let Some(output) = read_elicitation_answer(&answer) {
            return Ok(Some(output));
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
    }
    // Step aside: print nothing, so the terminal's own dialog opens. Never
    // accept on the person's behalf.
    capture_record(
        home,
        &id,
        serde_json::json!({
            "hook_event_name": "ElicitationTimeout",
            "latch_elicitation_id": request,
        }),
        "claude",
        Some(observer_version),
    )?;
    Ok(None)
}

/// What Latch keeps of a submitted prompt: which prompt it was and the kinds
/// of the files sent with it, or nothing when there were none. The hook also
/// runs for scheduled tasks, subagent reports and other sessions' messages, so
/// the prompt's words are never recorded here; nor are the files' paths.
fn prompt_attachments_record(record: &Value) -> Option<Value> {
    let files: Vec<Value> = record
        .get("attachments")?
        .as_array()?
        .iter()
        .filter(|file| file.is_object())
        .take(MAX_PROMPT_ATTACHMENTS)
        .map(|file| serde_json::json!({"type": file["type"], "media_type": file["media_type"]}))
        .collect();
    if files.is_empty() {
        return None;
    }
    let mut kept = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "attachments": files,
    });
    for key in ["session_id", "transcript_path", "prompt_id"] {
        if let Some(value) = record.get(key) {
            kept[key] = value.clone();
        }
    }
    Some(kept)
}

/// Cuts the free-text fields Latch only summarizes to `MAX_HOOK_FIELD_BYTES`,
/// on a character boundary, marking the cut.
fn bound_hook_fields(object: &mut serde_json::Map<String, Value>) {
    for key in BOUNDED_HOOK_FIELDS {
        let Some(Value::String(text)) = object.get_mut(key) else {
            continue;
        };
        if text.len() <= MAX_HOOK_FIELD_BYTES {
            continue;
        }
        text.truncate(crate::util::floor_char_boundary(text, MAX_HOOK_FIELD_BYTES));
        text.push('…');
    }
}

/// Captures a Codex hook/sidecar payload.  Integrations invoke this hidden
/// command when Codex reports a source binding or incremental transcript
/// record; the connector never searches a working directory for it.
pub fn capture_codex_hook(home: &LatchHome, reader: impl Read) -> anyhow::Result<()> {
    capture_hook(home, reader, "codex", None)
}

/// Captures a native Cursor hook in the session's private sidecar.
pub fn capture_cursor_hook(home: &LatchHome, reader: impl Read) -> anyhow::Result<()> {
    capture_hook(home, reader, "cursor", None)
}

/// Cursor loads native hooks from a private per-launch plugin. Never modify
/// the user's ~/.cursor/hooks.json or the workspace's Cursor configuration.
pub fn prepare_cursor_launch(
    home: &LatchHome,
    manifest: &mut LaunchManifest,
) -> anyhow::Result<()> {
    if crate::session::meta::launch_harness(&manifest.launch) != Some("cursor") {
        return Ok(());
    }
    let root = home.root().join("observers/latch-cursor-observer-v1");
    for directory in [
        root.clone(),
        root.join(".cursor-plugin"),
        root.join("hooks"),
    ] {
        fs::create_dir_all(&directory)?;
        fs::set_permissions(&directory, fs::Permissions::from_mode(DIR_MODE))?;
    }
    let executable = fs::canonicalize(std::env::current_exe()?)?;
    let command = format!("{} __cursor-conversation-hook", shell_quote(&executable));
    let hook = serde_json::json!({"command": command});
    let hooks = serde_json::to_vec_pretty(&serde_json::json!({
        "version": 1,
        "hooks": {
            "sessionStart": [hook.clone()],
            "beforeSubmitPrompt": [hook.clone()],
            "preToolUse": [hook.clone()],
            "postToolUse": [hook.clone()],
            "postToolUseFailure": [hook.clone()],
            "stop": [hook.clone()],
            "sessionEnd": [hook],
        }
    }))?;
    write_private(PrivateWrite {
        path: &root.join(".cursor-plugin/plugin.json"),
        contents: br#"{"name":"latch-cursor-observer","version":"1.0.0","description":"Observes this Latch session for conversation chat."}"#,
        mode: FILE_MODE,
    })?;
    write_private(PrivateWrite {
        path: &root.join("hooks/hooks.json"),
        contents: &hooks,
        mode: FILE_MODE,
    })?;
    if !manifest
        .launch
        .argv
        .windows(2)
        .any(|pair| pair[0] == "--plugin-dir" && Path::new(&pair[1]) == root)
    {
        manifest.launch.argv.splice(
            1..1,
            ["--plugin-dir".to_owned(), root.display().to_string()],
        );
    }
    Ok(())
}

/// Persists the optional source path supplied by the launching integration.
/// The environment value is private launch material and is deliberately not
/// copied into display metadata. Relative paths are rejected: a binding must
/// name the agent's exact source, not be interpreted against an arbitrary cwd.
pub fn record_launch_source_binding(
    paths: &SessionPaths,
    manifest: &LaunchManifest,
) -> anyhow::Result<()> {
    if crate::session::meta::launch_harness(&manifest.launch) != Some("codex") {
        return Ok(());
    }
    let Some(source) = manifest.launch.env.get(CODEX_SOURCE_ENV) else {
        return Ok(());
    };
    let source = PathBuf::from(source);
    if !source.is_absolute() {
        bail!("{CODEX_SOURCE_ENV} must be an absolute agent-supplied source path");
    }
    write_private(PrivateWrite {
        path: &paths.conversation_source_binding(),
        contents: &serde_json::to_vec(&serde_json::json!({
            "connector": "codex",
            "source": source,
        }))?,
        mode: FILE_MODE,
    })
}

fn capture_hook(
    home: &LatchHome,
    reader: impl Read,
    connector: &str,
    observer_version: Option<u32>,
) -> anyhow::Result<()> {
    let raw = read_bounded_hook(reader)?;
    let latch_id = std::env::var(crate::session::paths::SESSION_ID_ENV)
        .context("conversation hook did not inherit LATCH_SESSION_ID")?;
    let id = SessionId::parse(&latch_id)?;
    let record: Value =
        serde_json::from_slice(&raw).context("conversation hook payload is not JSON")?;
    capture_record(home, &id, record, connector, observer_version)
}

fn capture_record(
    home: &LatchHome,
    id: &SessionId,
    mut record: Value,
    connector: &str,
    observer_version: Option<u32>,
) -> anyhow::Result<()> {
    let object = record
        .as_object_mut()
        .context("conversation hook payload must be an object")?;
    object
        .entry("timestamp")
        .or_insert_with(|| Value::String(crate::time::now_rfc3339_secs()));
    object
        .entry("connector")
        .or_insert_with(|| Value::String(connector.to_owned()));
    if let Some(observer_version) = observer_version {
        object.insert(
            "latch_observer_version".to_owned(),
            Value::from(observer_version),
        );
    }
    let paths = home.session(id);
    if !paths.meta().is_file() {
        bail!("conversation hook belongs to unknown Latch session {id}");
    }
    if let Some(source) = binding_from_record(object) {
        let agent_session_id = native_id_from_record(object);
        if !crate::cli::create::saved_chat::observe(home, id, connector, agent_session_id, &source)?
        {
            return Ok(());
        }
        write_private(PrivateWrite {
            path: &paths.conversation_source_binding(),
            contents: &serde_json::to_vec(&serde_json::json!({
                "connector": connector,
                "source": source,
                "agentSessionId": agent_session_id,
            }))?,
            mode: FILE_MODE,
        })?;
    }
    let mut line = serde_json::to_vec(&record)?;
    line.push(b'\n');
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(FILE_MODE)
        .open(paths.conversation_source_hooks())
        .context("cannot append the conversation source sidecar")?;
    lock_exclusive(&file)?;
    file.write_all(&line)?;
    file.flush()?;
    Ok(())
}

pub(crate) fn native_id_from_record(object: &serde_json::Map<String, Value>) -> Option<&str> {
    object
        .get("session_id")
        .or_else(|| object.get("sessionId"))
        .or_else(|| object.get("conversation_id"))
        .and_then(Value::as_str)
}

pub(crate) fn binding_from_record(object: &serde_json::Map<String, Value>) -> Option<PathBuf> {
    [
        "transcript_path",
        "thread_path",
        "rollout_path",
        "source_path",
    ]
    .into_iter()
    .find_map(|key| object.get(key).and_then(Value::as_str))
    .map(PathBuf::from)
    .filter(|path| path.is_absolute())
}

/// Writes the observer plugin. The directories with and without the
/// `Interrupt` event are separate: rewriting one a running Claude has loaded
/// would make it reload its plugins.
fn ensure_claude_plugin(home: &LatchHome, interrupts: bool) -> anyhow::Result<PathBuf> {
    let variant = if interrupts { "" } else { "-no-interrupt" };
    let root = home
        .root()
        .join("observers")
        .join(format!("{CLAUDE_PLUGIN_NAME}-v{OBSERVER_VERSION}{variant}"));
    let metadata_dir = root.join(".claude-plugin");
    let hooks_dir = root.join("hooks");
    for directory in [&root, &metadata_dir, &hooks_dir] {
        fs::create_dir_all(directory)
            .with_context(|| format!("cannot create {}", directory.display()))?;
        ensure_mode(directory, DIR_MODE)?;
    }
    let executable =
        fs::canonicalize(std::env::current_exe().context("cannot locate the latch executable")?)?;
    // The version is baked into this specific plugin directory's command line
    // at generation time. It stays immutable even if the `latch` binary at
    // this path is later upgraded in place, so a hook fired by an
    // already-running Claude process still truthfully reports which hook set
    // (and thus which turn-boundary guarantees) that launch actually has.
    let command = format!(
        "{} __conversation-hook --observer-version {OBSERVER_VERSION}",
        shell_quote(&executable)
    );
    let plugin = serde_json::to_vec_pretty(&serde_json::json!({
        "name": CLAUDE_PLUGIN_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "description": "Captures raw Claude source bindings, permission requests, and turn completions for Latch."
    }))?;
    let hook =
        serde_json::json!({"matcher": ".*", "hooks": [{"type": "command", "command": command}]});
    // The elicitation hook blocks while the phone answers, so it carries its
    // own timeout, a little past the wait.
    let blocking = serde_json::json!({"matcher": ".*", "hooks": [{
        "type": "command",
        "command": command,
        "timeout": ELICITATION_HOOK_TIMEOUT_SECS,
    }]});
    // Claude holds a prompt until this event's hooks finish, unless they run in
    // the background. The record is for display only, so nothing waits for it.
    let background = serde_json::json!({"matcher": ".*", "hooks": [{
        "type": "command",
        "command": command,
        "async": true,
    }]});
    let mut hooks = serde_json::json!({
        "hooks": {
            "SessionStart": [hook.clone()],
            "UserPromptSubmit": [background],
            "PermissionRequest": [hook.clone()],
            "Notification": [hook.clone()],
            "Elicitation": [blocking],
            "ElicitationResult": [hook.clone()],
            "SubagentStart": [hook.clone()],
            "SubagentStop": [hook.clone()],
            "TaskCreated": [hook.clone()],
            "TaskCompleted": [hook.clone()],
            "PreCompact": [hook.clone()],
            "PostCompact": [hook.clone()],
            "StopFailure": [hook.clone()],
            "PostModelSwitch": [hook.clone()],
            "SessionEnd": [hook.clone()],
            "Stop": [hook.clone()],
        }
    });
    if interrupts {
        hooks["hooks"]["Interrupt"] = serde_json::json!([hook]);
    }
    let hooks = serde_json::to_vec_pretty(&hooks)?;
    write_private(PrivateWrite {
        path: &metadata_dir.join("plugin.json"),
        contents: &plugin,
        mode: FILE_MODE,
    })?;
    write_private(PrivateWrite {
        path: &hooks_dir.join("hooks.json"),
        contents: &hooks,
        mode: FILE_MODE,
    })?;
    Ok(root)
}

/// Writes the function-hooks plugin that lets the conversation connector hear
/// the engine's own turn boundaries and hand it commands without typing into
/// the terminal. Everything it does is additive to the observer plugin.
fn ensure_claude_bridge(home: &LatchHome) -> anyhow::Result<PathBuf> {
    let root = home.root().join("observers").join(format!(
        "{CLAUDE_BRIDGE_PLUGIN_NAME}-v{CLAUDE_BRIDGE_VERSION}"
    ));
    let metadata_dir = root.join(".claude-plugin");
    let hooks_dir = root.join("hooks");
    for directory in [&root, &metadata_dir, &hooks_dir] {
        fs::create_dir_all(directory)
            .with_context(|| format!("cannot create {}", directory.display()))?;
        ensure_mode(directory, DIR_MODE)?;
    }
    let executable =
        fs::canonicalize(std::env::current_exe().context("cannot locate the latch executable")?)?;
    let plugin = serde_json::to_vec_pretty(&serde_json::json!({
        "name": CLAUDE_BRIDGE_PLUGIN_NAME,
        // Not Latch's own version: a release must not rewrite the folder, as
        // Claude reloads the module then and forgets the messages it holds.
        "version": format!("{CLAUDE_BRIDGE_VERSION}.0.0"),
        "description": "Reports turn boundaries to Latch and carries out the messages its chat sends."
    }))?;
    let config = format!(
        "// Written by latch at launch. Do not edit.\nexport const LATCH_BIN: string = {}\nexport const BRIDGE_VERSION: number = {CLAUDE_BRIDGE_VERSION}\n",
        serde_json::to_string(&executable.display().to_string())?
    );
    for (path, contents) in [
        (metadata_dir.join("plugin.json"), plugin.as_slice()),
        (
            hooks_dir.join("hooks.json"),
            br#"{ "modules": ["./register.ts"] }"#.as_slice(),
        ),
        (hooks_dir.join("config.ts"), config.as_bytes()),
        (
            hooks_dir.join("register.ts"),
            CLAUDE_BRIDGE_MODULE.as_bytes(),
        ),
    ] {
        write_private(PrivateWrite {
            path: &path,
            contents,
            mode: FILE_MODE,
        })?;
    }
    Ok(root)
}

/// Sets `path`'s mode only if it differs. A chmod to the same mode still
/// updates the change time, and Claude reloads a plugin whose files changed:
/// every `latch create` would reload the bridge in every running session, which
/// drops the messages it holds and its record of the running turn.
fn ensure_mode(path: &Path, mode: u32) -> io::Result<()> {
    if fs::metadata(path)?.permissions().mode() & 0o7777 == mode {
        return Ok(());
    }
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
}

fn write_private(request: PrivateWrite<'_>) -> anyhow::Result<()> {
    if fs::read(request.path).ok().as_deref() == Some(request.contents) {
        ensure_mode(request.path, request.mode)?;
        return Ok(());
    }
    crate::fsio::write_private_atomic_with(
        request.path,
        request.contents,
        crate::fsio::WriteOptions {
            mode: request.mode,
            sync_dir: false,
        },
    )
    .with_context(|| format!("cannot write {}", request.path.display()))
}

fn read_bounded_hook(reader: impl Read) -> anyhow::Result<Vec<u8>> {
    let mut raw = Vec::new();
    reader
        .take((MAX_HOOK_BYTES + 1) as u64)
        .read_to_end(&mut raw)?;
    if raw.len() > MAX_HOOK_BYTES {
        bail!("Claude hook payload exceeds {MAX_HOOK_BYTES} bytes");
    }
    Ok(raw)
}

fn lock_exclusive(file: &fs::File) -> anyhow::Result<()> {
    crate::session::lifecycle::lock_blocking(file, libc::LOCK_EX)
        .context("cannot lock the Claude source sidecar")
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::session::manifest::{DisplayMetadata, LaunchSpec, TerminalSize};

    #[test]
    fn cursor_plugin_is_private_additive_and_idempotent() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let mut manifest = LaunchManifest::new(crate::session::manifest::LaunchRequest {
            argv: vec![
                "agent".into(),
                "--plugin-dir".into(),
                "/existing/plugin".into(),
            ],
            cwd: PathBuf::from("/tmp"),
            size: TerminalSize::new(80, 24),
        });
        prepare_cursor_launch(&home, &mut manifest).unwrap();
        let once = manifest.clone();
        prepare_cursor_launch(&home, &mut manifest).unwrap();
        assert_eq!(manifest, once);
        assert_eq!(
            &manifest.launch.argv[3..],
            &["--plugin-dir", "/existing/plugin"]
        );
        let root = PathBuf::from(&manifest.launch.argv[2]);
        assert!(root.starts_with(home.root()));
        let hooks: Value =
            serde_json::from_slice(&fs::read(root.join("hooks/hooks.json")).unwrap()).unwrap();
        for event in [
            "sessionStart",
            "beforeSubmitPrompt",
            "preToolUse",
            "postToolUse",
            "postToolUseFailure",
            "stop",
        ] {
            assert!(hooks["hooks"][event][0]["command"]
                .as_str()
                .unwrap()
                .contains("__cursor-conversation-hook"));
        }
        assert_eq!(
            fs::metadata(root.join("hooks/hooks.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            FILE_MODE
        );
    }

    #[test]
    fn codex_launch_binding_is_explicit_and_absolute() {
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path().join("session"));
        paths.ensure().unwrap();
        let mut env = BTreeMap::new();
        env.insert(
            CODEX_SOURCE_ENV.to_owned(),
            "/private/codex/session.jsonl".to_owned(),
        );
        let manifest = LaunchManifest {
            format_version: 1,
            launch: LaunchSpec {
                argv: vec!["codex".to_owned()],
                cwd: PathBuf::from("/private/workspace"),
                env,
                inherit_env: true,
                size: TerminalSize::new(80, 24),
                term: "xterm-256color".to_owned(),
                agent: None,
                login_shell: None,
            },
            display: DisplayMetadata::default(),
        };
        record_launch_source_binding(&paths, &manifest).unwrap();
        let binding: Value =
            serde_json::from_slice(&fs::read(paths.conversation_source_binding()).unwrap())
                .unwrap();
        assert_eq!(binding["connector"], "codex");
        assert_eq!(binding["source"], "/private/codex/session.jsonl");
    }

    #[test]
    fn codex_launch_installs_a_session_start_hook_on_the_agent_argv() {
        let mut manifest = LaunchManifest {
            format_version: 1,
            launch: LaunchSpec {
                argv: vec!["codex".to_owned()],
                cwd: PathBuf::from("/private/workspace"),
                env: BTreeMap::new(),
                inherit_env: true,
                size: TerminalSize::new(80, 24),
                term: "xterm-256color".to_owned(),
                agent: Some(crate::session::manifest::AgentKind::Codex),
                login_shell: None,
            },
            display: DisplayMetadata::default(),
        };
        prepare_codex_launch(&mut manifest).unwrap();
        assert_eq!(manifest.launch.argv[0], "codex");
        assert_eq!(manifest.launch.argv[1], "--dangerously-bypass-hook-trust");
        assert_eq!(manifest.launch.argv[2], "-c");
        assert!(manifest.launch.argv[3].contains("hooks.SessionStart="));
        assert!(manifest.launch.argv[3].contains("__codex-conversation-hook"));
    }

    /// A declared agent started through the owner's login shell still gets
    /// its observer on the agent argv, and the shell only ever receives that
    /// argv as positional parameters.
    #[test]
    fn a_declared_claude_launch_is_observed_through_its_login_shell() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let mut manifest = LaunchManifest {
            format_version: 1,
            launch: LaunchSpec {
                argv: vec!["claude".to_owned(), "--model".to_owned(), "opus".to_owned()],
                cwd: PathBuf::from("/private/workspace"),
                env: BTreeMap::new(),
                inherit_env: true,
                size: TerminalSize::new(80, 24),
                term: "xterm-256color".to_owned(),
                agent: Some(crate::session::manifest::AgentKind::Claude),
                login_shell: Some(crate::session::manifest::LoginShell {
                    path: PathBuf::from("/bin/zsh"),
                    prelude: Some("export TASK=1".to_owned()),
                }),
            },
            display: DisplayMetadata::default(),
        };
        let interrupts = claude_version(&manifest.launch)
            .is_some_and(|version| version >= INTERRUPT_HOOK_MIN_CLAUDE);
        prepare_claude_launch(&home, &mut manifest).unwrap();
        let plugin = ensure_claude_plugin(&home, interrupts).unwrap();
        let bridge = ensure_claude_bridge(&home).unwrap();
        manifest.launch.apply_login_shell();
        assert_eq!(
            manifest.launch.argv,
            vec![
                "/bin/zsh".to_owned(),
                "-ilc".to_owned(),
                "export TASK=1\nexec \"$@\"".to_owned(),
                "latch".to_owned(),
                "claude".to_owned(),
                "--plugin-dir".to_owned(),
                plugin.display().to_string(),
                "--plugin-dir".to_owned(),
                bridge.display().to_string(),
                "--model".to_owned(),
                "opus".to_owned(),
            ]
        );
        assert_eq!(manifest.launch.login_shell, None);
        assert_eq!(
            manifest.launch.agent, None,
            "the wrapped argv must still validate"
        );
        crate::session::manifest::write(Vec::new(), &manifest).unwrap();
    }

    #[test]
    fn long_free_text_hook_fields_are_cut_before_the_sidecar() {
        let long = "é".repeat(MAX_HOOK_FIELD_BYTES);
        let mut record = serde_json::json!({
            "hook_event_name": "SubagentStop",
            "agent_id": "a1",
            "last_assistant_message": long,
            "compact_summary": "short",
        });
        bound_hook_fields(record.as_object_mut().unwrap());
        let cut = record["last_assistant_message"].as_str().unwrap();
        assert!(cut.len() <= MAX_HOOK_FIELD_BYTES + '…'.len_utf8());
        assert!(cut.ends_with('…'));
        assert_eq!(record["compact_summary"], "short");
        assert_eq!(record["agent_id"], "a1");
    }

    #[test]
    fn preparing_the_claude_plugins_again_leaves_their_files_untouched() {
        use std::os::unix::fs::MetadataExt;
        fn changed(root: &Path, into: &mut BTreeMap<PathBuf, (i64, i64, u64)>) {
            let metadata = fs::metadata(root).unwrap();
            into.insert(
                root.to_owned(),
                (metadata.ctime(), metadata.ctime_nsec(), metadata.ino()),
            );
            if metadata.is_dir() {
                for entry in fs::read_dir(root).unwrap() {
                    changed(&entry.unwrap().path(), into);
                }
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let prepare = || {
            let mut seen = BTreeMap::new();
            changed(&ensure_claude_plugin(&home, true).unwrap(), &mut seen);
            changed(&ensure_claude_bridge(&home).unwrap(), &mut seen);
            seen
        };
        let first = prepare();
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(
            prepare(),
            first,
            "a running Claude reloads a plugin whose files changed, even only their change \
             time, and the bridge then forgets the messages it holds"
        );

        // A wrong mode is still corrected.
        let module = ensure_claude_bridge(&home)
            .unwrap()
            .join("hooks/register.ts");
        fs::set_permissions(&module, fs::Permissions::from_mode(0o644)).unwrap();
        ensure_claude_bridge(&home).unwrap();
        let mode = fs::metadata(&module).unwrap().permissions().mode();
        assert_eq!(mode & 0o7777, FILE_MODE);
    }

    #[test]
    fn claude_plugin_registers_a_versioned_stop_hook() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let plugin = ensure_claude_plugin(&home, true).unwrap();
        assert!(
            plugin
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .ends_with(&format!("-v{OBSERVER_VERSION}")),
            "the plugin directory name is stamped with the observer version so an \
             upgrade never rewrites hooks an already-running Claude process relies on"
        );
        let hooks: Value =
            serde_json::from_slice(&fs::read(plugin.join("hooks").join("hooks.json")).unwrap())
                .unwrap();
        for event in [
            "SessionStart",
            "PermissionRequest",
            "Notification",
            "Elicitation",
            "ElicitationResult",
            "SubagentStart",
            "SubagentStop",
            "TaskCreated",
            "TaskCompleted",
            "PreCompact",
            "PostCompact",
            "StopFailure",
            "PostModelSwitch",
            "SessionEnd",
            "Stop",
        ] {
            let command = hooks["hooks"][event][0]["hooks"][0]["command"]
                .as_str()
                .unwrap_or_else(|| panic!("{event} hook is registered"));
            assert!(
                command.contains(&format!("--observer-version {OBSERVER_VERSION}")),
                "{event} command does not bake in the observer version: {command}"
            );
        }
        const { assert!(OBSERVER_VERSION >= STOP_HOOK_MIN_OBSERVER_VERSION) };
    }

    #[test]
    fn an_elicitation_answer_is_handed_to_the_hook_once_and_never_as_a_default() {
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path().join("session"));
        paths.ensure().unwrap();
        let record = serde_json::json!({
            "prompt_id": "p", "mcp_server_name": "probe", "message": "m", "mode": "form",
        });
        let id = elicitation_request_id(record.as_object().unwrap());
        assert_eq!(id, elicitation_request_id(record.as_object().unwrap()));
        let file = elicitation_answer_file(&paths, &id);
        // Nothing queued: the hook prints nothing and the terminal's form opens.
        assert!(read_elicitation_answer(&file).is_none());
        queue_elicitation_answer(
            &paths,
            &id,
            "accept",
            Some(serde_json::json!({"name": "Latch phone"})),
        )
        .unwrap();
        let printed: Value =
            serde_json::from_str(&read_elicitation_answer(&file).unwrap()).unwrap();
        assert_eq!(
            printed["hookSpecificOutput"]["hookEventName"],
            "Elicitation"
        );
        assert_eq!(printed["hookSpecificOutput"]["action"], "accept");
        assert_eq!(
            printed["hookSpecificOutput"]["content"]["name"],
            "Latch phone"
        );
        assert!(
            read_elicitation_answer(&file).is_none(),
            "taken exactly once"
        );
        queue_elicitation_answer(&paths, &id, "decline", None).unwrap();
        let printed: Value =
            serde_json::from_str(&read_elicitation_answer(&file).unwrap()).unwrap();
        assert_eq!(printed["hookSpecificOutput"]["action"], "decline");
        assert!(printed["hookSpecificOutput"].get("content").is_none());
    }

    #[test]
    fn codex_launch_binding_rejects_relative_paths() {
        let temp = tempfile::tempdir().unwrap();
        let paths = SessionPaths::new(temp.path().join("session"));
        paths.ensure().unwrap();
        let manifest = LaunchManifest {
            format_version: 1,
            launch: LaunchSpec {
                argv: vec!["codex".to_owned()],
                cwd: PathBuf::from("/private/workspace"),
                env: [(CODEX_SOURCE_ENV.to_owned(), "session.jsonl".to_owned())]
                    .into_iter()
                    .collect(),
                inherit_env: true,
                size: TerminalSize::new(80, 24),
                term: "xterm-256color".to_owned(),
                agent: None,
                login_shell: None,
            },
            display: DisplayMetadata::default(),
        };
        assert!(record_launch_source_binding(&paths, &manifest).is_err());
    }

    /// Claude 2.1.334 and older do not know `Interrupt`, and 2.1.331 opens a
    /// dialog at start over an event it does not know. Such a launch, and one
    /// whose version cannot be told, never names the event.
    #[test]
    fn only_a_claude_that_knows_interrupt_is_given_its_hook() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path().join("home"));
        for (answer, registers) in [
            ("echo '2.1.331 (Claude Code)'", false),
            ("echo '2.1.334 (Claude Code)'", false),
            ("echo '2.1.335 (Claude Code)'", true),
            ("echo '2.2.0-beta.1 (Claude Code)'", true),
            ("echo 'who knows'", false),
            ("exit 1", false),
        ] {
            let program = temp.path().join("claude");
            fs::write(&program, format!("#!/bin/sh\n{answer}\n")).unwrap();
            fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
            let mut manifest = LaunchManifest::new(crate::session::manifest::LaunchRequest {
                argv: vec![program.display().to_string()],
                cwd: temp.path().to_owned(),
                size: TerminalSize::new(80, 24),
            });
            prepare_claude_launch(&home, &mut manifest).unwrap();
            let plugin = PathBuf::from(&manifest.launch.argv[2]);
            let hooks: Value =
                serde_json::from_slice(&fs::read(plugin.join("hooks/hooks.json")).unwrap())
                    .unwrap();
            assert_eq!(
                hooks["hooks"].get("Interrupt").is_some(),
                registers,
                "{answer}"
            );
            // Claude waits for a prompt's hooks unless they are asynchronous.
            assert_eq!(
                hooks["hooks"]["UserPromptSubmit"][0]["hooks"][0]["async"],
                true
            );
        }
    }

    /// Also run for wake alerts, scheduled tasks and other sessions' messages,
    /// the prompt hook keeps no words and no paths, and nothing at all for a
    /// prompt without files.
    #[test]
    fn a_prompt_record_keeps_only_the_kinds_of_its_files() {
        let alert = serde_json::json!({
            "hook_event_name": "UserPromptSubmit", "prompt_id": "p1",
            "prompt": "Overlord inbox alert: 1 message",
        });
        assert_eq!(prompt_attachments_record(&alert), None);
        let mut with_files = alert;
        with_files["attachments"] = serde_json::json!([]);
        assert_eq!(prompt_attachments_record(&with_files), None);
        with_files["attachments"] = serde_json::json!([
            {"type": "image", "media_type": "image/png", "file_path": "/Users/someone/shot.png"},
        ]);
        assert_eq!(
            prompt_attachments_record(&with_files).unwrap(),
            serde_json::json!({
                "hook_event_name": "UserPromptSubmit", "prompt_id": "p1",
                "attachments": [{"type": "image", "media_type": "image/png"}],
            })
        );
    }

    #[test]
    fn a_claude_launch_loads_the_observer_and_the_bridge_once() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let mut manifest = LaunchManifest::new(crate::session::manifest::LaunchRequest {
            argv: vec!["claude".into(), "--model".into(), "opus".into()],
            cwd: PathBuf::from("/tmp"),
            size: TerminalSize::new(80, 24),
        });
        prepare_claude_launch(&home, &mut manifest).unwrap();
        let once = manifest.clone();
        prepare_claude_launch(&home, &mut manifest).unwrap();
        assert_eq!(manifest, once);

        let argv = &manifest.launch.argv;
        assert_eq!(argv[1], "--plugin-dir");
        assert_eq!(argv[3], "--plugin-dir");
        assert_eq!(&argv[5..], &["--model", "opus"]);
        assert!(argv[2].contains(&format!("{CLAUDE_PLUGIN_NAME}-v{OBSERVER_VERSION}")));
        let bridge = PathBuf::from(&argv[4]);
        assert!(bridge.ends_with(format!(
            "observers/{CLAUDE_BRIDGE_PLUGIN_NAME}-v{CLAUDE_BRIDGE_VERSION}"
        )));

        let hooks: Value =
            serde_json::from_slice(&fs::read(bridge.join("hooks/hooks.json")).unwrap()).unwrap();
        assert_eq!(hooks["modules"][0], "./register.ts");
        assert_eq!(
            fs::read_to_string(bridge.join("hooks/register.ts")).unwrap(),
            CLAUDE_BRIDGE_MODULE
        );
        let config = fs::read_to_string(bridge.join("hooks/config.ts")).unwrap();
        let executable = fs::canonicalize(std::env::current_exe().unwrap()).unwrap();
        assert!(config.contains(&serde_json::to_string(&executable.display().to_string()).unwrap()));
        assert!(config.contains(&format!("BRIDGE_VERSION: number = {CLAUDE_BRIDGE_VERSION}")));
    }

    fn bridged_session(home: &LatchHome) -> SessionId {
        let id = SessionId::generate();
        let paths = home.session(&id);
        paths.ensure().unwrap();
        fs::write(paths.meta(), b"{}").unwrap();
        id
    }

    #[test]
    fn bridge_records_join_the_hook_sidecar_under_one_event_name() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let id = bridged_session(&home);

        let answer: Value = serde_json::from_str(
            &serve_claude_bridge_for(&home, &id, "hello", br#"{"bridge_version":1}"#.as_slice())
                .unwrap(),
        )
        .unwrap();
        let inbox = home.session(&id).conversation_bridge_inbox();
        assert_eq!(answer["inbox"], inbox.display().to_string());
        assert!(inbox.is_dir());
        serve_claude_bridge_for(
            &home,
            &id,
            "event",
            br#"{"bridge_event":"turn.start","turn_id":"t1"}"#.as_slice(),
        )
        .unwrap();

        let sidecar = fs::read_to_string(home.session(&id).conversation_source_hooks()).unwrap();
        let records: Vec<Value> = sidecar
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0]["bridge_event"], "hello");
        assert_eq!(records[1]["bridge_event"], "turn.start");
        for record in &records {
            assert_eq!(record["hook_event_name"], CLAUDE_BRIDGE_EVENT);
            assert_eq!(record["connector"], "claude");
        }
        assert!(serve_claude_bridge_for(&home, &id, "reticulate", b"{}".as_slice()).is_err());
    }

    #[test]
    fn a_queued_bridge_command_is_handed_over_exactly_once_in_order() {
        let temp = tempfile::tempdir().unwrap();
        let home = LatchHome::new(temp.path());
        let id = bridged_session(&home);
        let paths = home.session(&id);

        let text = |text: &str| {
            let mut payload = serde_json::Map::new();
            payload.insert("text".to_owned(), Value::from(text));
            payload
        };
        let first =
            queue_claude_bridge_command(&paths, "one", "submit_prompt", text("first")).unwrap();
        queue_claude_bridge_command(&paths, "two", "submit_prompt", text("second")).unwrap();
        assert_eq!(
            fs::metadata(&first).unwrap().permissions().mode() & 0o777,
            FILE_MODE
        );

        let taken: Value = serde_json::from_str(
            &serve_claude_bridge_for(&home, &id, "take", b"".as_slice()).unwrap(),
        )
        .unwrap();
        assert_eq!(
            taken,
            serde_json::json!([
                { "id": "one", "kind": "submit_prompt", "text": "first" },
                { "id": "two", "kind": "submit_prompt", "text": "second" },
            ])
        );
        assert!(!first.exists());
        assert_eq!(
            serve_claude_bridge_for(&home, &id, "take", b"".as_slice()).unwrap(),
            "[]"
        );
    }
}
