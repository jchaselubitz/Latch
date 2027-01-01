use std::fs::{self, Metadata};
use std::io;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};

use super::{files, Report};
use crate::session::{lifecycle, paths::SessionId};

pub(super) struct Entry {
    pub path: PathBuf,
    pub metadata: Metadata,
    pub parent: Metadata,
    pub remove: bool,
}

pub(super) struct Inventory {
    pub entries: Vec<Entry>,
    pub root: Option<Metadata>,
}

impl Inventory {
    pub fn load(root: &Path, keep_data: bool, report: &mut Report) -> Result<Self> {
        let parent = files::directory(root.parent().context("Latch home must have a parent")?)?;
        let root_meta = files::metadata(root)?;
        let mut inventory = Self {
            entries: Vec::new(),
            root: root_meta.clone(),
        };
        if let Some(meta) = root_meta {
            if !meta.is_dir()
                || !files::owned(&meta, true)
                || meta.dev() != parent.metadata()?.dev()
            {
                bail!("Latch home must be a private, owned, ordinary directory");
            }
            if [".git", ".latch-attachments", ".codex", ".claude"]
                .iter()
                .any(|name| fs::symlink_metadata(root.join(name)).is_ok())
            {
                bail!("the selected Latch home appears to contain a repository or agent home");
            }
            let sessions = files::metadata(&root.join("sessions"))?;
            let remote = root.join("remote-access");
            let has_identity = files::metadata(&remote)?.is_some_and(|meta| {
                meta.is_dir()
                    && files::owned(&meta, true)
                    && files::metadata(&remote.join("identity.json")).is_ok_and(|entry| {
                        entry.is_some_and(|meta| meta.is_file() && files::owned(&meta, false))
                    })
            });
            if sessions.is_none()
                && !has_identity
                && fs::read_dir(root)?.next().transpose()?.is_some()
                && !report.previously_inventoried
            {
                bail!("the selected directory has no Latch session or identity structure");
            }
            if let Some(sessions) = sessions {
                if !sessions.is_dir() || !files::owned(&sessions, true) {
                    bail!("the sessions directory is ambiguous");
                }
            }
            inventory.walk(root, root, &meta, keep_data, report)?;
            inventory.entries.push(Entry {
                path: root.to_owned(),
                metadata: meta,
                parent: parent.metadata()?,
                remove: !keep_data,
            });
        }
        Ok(inventory)
    }

    fn walk(
        &mut self,
        root: &Path,
        path: &Path,
        parent: &Metadata,
        keep_data: bool,
        report: &mut Report,
    ) -> Result<()> {
        if !files::same(parent, &files::directory(path)?.metadata()?) {
            bail!("directory changed during inventory");
        }
        let mut children = fs::read_dir(path)?.collect::<io::Result<Vec<_>>>()?;
        children.sort_by_key(|entry| entry.file_name());
        for child in children {
            let path = child.path();
            let relative = path.strip_prefix(root)?;
            let components = relative
                .iter()
                .map(|name| name.to_str())
                .collect::<Option<Vec<_>>>();
            let kind = components.as_deref().and_then(classify);
            let Some(kind) = kind else {
                report.local_path(
                    "state.unknown",
                    "retained",
                    "Outside the Latch state allowlist.",
                    &path,
                );
                continue;
            };
            let metadata = fs::symlink_metadata(&path)?;
            let file_type = metadata.file_type();
            let type_ok = match kind {
                Kind::Directory => file_type.is_dir(),
                Kind::File | Kind::Secret | Kind::Runtime => file_type.is_file(),
                Kind::Socket => file_type.is_socket(),
                Kind::Pipe => file_type.is_fifo(),
            };
            if !type_ok
                || !files::owned(&metadata, false)
                || metadata.dev() != parent.dev()
                || matches!(kind, Kind::Directory | Kind::Secret) && !files::owned(&metadata, true)
            {
                report.local_path(
                    "state.ownership",
                    "failed",
                    "Unexpected type, owner, permissions, hard link or volume. Entry preserved.",
                    &path,
                );
                continue;
            }
            if kind == Kind::Directory {
                self.walk(root, &path, &metadata, keep_data, report)?;
            }
            self.entries.push(Entry {
                path,
                metadata,
                parent: parent.clone(),
                remove: !keep_data
                    || matches!(
                        kind,
                        Kind::Secret | Kind::Runtime | Kind::Socket | Kind::Pipe
                    ),
            });
        }
        Ok(())
    }

    pub fn file(&self, path: &Path) -> Option<&Metadata> {
        self.entries
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| &entry.metadata)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Directory,
    File,
    Secret,
    Runtime,
    Socket,
    Pipe,
}

fn simple(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 150
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

fn suffixed(value: &str, suffix: &str) -> bool {
    value.strip_suffix(suffix).is_some_and(simple)
}

fn session(id: &str) -> bool {
    SessionId::parse(id).is_ok()
}

fn classify(path: &[&str]) -> Option<Kind> {
    use Kind::*;
    Some(match path {
        ["sessions"
        | "conversations"
        | "watchdog"
        | "observers"
        | "attention"
        | "remote-access"
        | "saved-chats"
        | "local-create-receipts"
        | "remote-shell-receipts"
        | "git"] => Directory,
        ["config.toml" | "commit-message-settings.json"] => File,
        ["serve.token"] => Secret,
        [name]
            if [
                "create.lock",
                crate::session::paths::GATEWAY_LOCK,
                lifecycle::OWNER_LEASE,
                lifecycle::REMOVAL_REQUEST,
            ]
            .contains(name) =>
        {
            Runtime
        }
        ["sessions" | "conversations", id] if session(id) => Directory,
        ["sessions", id, "meta.json"
        | "kernel.json"
        | "exit.json"
        | "launch-timings.jsonl"
        | "viewer-open.json"
        | "viewer-open.log"
        | "conversation-source-hooks.jsonl"
        | "conversation-source-binding.json"
        | "codex-activity.jsonl"
        | "codex-queue-owner"]
            if session(id) =>
        {
            File
        }
        ["sessions", id, name]
            if session(id) && (random_temp(name, "meta.json") || legacy_meta_temp(name)) =>
        {
            File
        }
        ["sessions", id, "launch.pipe"] if session(id) => Pipe,
        ["sessions", id, "codex.sock"] if session(id) => Socket,
        ["sessions", id, "conversation-bridge-inbox" | "conversation-elicitation-answers"]
            if session(id) =>
        {
            Directory
        }
        ["sessions", id, "conversation-bridge-inbox" | "conversation-elicitation-answers", name]
            if session(id) && (suffixed(name, ".json") || spool_temp(name)) =>
        {
            File
        }
        ["conversations", id, "compact.json" | "transitions.jsonl"] if session(id) => File,
        ["conversations", id, name]
            if session(id)
                && (random_temp(name, "compact.json")
                    || random_temp(name, "transitions.jsonl")) =>
        {
            File
        }
        ["watchdog", "headless.pid" | "headless.spawned"] => Runtime,
        ["watchdog", "headless.log"] => File,
        ["watchdog", "owner.sock"] => Socket,
        ["saved-chats", "records" | "operations" | "observations"] => Directory,
        ["saved-chats", "records" | "operations" | "observations", name]
        | ["local-create-receipts" | "remote-shell-receipts", name]
            if suffixed(name, ".json") =>
        {
            File
        }
        ["git", "recent-repositories.json"] => File,
        ["observers", plugin] if observer(plugin) => Directory,
        ["observers", plugin, ".cursor-plugin" | ".claude-plugin" | "hooks"]
            if observer(plugin) =>
        {
            Directory
        }
        ["observers", plugin, ".cursor-plugin" | ".claude-plugin", "plugin.json"]
        | ["observers", plugin, "hooks", "hooks.json" | "config.ts" | "register.ts"]
            if observer(plugin) =>
        {
            File
        }
        ["remote-access", "identity.json" | "devices.json" | "settings.json" | "shared-roots.json"
        | "audit.jsonl"] => File,
        ["remote-access", "identity.key"
        | "host-credentials.json"
        | "attention-forwarder.credential"
        | ".attention-forwarder.credential.tmp"] => Secret,
        ["remote-access", name]
            if name
                .strip_prefix(".attention-forwarder.credential.")
                .is_some_and(|name| suffixed(name, ".tmp"))
                || random_temp(name, "identity.key")
                || random_temp(name, "host-credentials.json")
                || random_temp(name, "identity.json") =>
        {
            Secret
        }
        ["remote-access", name]
            if name
                .strip_prefix("retired-identity-")
                .is_some_and(|name| suffixed(name, ".json")) =>
        {
            File
        }
        ["remote-access", "shared-roots.lock"] => Runtime,
        ["remote-access", "runtime"] | ["remote-access", "runtime", "attention"] => Directory,
        ["remote-access", "runtime", "remote-link-gateway.token"] => Secret,
        ["remote-access", "runtime", name] if random_temp(name, "remote-link-gateway.token") => {
            Secret
        }
        ["remote-access", "runtime", "remote-link-gateway-owner.lock"
        | "remote-link-gateway-ready.json"
        | "attention-forwarder.lock"
        | "attention-forwarder.json"
        | ".attention-forwarder.json.tmp"
        | "attention-forwarder-status.json"
        | ".attention-forwarder-status.json.tmp"
        | "attention-watches.json"] => Runtime,
        ["remote-access", "runtime", name]
            if random_temp(name, "attention-forwarder.json")
                || random_temp(name, "attention-forwarder-status.json") =>
        {
            Runtime
        }
        ["remote-access", "runtime", "attention", name]
            if suffixed(name, ".json")
                || name
                    .strip_prefix('.')
                    .and_then(|name| name.strip_suffix(".tmp"))
                    .is_some_and(|name| suffixed(name, ".json"))
                || spool_temp(name) =>
        {
            Runtime
        }
        ["attention", "state.json" | "events.jsonl" | "preferences.json" | ".state.json.tmp"] => {
            File
        }
        ["attention", name] if random_temp(name, "state.json") => File,
        ["attention", "outbox" | "delivery" | "mcp"] => Directory,
        ["attention", "outbox", name] if suffixed(name, ".json") => File,
        ["attention", "delivery", name]
            if [".webhook.json", ".mcp-events.json"]
                .iter()
                .any(|suffix| suffixed(name, suffix)) =>
        {
            Secret
        }
        ["attention", "delivery", name]
            if [".progress.json", ".test.json"]
                .iter()
                .any(|suffix| suffixed(name, suffix)) =>
        {
            File
        }
        ["attention", "mcp", name]
            if suffixed(name, ".sha256")
                || name
                    .strip_prefix('.')
                    .is_some_and(|name| suffixed(name, ".tmp"))
                || digest_temp(name) =>
        {
            Secret
        }
        _ => return None,
    })
}

fn observer(name: &str) -> bool {
    [
        "latch-conversation-observer-v",
        "latch-conversation-bridge-v",
        "latch-cursor-observer-v",
    ]
    .iter()
    .any(|prefix| name.starts_with(prefix) && simple(name))
}

/// A temporary file of an atomic write of `filename` (see `crate::fsio`).
fn random_temp(name: &str, filename: &str) -> bool {
    crate::fsio::is_temp_for(name, filename)
}

/// `.<simple>.<16 hex>.tmp`, with `<simple>` ending in `suffix`.
fn suffixed_random_temp(name: &str, suffix: &str) -> bool {
    name.strip_prefix('.')
        .and_then(|rest| rest.strip_suffix(".tmp"))
        .and_then(|rest| rest.rsplit_once('.'))
        .is_some_and(|(filename, _)| {
            suffixed(filename, suffix) && crate::fsio::is_temp_for(name, filename)
        })
}

/// `.meta.json.tmp-<pid>`, the fixed-per-process name metadata writes used
/// before they went through [`crate::fsio`].
fn legacy_meta_temp(name: &str) -> bool {
    name.strip_prefix(".meta.json.tmp-")
        .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|c| c.is_ascii_digit()))
}

fn spool_temp(name: &str) -> bool {
    suffixed_random_temp(name, ".json")
}

fn digest_temp(name: &str) -> bool {
    suffixed_random_temp(name, ".sha256")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_name(target: &str) -> String {
        let dir = tempfile::tempdir().unwrap();
        let path = crate::fsio::write_private_temp(&dir.path().join(target), b"", 0o600).unwrap();
        path.file_name().unwrap().to_str().unwrap().to_owned()
    }

    #[test]
    fn atomic_write_temporaries_are_classified_like_their_targets() {
        let cases: [(&[&str], &str, Kind); 11] = [
            (&["sessions", "ses_a1"], "meta.json", Kind::File),
            (
                &["sessions", "ses_a1", "conversation-bridge-inbox"],
                "00000000000000000000000000000001-42.json",
                Kind::File,
            ),
            (&["conversations", "ses_a1"], "compact.json", Kind::File),
            (
                &["conversations", "ses_a1"],
                "transitions.jsonl",
                Kind::File,
            ),
            (&["attention"], "state.json", Kind::File),
            (&["attention", "mcp"], "dst_a.sha256", Kind::Secret),
            (&["remote-access"], "identity.json", Kind::Secret),
            (
                &["remote-access", "runtime"],
                "attention-forwarder.json",
                Kind::Runtime,
            ),
            (
                &["remote-access", "runtime"],
                "attention-forwarder-status.json",
                Kind::Runtime,
            ),
            (
                &["remote-access", "runtime", "attention"],
                "evt_1.json",
                Kind::Runtime,
            ),
            (
                &["remote-access", "runtime", "attention"],
                "watches.json",
                Kind::Runtime,
            ),
        ];
        for (dir, target, kind) in cases {
            let name = temp_name(target);
            let path: Vec<&str> = dir.iter().copied().chain([name.as_str()]).collect();
            assert_eq!(classify(&path), Some(kind), "{path:?}");
        }
        assert_eq!(
            classify(&["sessions", "ses_a1", ".meta.json.tmp-123"]),
            Some(Kind::File)
        );
        assert_eq!(classify(&["sessions", "ses_a1", ".meta.json.tmp-"]), None);
        assert_eq!(
            classify(&["attention", "mcp", ".dst_a.sha256.0123.tmp"]),
            None,
            "a short nonce is not an atomic-write temporary"
        );
    }
}
