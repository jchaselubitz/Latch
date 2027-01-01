//! Bounded, Latch-owned persistence for ConversationHub.
//!
//! The cache is never an authority: a bad cache is discarded and the connector
//! is asked to rebuild from its agent-owned source.
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::session::lifecycle::{PidLock, PidLockError};
use crate::session::paths::{FILE_MODE, GATEWAY_LOCK};

use super::{CheckpointDelta, ConversationSnapshot, StampedMutation, MAX_CONVERSATION_BATCH_BYTES};

pub const MAX_JOURNAL_BYTES: u64 = 2 * 1024 * 1024;
pub const MAX_JOURNAL_RECORDS: usize = 10_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CacheBatch {
    pub mutations: Vec<StampedMutation>,
    /// Source offsets and active-branch changes observed with these mutations.
    /// Keeping them in the same JSONL record makes a torn final write harmless.
    #[serde(default)]
    pub checkpoint_delta: Option<CheckpointDelta>,
    pub operation_records: Vec<serde_json::Value>,
}

/// A restored cache: the compact base, its operation ledger, and the
/// append-only batches recorded after it.
pub type RestoredCache = (
    ConversationSnapshot,
    Vec<serde_json::Value>,
    Vec<u8>,
    Vec<CacheBatch>,
);

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CompactCache {
    snapshot: ConversationSnapshot,
    operations: Vec<serde_json::Value>,
    #[serde(default)]
    connector_checkpoint: Vec<u8>,
    journal_generation: String,
    /// Absent in a cache written before wake alerts had their own role.
    #[serde(default)]
    wake_alerts_labelled: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct JournalHeader {
    journal_generation: String,
}

/// Exclusive ownership of the Conversation Hub cache under one root.
pub struct GatewayLock {
    _lock: PidLock,
}
impl GatewayLock {
    pub fn acquire(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let path = root.join(GATEWAY_LOCK);
        // An advisory kernel lock survives neither process exit nor a crash.
        // A create-new sentinel would leave the gateway permanently wedged
        // after SIGKILL, precisely when restart recovery is most important.
        match PidLock::acquire(&path) {
            Ok(lock) => Ok(Self { _lock: lock }),
            Err(PidLockError::Held) => bail!(
                "another latch serve process already owns the Conversation Hub cache at {}",
                path.display()
            ),
            Err(PidLockError::Open(error) | PidLockError::Write(error)) => Err(error.into()),
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConversationCache {
    dir: PathBuf,
    journal_generation: Arc<Mutex<Option<String>>>,
}
impl ConversationCache {
    pub fn new(root: impl Into<PathBuf>, session: &str) -> Self {
        Self {
            dir: root.into().join("conversations").join(session),
            journal_generation: Arc::new(Mutex::new(None)),
        }
    }
    fn compact_path(&self) -> PathBuf {
        self.dir.join("compact.json")
    }
    fn journal_path(&self) -> PathBuf {
        self.dir.join("transitions.jsonl")
    }
    pub fn load(&self) -> Result<Option<RestoredCache>> {
        let path = self.compact_path();
        if !path.exists() {
            return Ok(None);
        }
        let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        if bytes.len() > MAX_JOURNAL_BYTES as usize {
            bail!("conversation compact cache exceeds bound");
        }
        let mut cached: CompactCache =
            serde_json::from_slice(&bytes).context("invalid conversation compact cache")?;
        *self
            .journal_generation
            .lock()
            .map_err(|_| anyhow::anyhow!("conversation cache generation lock poisoned"))? =
            Some(cached.journal_generation.clone());
        let mut journal = self.load_journal(&cached.journal_generation)?;
        if !cached.wake_alerts_labelled {
            super::wake::label_cached(
                &mut cached.snapshot,
                &mut journal
                    .iter_mut()
                    .flat_map(|batch| &mut batch.mutations)
                    .map(|stamped| &mut stamped.mutation),
            );
        }
        Ok(Some((
            cached.snapshot,
            cached.operations,
            cached.connector_checkpoint,
            journal,
        )))
    }
    pub fn append(&self, batch: &CacheBatch) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let payload = serde_json::to_vec(batch)?;
        if payload.len() > MAX_CONVERSATION_BATCH_BYTES {
            bail!("conversation transition batch exceeds bound");
        }
        let generation = self
            .journal_generation
            .lock()
            .map_err(|_| anyhow::anyhow!("conversation cache generation lock poisoned"))?
            .clone()
            .context("conversation cache has no compact base")?;
        let path = self.journal_path();
        let needs_header = !path.exists() || fs::metadata(&path)?.len() == 0;
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        if needs_header {
            serde_json::to_writer(
                &mut file,
                &JournalHeader {
                    journal_generation: generation,
                },
            )?;
            file.write_all(b"\n")?;
        }
        file.write_all(&payload)?;
        file.write_all(b"\n")?;
        file.sync_data()?;
        Ok(())
    }
    pub fn compact(
        &self,
        snapshot: &ConversationSnapshot,
        operations: &[serde_json::Value],
        connector_checkpoint: &[u8],
    ) -> Result<()> {
        crate::fsio::ensure_private_dir(&self.dir)?;
        let journal_generation = fresh_generation();
        let payload = serde_json::to_vec(&CompactCache {
            snapshot: snapshot.clone(),
            operations: operations.to_vec(),
            connector_checkpoint: connector_checkpoint.to_vec(),
            journal_generation: journal_generation.clone(),
            wake_alerts_labelled: true,
        })?;
        if payload.len() > MAX_JOURNAL_BYTES as usize {
            bail!("conversation compact cache exceeds bound");
        }
        let mut header = serde_json::to_vec(&JournalHeader {
            journal_generation: journal_generation.clone(),
        })?;
        header.push(b'\n');
        let compact_temp =
            crate::fsio::write_private_temp(&self.compact_path(), &payload, FILE_MODE)?;
        let journal_temp =
            match crate::fsio::write_private_temp(&self.journal_path(), &header, FILE_MODE) {
                Ok(temp) => temp,
                Err(error) => {
                    let _ = fs::remove_file(&compact_temp);
                    return Err(error.into());
                }
            };

        // Publish the compact base first. If the process dies before the
        // journal rename, load sees the old journal generation and ignores it;
        // it can never replay pre-compaction operations onto the new snapshot.
        let published = fs::rename(&compact_temp, self.compact_path())
            .inspect_err(|_| {
                let _ = fs::remove_file(&compact_temp);
            })
            .and_then(|()| fs::rename(&journal_temp, self.journal_path()));
        if let Err(error) = published {
            let _ = fs::remove_file(&journal_temp);
            return Err(error.into());
        }
        let _ = crate::fsio::sync_dir(&self.dir);
        *self
            .journal_generation
            .lock()
            .map_err(|_| anyhow::anyhow!("conversation cache generation lock poisoned"))? =
            Some(journal_generation);
        Ok(())
    }
    pub fn journal_is_bounded(&self) -> Result<bool> {
        let path = self.journal_path();
        if !path.exists() {
            return Ok(true);
        }
        if fs::metadata(&path)?.len() > MAX_JOURNAL_BYTES {
            return Ok(false);
        }
        Ok(fs::read(path)?
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            <= MAX_JOURNAL_RECORDS + 1)
    }
    pub fn discard(&self) -> Result<()> {
        if self.dir.exists() {
            fs::remove_dir_all(&self.dir)?;
        }
        *self
            .journal_generation
            .lock()
            .map_err(|_| anyhow::anyhow!("conversation cache generation lock poisoned"))? = None;
        Ok(())
    }

    fn load_journal(&self, expected_generation: &str) -> Result<Vec<CacheBatch>> {
        let path = self.journal_path();
        if !path.exists() {
            return Ok(Vec::new());
        }
        let bytes = fs::read(&path)?;
        if bytes.len() > MAX_JOURNAL_BYTES as usize {
            bail!("conversation transition journal exceeds bound");
        }
        let complete = bytes.ends_with(b"\n");
        let mut lines = bytes.split(|byte| *byte == b'\n');
        let header: JournalHeader = serde_json::from_slice(
            lines
                .next()
                .filter(|line| !line.is_empty())
                .context("conversation transition journal has no header")?,
        )
        .context("invalid conversation transition journal header")?;
        if header.journal_generation != expected_generation {
            // The compact rename won a crash race with journal replacement.
            // The compact snapshot already contains those old transitions.
            return Ok(Vec::new());
        }
        let remaining: Vec<_> = lines.collect();
        let mut batches = Vec::new();
        for (index, line) in remaining.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            if index + 1 == remaining.len() && !complete {
                // Only an interrupted final record is disposable. Corruption
                // in the middle must rebuild and rotate operationEpoch.
                break;
            }
            if batches.len() >= MAX_JOURNAL_RECORDS {
                bail!("conversation transition journal exceeds record bound");
            }
            batches.push(
                serde_json::from_slice(line)
                    .context("invalid conversation transition journal record")?,
            );
        }
        Ok(batches)
    }
}

fn fresh_generation() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    format!(
        "{:x}-{:x}-{:x}",
        std::process::id(),
        crate::util::unix_nanos(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_number_array_runtime_delta_loads_and_reencodes_compactly() {
        let temp = tempfile::tempdir().unwrap();
        let cache = ConversationCache::new(temp.path(), "ses_legacy");
        let projection = super::super::Projection::new(
            super::super::OperationEpoch::new("epoch"),
            super::super::ConversationState::starting(None),
        );
        cache.compact(&projection.snapshot(0), &[], &[]).unwrap();
        let mut journal = fs::read_to_string(cache.journal_path()).unwrap();
        journal.push_str(r#"{"mutations":[],"checkpoint_delta":{"source_offsets":[],"active_branch_delta":[],"connector_state":[0,1,127,128,255]},"operation_records":[]}"#);
        journal.push('\n');
        fs::write(cache.journal_path(), journal).unwrap();

        let (_, _, _, batches) = cache.load().unwrap().unwrap();
        let delta = batches[0].checkpoint_delta.as_ref().unwrap();
        assert_eq!(
            delta.connector_state.as_deref(),
            Some([0, 1, 127, 128, 255].as_slice())
        );
        let compact = serde_json::to_value(delta).unwrap();
        assert!(compact["connector_state"].is_string());
        assert_eq!(
            serde_json::from_value::<CheckpointDelta>(compact).unwrap(),
            *delta
        );

        for value in [serde_json::json!(null), serde_json::json!([])] {
            let decoded: CheckpointDelta = serde_json::from_value(serde_json::json!({
                "source_offsets": [], "active_branch_delta": [], "connector_state": value
            }))
            .unwrap();
            assert_eq!(
                decoded.connector_state,
                if value.is_null() { None } else { Some(vec![]) }
            );
        }
        assert!(serde_json::from_value::<CheckpointDelta>(serde_json::json!({
            "source_offsets": [], "active_branch_delta": [], "connector_state": "invalid base64!"
        })).is_err());
    }

    #[test]
    fn compaction_publishes_private_files_without_temporaries() {
        use std::os::unix::fs::PermissionsExt;

        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let temp = tempfile::tempdir().unwrap();
        let cache = ConversationCache::new(temp.path(), "ses_private");
        let projection = super::super::Projection::new(
            super::super::OperationEpoch::new("epoch"),
            super::super::ConversationState::starting(None),
        );
        cache.compact(&projection.snapshot(0), &[], &[]).unwrap();
        cache.compact(&projection.snapshot(0), &[], &[]).unwrap();
        assert_eq!(mode(&cache.dir), 0o700);
        assert_eq!(mode(&cache.compact_path()), 0o600);
        assert_eq!(mode(&cache.journal_path()), 0o600);
        let mut names: Vec<_> = fs::read_dir(&cache.dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        assert_eq!(names, ["compact.json", "transitions.jsonl"]);
        assert!(cache.load().unwrap().is_some());
    }

    #[test]
    fn gateway_lock_is_exclusive_and_recoverable_after_drop() {
        let temp = tempfile::tempdir().unwrap();
        let first = GatewayLock::acquire(temp.path()).unwrap();
        assert!(GatewayLock::acquire(temp.path()).is_err());
        drop(first);
        GatewayLock::acquire(temp.path()).unwrap();
    }
}
