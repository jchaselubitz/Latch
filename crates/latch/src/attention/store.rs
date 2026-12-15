//! The durable attention store under `~/.latch/attention/`.
//!
//! - `state.json`: open incidents, resolved history, occurrence counters,
//!   preferences and destinations, written atomically (temporary file,
//!   fsync, rename, fsync of the directory).
//! - `events.jsonl`: the journal, one contract event per line with a
//!   monotonic sequence and the store epoch in its cursor.
//! - `outbox/<destinationId>.json`: the cursor each destination has been
//!   sent up to.
//!
//! `state.json` is the commit point. A change is written there first, with
//! the events it produced listed as `pending`; the events are then appended
//! to the journal. Opening the store appends any pending event the journal
//! lacks, so a crash between the two writes loses nothing and duplicates
//! nothing.
//!
//! Nothing here holds screen text, a path, a command or a URL: incidents and
//! events are contract records of codes and ids, and blocker keys are kept
//! only as digests. Everything attention writes stays inside this directory.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::clock::{parse_rfc3339, rfc3339};
use super::config::{Bounds, DEFAULT_STALL_AFTER_SECONDS};
use super::contract::{
    AttentionCursor, AttentionDestination, AttentionDestinationState, AttentionEvent,
    AttentionEventType, AttentionIncident, AttentionPreferences, AttentionStallPreference,
    ATTENTION_EVENT_SCHEMA, ATTENTION_PREFERENCES_SCHEMA, ATTENTION_SCHEMA_VERSION,
};
use crate::session::paths::{LatchHome, DIR_MODE, FILE_MODE};

/// `state.json`.
pub const STATE_FILE: &str = "state.json";
/// `events.jsonl`.
pub const JOURNAL_FILE: &str = "events.jsonl";
/// `outbox/`.
pub const OUTBOX_DIR: &str = "outbox";
const STATE_FORMAT: u32 = 1;

/// `~/.latch/attention`.
pub fn attention_dir(home: &LatchHome) -> PathBuf {
    home.root().join("attention")
}

/// Engine bookkeeping for one open incident. Never part of a contract
/// record; holds digests, never keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IncidentMeta {
    /// Digest of `(session, category, blockerKey)`.
    pub identity: String,
    /// Digests of the structured request ids merged into the incident.
    #[serde(default)]
    pub structured: Vec<String>,
    /// When the blocker was first seen, Unix ms.
    pub first_seen_ms: u64,
    /// Whether the incident has become alertable (at most once).
    #[serde(default)]
    pub alerted: bool,
    /// The session ended while the incident stayed open (`agent_stopped`).
    #[serde(default)]
    pub session_ended: bool,
}

/// An open incident with its bookkeeping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct OpenIncident {
    pub incident: AttentionIncident,
    pub meta: IncidentMeta,
}

/// Everything in `state.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StoreState {
    pub format: u32,
    pub store_epoch: String,
    /// The sequence the next event gets.
    pub next_seq: u64,
    /// Every event at or below this sequence may have been removed; a
    /// cursor before it can no longer be served.
    pub removed_through: u64,
    pub appends_since_prune: u64,
    pub last_prune_ms: u64,
    /// Incidents not opened because `max_open` were open.
    pub refused_open: u64,
    pub open: Vec<OpenIncident>,
    /// Resolved incidents, newest resolution first.
    pub history: Vec<AttentionIncident>,
    /// `"<session>.<identity digest>"` → how many incidents with that
    /// identity resolved.
    pub occurrences: BTreeMap<String, u64>,
    pub preferences: AttentionPreferences,
    pub destinations: Vec<AttentionDestination>,
    /// Events of the last change, until the journal holds them.
    #[serde(default)]
    pub pending: Vec<AttentionEvent>,
}

/// The preferences a new store starts with: nothing muted, the stall
/// advisory off.
pub fn default_preferences() -> AttentionPreferences {
    AttentionPreferences {
        schema: ATTENTION_PREFERENCES_SCHEMA.to_owned(),
        protocol_version: u64::from(ATTENTION_SCHEMA_VERSION),
        completion_alerts_enabled: Some(true),
        muted_categories: Vec::new(),
        muted_sessions: Vec::new(),
        stall: AttentionStallPreference {
            enabled: false,
            after_seconds: DEFAULT_STALL_AFTER_SECONDS,
        },
        explicit_watches: Vec::new(),
    }
}

impl StoreState {
    fn fresh(epoch: String, next_seq: u64) -> Self {
        Self {
            format: STATE_FORMAT,
            store_epoch: epoch,
            next_seq: next_seq.max(1),
            removed_through: next_seq.saturating_sub(1),
            appends_since_prune: 0,
            last_prune_ms: 0,
            refused_open: 0,
            open: Vec::new(),
            history: Vec::new(),
            occurrences: BTreeMap::new(),
            preferences: default_preferences(),
            destinations: Vec::new(),
            pending: Vec::new(),
        }
    }
}

/// What opening the store had to repair.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadReport {
    /// `state.json` was missing or unreadable: incidents were lost and a
    /// new epoch started.
    pub state_reset: bool,
    /// The journal ended in a torn line, which was dropped.
    pub journal_truncated: bool,
    /// The journal was lost or corrupt: a new epoch started.
    pub epoch_changed: bool,
    /// Pending events appended to the journal after a crash.
    pub replayed: usize,
}

/// What one pruning pass removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Resolved incidents removed from history.
    pub history_removed: usize,
    /// Journal events removed.
    pub journal_removed: usize,
}

/// One change waiting to become a journal event.
#[derive(Debug, Clone)]
pub(crate) struct Draft {
    pub event_type: AttentionEventType,
    pub incident: AttentionIncident,
    pub occurred_ms: u64,
}

pub(crate) struct Store {
    dir: PathBuf,
    pub state: StoreState,
    /// Journal events in sequence order, with their sequence.
    journal: Vec<(u64, AttentionEvent)>,
    /// Destination id → sequence sent through, for this epoch.
    outbox: BTreeMap<String, u64>,
    bounds: Bounds,
}

/// The open incidents in the store at `dir`, read from `state.json` without
/// opening, repairing or locking the store: for readers outside the owner,
/// such as the phone-push forwarder rechecking an alert before it sends.
/// No store means nothing is open. A state file that cannot be read or
/// parsed is an error, so a caller can tell "resolved" from "unknown".
pub fn read_open_incidents(dir: &Path) -> io::Result<Vec<AttentionIncident>> {
    Ok(read_persisted_state(dir)?
        .map(|state| state.open.into_iter().map(|open| open.incident).collect())
        .unwrap_or_default())
}

/// Whether to send completion pushes according to the host's on-disk settings.
pub(crate) fn completion_alerts_enabled(dir: &Path) -> bool {
    read_persisted_state(dir)
        .ok()
        .flatten()
        .and_then(|state| state.preferences.completion_alerts_enabled)
        .unwrap_or(true)
}

fn read_persisted_state(dir: &Path) -> io::Result<Option<StoreState>> {
    let bytes = match fs::read(dir.join(STATE_FILE)) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let state = serde_json::from_slice::<StoreState>(&bytes)
        .ok()
        .filter(|state| state.format == STATE_FORMAT)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unreadable state"))?;
    Ok(Some(state))
}

/// Parses `<epoch>:<seq>`.
pub fn parse_cursor(cursor: &str) -> Option<(&str, u64)> {
    let (epoch, seq) = cursor.rsplit_once(':')?;
    let valid_epoch = !epoch.is_empty()
        && epoch.len() <= 64
        && epoch
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
    let valid_seq = !seq.is_empty() && seq.len() <= 20 && seq.bytes().all(|b| b.is_ascii_digit());
    (valid_epoch && valid_seq).then(|| Some((epoch, seq.parse().ok()?)))?
}

fn cursor(epoch: &str, seq: u64) -> AttentionCursor {
    format!("{epoch}:{seq}")
}

/// A fresh random store epoch: 16 lowercase hex characters.
pub(crate) fn new_epoch() -> String {
    let mut bytes = [0u8; 8];
    let random = File::open("/dev/urandom").and_then(|mut file| file.read_exact(&mut bytes));
    if random.is_err() {
        use sha2::Digest;
        let mut digest = sha2::Sha256::new();
        digest.update(crate::util::unix_nanos().to_le_bytes());
        digest.update(std::process::id().to_le_bytes());
        bytes.copy_from_slice(&digest.finalize()[..8]);
    }
    crate::hex::encode(&bytes)
}

fn io_error(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

/// Writes `bytes` to `path` atomically: a temporary file in the same
/// directory, fsync, rename, fsync of the directory.
pub(crate) fn write_atomic(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temporary = dir.join(format!(".{name}.tmp"));
    {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(FILE_MODE)
            .open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
    }
    fs::set_permissions(&temporary, fs::Permissions::from_mode(FILE_MODE))?;
    fs::rename(&temporary, dir.join(name))?;
    File::open(dir)?.sync_all()
}

fn event_line(event: &AttentionEvent) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(event).map_err(|error| io_error(error.to_string()))?;
    line.push(b'\n');
    Ok(line)
}

pub(crate) fn valid_destination_id(id: &str) -> bool {
    id.strip_prefix("dst_").is_some_and(|rest| {
        !rest.is_empty()
            && rest.len() <= 64
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    })
}

/// How the journal file read.
enum JournalRead {
    Missing,
    Read {
        events: Vec<(u64, AttentionEvent)>,
        torn: bool,
    },
    Corrupt,
}

fn read_journal(path: &Path, epoch: &str) -> io::Result<JournalRead> {
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(JournalRead::Missing),
        Err(error) => return Err(error),
    };
    let mut lines: Vec<&[u8]> = bytes.split(|byte| *byte == b'\n').collect();
    // `split` yields a final empty piece after a trailing newline; anything
    // else there is a line whose write never finished.
    let tail = lines.pop().unwrap_or_default();
    let mut torn = !tail.is_empty();
    let mut events: Vec<(u64, AttentionEvent)> = Vec::with_capacity(lines.len());
    let count = lines.len();
    for (index, line) in lines.into_iter().enumerate() {
        let parsed = serde_json::from_slice::<AttentionEvent>(line)
            .ok()
            .and_then(|event| {
                let (event_epoch, seq) = parse_cursor(&event.cursor)?;
                (event_epoch == epoch && event.schema == ATTENTION_EVENT_SCHEMA)
                    .then_some((seq, event))
            });
        match parsed {
            Some((seq, event)) if events.last().is_none_or(|(last, _)| *last < seq) => {
                events.push((seq, event));
            }
            // A final line that does not parse is a torn write too.
            None if index + 1 == count && !torn => torn = true,
            _ => return Ok(JournalRead::Corrupt),
        }
    }
    Ok(JournalRead::Read { events, torn })
}

impl Store {
    /// Opens or creates the store in `dir` (mode 0700), repairing what a
    /// crash or corruption left behind.
    pub fn open(dir: &Path, bounds: Bounds) -> io::Result<(Self, LoadReport)> {
        fs::create_dir_all(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(DIR_MODE))?;
        // A temporary file is a write that never reached its rename: the
        // file it would have replaced is still whole.
        for name in [STATE_FILE, JOURNAL_FILE] {
            let _ = fs::remove_file(dir.join(format!(".{name}.tmp")));
        }
        let mut report = LoadReport::default();
        let loaded = fs::read(dir.join(STATE_FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<StoreState>(&bytes).ok())
            .filter(|state| state.format == STATE_FORMAT);
        let journal_path = dir.join(JOURNAL_FILE);
        let mut state = match loaded {
            Some(state) => state,
            None => {
                // Incidents are gone; a journal of the old epoch would
                // describe them, so it goes too and readers resync.
                report.state_reset = dir.join(STATE_FILE).exists() || journal_path.exists();
                let last = match fs::read(&journal_path) {
                    Ok(bytes) => last_seq_anywhere(&bytes),
                    Err(_) => 0,
                };
                StoreState::fresh(new_epoch(), last + 1)
            }
        };
        let mut journal = Vec::new();
        let mut rewrite = report.state_reset;
        match read_journal(&journal_path, &state.store_epoch)? {
            JournalRead::Read { events, torn } if !report.state_reset => {
                journal = events;
                if torn {
                    report.journal_truncated = true;
                    rewrite = true;
                }
            }
            JournalRead::Missing if state.next_seq <= state.removed_through + 1 => {}
            JournalRead::Read { .. } | JournalRead::Missing | JournalRead::Corrupt => {
                if !report.state_reset {
                    report.epoch_changed = true;
                    state.store_epoch = new_epoch();
                    state.pending.clear();
                }
                state.removed_through = state.next_seq.saturating_sub(1);
                rewrite = true;
            }
        }
        if let Some((last, _)) = journal.last() {
            state.next_seq = state.next_seq.max(last + 1);
        }
        let mut store = Self {
            dir: dir.to_owned(),
            state,
            journal,
            outbox: BTreeMap::new(),
            bounds,
        };
        if rewrite {
            store.rewrite_journal()?;
        }
        let last = store.journal.last().map_or(0, |(seq, _)| *seq);
        let pending = std::mem::take(&mut store.state.pending);
        let missing: Vec<_> = pending
            .into_iter()
            .filter_map(|event| {
                let (epoch, seq) = parse_cursor(&event.cursor)?;
                (epoch == store.state.store_epoch && seq > last).then_some((seq, event))
            })
            .collect();
        if !missing.is_empty() {
            report.replayed = missing.len();
            store.append(&missing)?;
            store.state.next_seq = store.state.next_seq.max(store.last_seq() + 1);
        }
        store.load_outbox();
        store.save()?;
        Ok((store, report))
    }

    /// The store directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn epoch(&self) -> &str {
        &self.state.store_epoch
    }

    /// The last sequence issued (0 when none).
    pub fn last_seq(&self) -> u64 {
        self.state
            .next_seq
            .saturating_sub(1)
            .max(self.journal.last().map(|(seq, _)| *seq).unwrap_or_default())
    }

    /// The cursor of the newest event.
    pub fn as_of(&self) -> AttentionCursor {
        cursor(&self.state.store_epoch, self.last_seq())
    }

    pub fn journal_len(&self) -> usize {
        self.journal.len()
    }

    /// Writes `state.json`.
    pub fn save(&mut self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.state).map_err(|error| io_error(error.to_string()))?;
        write_atomic(&self.dir, STATE_FILE, &bytes)
    }

    fn append(&mut self, events: &[(u64, AttentionEvent)]) -> io::Result<()> {
        let mut bytes = Vec::new();
        for (_, event) in events {
            bytes.extend(event_line(event)?);
        }
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(FILE_MODE)
            .open(self.dir.join(JOURNAL_FILE))?;
        file.write_all(&bytes)?;
        file.sync_data()?;
        self.journal.extend(events.iter().cloned());
        Ok(())
    }

    fn rewrite_journal(&mut self) -> io::Result<()> {
        let mut bytes = Vec::new();
        for (_, event) in &self.journal {
            bytes.extend(event_line(event)?);
        }
        write_atomic(&self.dir, JOURNAL_FILE, &bytes)
    }

    /// Turns drafts into journal events: assigns sequences, commits
    /// `state.json` with them pending, then appends them.
    pub fn commit(&mut self, drafts: Vec<Draft>, now_ms: u64) -> io::Result<Vec<AttentionEvent>> {
        let epoch = self.state.store_epoch.clone();
        let mut events = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let seq = self.state.next_seq;
            self.state.next_seq += 1;
            let incident = draft.incident;
            events.push((
                seq,
                AttentionEvent {
                    schema: ATTENTION_EVENT_SCHEMA.to_owned(),
                    event_id: format!("evt_{seq}_{epoch}"),
                    event_type: draft.event_type,
                    incident_id: incident.incident_id,
                    session_ref: incident.session_ref,
                    revision: incident.revision,
                    occurred_at: rfc3339(draft.occurred_ms),
                    emitted_at: rfc3339(now_ms),
                    category: incident.category,
                    urgency: incident.urgency,
                    human_action: incident.human_action,
                    summary: incident.summary_code,
                    cursor: cursor(&epoch, seq),
                    synthetic: incident.synthetic,
                },
            ));
        }
        self.state.pending = events.iter().map(|(_, event)| event.clone()).collect();
        self.state.appends_since_prune += events.len() as u64;
        self.save()?;
        self.append(&events)?;
        Ok(events.into_iter().map(|(_, event)| event).collect())
    }

    /// Events after `seq`, at most `limit`.
    pub fn events_after(&self, seq: u64, limit: usize) -> Vec<AttentionEvent> {
        let start = self
            .journal
            .partition_point(|(event_seq, _)| *event_seq <= seq);
        self.journal[start..]
            .iter()
            .take(limit)
            .map(|(_, event)| event.clone())
            .collect()
    }

    /// Whether a pruning pass is due on the append count.
    pub fn prune_due_on_appends(&self) -> bool {
        self.state.appends_since_prune >= self.bounds.prune_every_appends
    }

    /// Whether the hourly pass is due.
    pub fn prune_due_on_time(&self, now_ms: u64) -> bool {
        now_ms.saturating_sub(self.state.last_prune_ms)
            >= self.bounds.prune_interval.as_millis() as u64
    }

    /// The lowest sequence an active destination has been sent through:
    /// events after it are kept past the age bound.
    fn undelivered_after(&self) -> Option<u64> {
        self.state
            .destinations
            .iter()
            .filter(|destination| {
                matches!(
                    destination.state,
                    AttentionDestinationState::Active | AttentionDestinationState::Failing
                )
            })
            .filter_map(|destination| self.outbox.get(&destination.destination_id).copied())
            .min()
    }

    /// Enforces the count and age bounds of history and journal. Never
    /// renumbers; rewrites the journal atomically when it changed.
    pub fn prune(&mut self, now_ms: u64) -> io::Result<PruneReport> {
        let mut report = PruneReport::default();
        let history_cut = now_ms.saturating_sub(self.bounds.history_age.as_millis() as u64);
        let before = self.state.history.len();
        self.state.history.retain(|incident| {
            incident
                .resolved_at
                .as_deref()
                .and_then(parse_rfc3339)
                .is_some_and(|resolved| resolved >= history_cut)
        });
        self.state.history.truncate(self.bounds.max_history);
        report.history_removed = before - self.state.history.len();

        let journal_cut = now_ms.saturating_sub(self.bounds.journal_age.as_millis() as u64);
        let keep_after = self.undelivered_after();
        let before = self.journal.len();
        let mut removed_through = self.state.removed_through;
        self.journal.retain(|(seq, event)| {
            let old = parse_rfc3339(&event.emitted_at).is_none_or(|at| at < journal_cut);
            let undelivered = keep_after.is_some_and(|after| *seq > after);
            let drop = old && !undelivered;
            if drop {
                removed_through = removed_through.max(*seq);
            }
            !drop
        });
        if self.journal.len() > self.bounds.max_journal {
            let excess = self.journal.len() - self.bounds.max_journal;
            for (seq, _) in self.journal.drain(..excess) {
                removed_through = removed_through.max(seq);
            }
        }
        // Anything older than a removed event is unservable too.
        self.journal.retain(|(seq, _)| *seq > removed_through);
        report.journal_removed = before - self.journal.len();
        self.state.removed_through = removed_through;
        if report.journal_removed > 0 {
            self.rewrite_journal()?;
        }
        self.prune_occurrences();
        self.state.appends_since_prune = 0;
        self.state.last_prune_ms = now_ms;
        self.save()?;
        Ok(report)
    }

    /// Occurrence counters only matter while an incident of that session is
    /// still held somewhere.
    fn prune_occurrences(&mut self) {
        let mut sessions: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for open in &self.state.open {
            sessions.insert(&open.incident.session_ref);
        }
        for incident in &self.state.history {
            sessions.insert(&incident.session_ref);
        }
        let keep: std::collections::HashSet<String> =
            sessions.into_iter().map(str::to_owned).collect();
        self.state.occurrences.retain(|key, _| {
            key.split_once('.')
                .is_some_and(|(session, _)| keep.contains(session))
        });
    }

    /// Removes resolved incidents and their events; keeps open incidents and
    /// their events. A cursor before a removed event gets a gap answer.
    pub fn clear_history(&mut self) -> io::Result<()> {
        self.state.history.clear();
        let open: std::collections::HashSet<String> = self
            .state
            .open
            .iter()
            .map(|open| open.incident.incident_id.clone())
            .collect();
        let mut removed_through = self.state.removed_through;
        self.journal.retain(|(seq, event)| {
            let keep = open.contains(&event.incident_id);
            if !keep {
                removed_through = removed_through.max(*seq);
            }
            keep
        });
        self.state.removed_through = removed_through;
        self.state.pending.clear();
        self.rewrite_journal()?;
        self.prune_occurrences();
        self.save()
    }

    /// Removes every incident, the journal, outboxes and destination
    /// cursors, and starts a new store epoch. Preferences and destination
    /// records stay. Returns the incidents that were open.
    pub fn clear_all(&mut self) -> io::Result<Vec<OpenIncident>> {
        let open = std::mem::take(&mut self.state.open);
        self.state.history.clear();
        self.state.pending.clear();
        self.journal.clear();
        self.state.store_epoch = new_epoch();
        self.state.removed_through = self.state.next_seq.saturating_sub(1);
        self.outbox.clear();
        let outbox = self.dir.join(OUTBOX_DIR);
        if outbox.exists() {
            fs::remove_dir_all(&outbox)?;
        }
        self.rewrite_journal()?;
        self.save()?;
        Ok(open)
    }

    fn outbox_path(&self, destination: &str) -> PathBuf {
        self.dir
            .join(OUTBOX_DIR)
            .join(format!("{destination}.json"))
    }

    fn load_outbox(&mut self) {
        self.outbox.clear();
        let Ok(entries) = fs::read_dir(self.dir.join(OUTBOX_DIR)) else {
            return;
        };
        for entry in entries.flatten() {
            let Ok(bytes) = fs::read(entry.path()) else {
                continue;
            };
            let Ok(record) = serde_json::from_slice::<OutboxRecord>(&bytes) else {
                continue;
            };
            if !valid_destination_id(&record.destination_id) {
                continue;
            }
            if let Some((epoch, seq)) = parse_cursor(&record.cursor) {
                if epoch == self.state.store_epoch {
                    self.outbox.insert(record.destination_id, seq);
                }
            }
        }
    }

    /// The cursor `destination` has been sent through, in this epoch.
    pub fn outbox_cursor(&self, destination: &str) -> Option<AttentionCursor> {
        self.outbox
            .get(destination)
            .map(|seq| cursor(&self.state.store_epoch, *seq))
    }

    /// Records that `destination` has been sent through `seq`.
    pub fn set_outbox(&mut self, destination: &str, seq: u64) -> io::Result<()> {
        if !valid_destination_id(destination) {
            return Err(io_error("invalid destination id"));
        }
        let dir = self.dir.join(OUTBOX_DIR);
        fs::create_dir_all(&dir)?;
        fs::set_permissions(&dir, fs::Permissions::from_mode(DIR_MODE))?;
        let record = OutboxRecord {
            destination_id: destination.to_owned(),
            cursor: cursor(&self.state.store_epoch, seq),
        };
        let bytes = serde_json::to_vec(&record).map_err(|error| io_error(error.to_string()))?;
        write_atomic(&dir, &format!("{destination}.json"), &bytes)?;
        self.outbox.insert(destination.to_owned(), seq);
        Ok(())
    }

    /// Deletes `destination`'s outbox.
    pub fn remove_outbox(&mut self, destination: &str) -> io::Result<()> {
        self.outbox.remove(destination);
        if !valid_destination_id(destination) {
            return Ok(());
        }
        match fs::remove_file(self.outbox_path(destination)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// `outbox/<destinationId>.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutboxRecord {
    destination_id: String,
    cursor: AttentionCursor,
}

/// The highest sequence any parsable line names, whatever its epoch, so a
/// reset never reuses a sequence.
fn last_seq_anywhere(bytes: &[u8]) -> u64 {
    bytes
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<AttentionEvent>(line).ok())
        .filter_map(|event| parse_cursor(&event.cursor).map(|(_, seq)| seq))
        .max()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursors_parse_strictly() {
        assert_eq!(parse_cursor("ab_c-1:42"), Some(("ab_c-1", 42)));
        assert_eq!(parse_cursor("ab:"), None);
        assert_eq!(parse_cursor(":4"), None);
        assert_eq!(parse_cursor("a/b:4"), None);
        assert_eq!(parse_cursor("ab:4x"), None);
    }

    #[test]
    fn destination_ids_follow_the_contract() {
        assert!(valid_destination_id("dst_phone_1"));
        assert!(!valid_destination_id("dst_"));
        assert!(!valid_destination_id("dst_../x"));
        assert!(!valid_destination_id("phone"));
    }
}
