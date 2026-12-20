//! Bounded, append-only reads of the two authoritative sources: the hook
//! sidecar and the agent's transcript. Each keeps its own offset; a record
//! is consumed only once its line is complete.
use super::*;
use crate::observer::codex::transcript as codex;
use std::io::{BufRead, BufReader};

/// Shared by both sources so hooks cannot spend the transcript's budget twice.
pub(super) struct SourceBudget {
    records: usize,
    bytes: usize,
    pub(super) consumed_records: usize,
    pub(super) has_more: bool,
}

impl SourceBudget {
    pub(super) fn new(budget: &PollBudget) -> Self {
        Self {
            records: budget.max_records,
            bytes: budget.max_bytes,
            consumed_records: 0,
            has_more: false,
        }
    }

    pub(super) fn take(&mut self, bytes: usize) -> bool {
        if self.records == 0 || (self.consumed_records > 0 && bytes > self.bytes) {
            return false;
        }
        // One large source line may normalize to a small item. Let it through
        // alone; poll validates the encoded output and rewinds if it cannot fit.
        self.records -= 1;
        self.bytes = self.bytes.saturating_sub(bytes);
        self.consumed_records += 1;
        true
    }

    pub(super) fn note_read(
        &mut self,
        consumed: usize,
        complete: usize,
        read: usize,
        available: u64,
    ) {
        // A newline already in the read is authoritative. At the read cap,
        // known bytes beyond the window also warrant another bounded scan
        // if this read advanced. A short unterminated tail waits for activity.
        self.has_more |= consumed < complete
            || (consumed > 0 && read == MAX_READ_BYTES && (read as u64) < available);
    }
}

impl JsonlConnector {
    /// Reads complete hook records after `hook_offset`. Hooks carry the
    /// authoritative SessionStart binding and out-of-band permissions.
    pub(super) fn read_hook_sidecar(
        &mut self,
        budget: &mut SourceBudget,
        mutations: &mut Vec<ConnectorMutation>,
        delta: &mut CheckpointDelta,
    ) -> Result<()> {
        let hooks = self.home.session(&self.session).conversation_source_hooks();
        let hook_length = fs::metadata(&hooks).map(|meta| meta.len()).unwrap_or(0);
        if hook_length < self.hook_offset {
            self.hook_offset = 0;
        }
        if hook_length > self.hook_offset {
            let file = File::open(&hooks)
                .with_context(|| format!("open Claude hook sidecar {}", hooks.display()))?;
            let bytes = read_bounded(file, self.hook_offset)?;
            #[cfg(test)]
            {
                self.last_read_bytes += bytes.len();
            }
            let complete = complete_lines_len(&bytes);
            let mut consumed = 0usize;
            for line in bytes[..complete].split_inclusive(|byte| *byte == b'\n') {
                if !budget.take(line.len()) {
                    break;
                }
                consumed += line.len();
                if line.len() > MAX_RECORD_BYTES {
                    self.malformed_records += 1;
                    continue;
                }
                match serde_json::from_slice::<Value>(line) {
                    Ok(value) => {
                        mutations.extend(self.record(value, self.hook_offset + consumed as u64))
                    }
                    Err(_) => self.malformed_records += 1,
                }
            }
            budget.note_read(
                consumed,
                complete,
                bytes.len(),
                hook_length - self.hook_offset,
            );
            self.hook_offset += consumed as u64;
            delta
                .source_offsets
                .push(crate::conversation::SourceOffset {
                    source: hooks.display().to_string(),
                    offset: self.hook_offset,
                });
        }
        Ok(())
    }

    /// Reads complete transcript records after `offset`, rebuilding first
    /// when the bound file was replaced or truncated.
    pub(super) fn read_transcript(
        &mut self,
        source: PathBuf,
        budget: &mut SourceBudget,
        mutations: &mut Vec<ConnectorMutation>,
        delta: &mut CheckpointDelta,
    ) -> Result<()> {
        let metadata = fs::metadata(&source).ok();
        let identity = metadata.as_ref().map(SourceIdentity::of);
        if self.source_identity.is_some() && identity.is_some() && self.source_identity != identity
        {
            self.offset = 0;
            self.forget_chain();
            self.pending_request = None;
            self.queued_requests.clear();
            self.displaced_requests.clear();
            self.screen_dismissed_requests.clear();
            self.tools.clear();
            self.tool_summaries.clear();
            self.tool_running = false;
            self.turn_open = false;
            self.codex_turn_id = None;
            self.turn_outcome = None;
            self.activity.forget_source();
            mutations.push(ConnectorMutation::Rebuild {
                reason: "authoritative source file was replaced".to_owned(),
            });
        }
        self.source_identity = identity;
        let length = metadata.map(|meta| meta.len()).unwrap_or(0);
        if length < self.offset {
            self.codex_turn_id = None;
            self.offset = 0;
            self.forget_chain();
            self.activity.forget_source();
            mutations.push(ConnectorMutation::Rebuild {
                reason: "authoritative source was truncated".to_owned(),
            });
        }
        if length > self.offset {
            let mut file = File::open(&source)
                .with_context(|| format!("open authoritative {} source", self.id))?;
            // A checkpoint inside an over-cap Codex row resumes discarding
            // through its newline, including after a connector restart.
            let discarding = if self.id == "codex" && self.offset > 0 {
                let mut previous = [0];
                file.seek(SeekFrom::Start(self.offset - 1))?;
                file.read_exact(&mut previous)?;
                previous[0] != b'\n'
            } else {
                false
            };
            let mut bytes = read_bounded(&mut file, self.offset)?;
            let row_cap = match self.id {
                "claude" => MAX_IMAGE_ROW,
                "codex" => codex::MAX_CODEX_ROW_BYTES,
                _ => MAX_READ_BYTES,
            };
            // Only extend the first incomplete row. A short tail stays
            // uncommitted until its newline arrives.
            let extended = !discarding
                && row_cap > MAX_READ_BYTES
                && bytes.len() == MAX_READ_BYTES
                && !bytes.contains(&b'\n');
            if extended {
                let mut extra = (row_cap - MAX_READ_BYTES) as u64;
                if self.id == "codex" {
                    // Bound allocation by the file snapshot as well as the cap.
                    // A concurrently appended tail can wait for the next poll.
                    extra = extra.min(length.saturating_sub(self.offset + bytes.len() as u64));
                    bytes.reserve_exact(extra as usize);
                }
                BufReader::new(file.take(extra)).read_until(b'\n', &mut bytes)?;
                budget.has_more |= bytes.len() as u64 + self.offset < length;
            }
            #[cfg(test)]
            {
                self.last_read_bytes += bytes.len();
            }
            if self.id == "codex"
                && (discarding || (bytes.len() == row_cap && !bytes.contains(&b'\n')))
            {
                let consumed = bytes
                    .iter()
                    .position(|byte| *byte == b'\n')
                    .map_or(bytes.len(), |index| index + 1);
                if budget.take(consumed) {
                    self.offset += consumed as u64;
                    self.malformed_records += u64::from(!discarding);
                }
                budget.has_more |= self.offset < length;
                delta
                    .source_offsets
                    .push(crate::conversation::SourceOffset {
                        source: source.display().to_string(),
                        offset: self.offset,
                    });
                return Ok(());
            }
            let complete = complete_lines_len(&bytes);
            if complete == 0 && bytes.len() == if extended { row_cap } else { MAX_READ_BYTES } {
                // A source line can never consume the worker indefinitely.
                // Skip this bounded malformed fragment and let the next poll
                // continue after it instead of wedging the conversation.
                self.offset += bytes.len() as u64;
                self.malformed_records += 1;
                delta
                    .source_offsets
                    .push(crate::conversation::SourceOffset {
                        source: source.display().to_string(),
                        offset: self.offset,
                    });
            }
            let mut consumed = 0usize;
            for line in bytes[..complete].split_inclusive(|byte| *byte == b'\n') {
                if !budget.take(line.len()) {
                    break;
                }
                consumed += line.len();
                let value = if self.id == "codex" {
                    codex::parse_row(line)
                } else if line.len() <= MAX_RECORD_BYTES {
                    serde_json::from_slice(line).ok()
                } else if self.id == "claude" {
                    compact_image_prompt(line).and_then(|row| serde_json::from_slice(&row).ok())
                } else {
                    None
                };
                match value {
                    Some(value) => {
                        let before = self.active_chain.len();
                        let before_tail = self.active_chain.last().cloned();
                        let record_mutations = self.record(value, self.offset + consumed as u64);
                        for mutation in record_mutations {
                            mutations.push(mutation);
                        }
                        if self.active_chain.len() > before
                            || self.active_chain.last().cloned() != before_tail
                        {
                            // Journal where the record landed in the chain,
                            // not its raw parent: a parallel tool result's
                            // parent is an earlier record it never rewound to.
                            if let Some(source_id) = self.active_chain.last().cloned() {
                                let parent_id = (self.id == "claude")
                                    .then(|| self.active_chain.iter().rev().nth(1).cloned())
                                    .flatten();
                                let item_id = self.chain_items.get(&source_id).cloned();
                                delta
                                    .active_branch_delta
                                    .push(crate::conversation::BranchEntry {
                                        source_id,
                                        parent_id,
                                        item_id,
                                    });
                            }
                        }
                    }
                    None => self.malformed_records += 1,
                }
            }
            budget.note_read(
                consumed,
                complete,
                bytes.len(),
                length.saturating_sub(self.offset),
            );
            self.offset += consumed as u64;
            delta
                .source_offsets
                .push(crate::conversation::SourceOffset {
                    source: source.display().to_string(),
                    offset: self.offset,
                });
        }
        Ok(())
    }
}

/// At most `MAX_READ_BYTES` of `file` from `from`.
pub(super) fn read_bounded(mut file: impl Read + Seek, from: u64) -> std::io::Result<Vec<u8>> {
    file.seek(SeekFrom::Start(from))?;
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES as u64).read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// The length of the complete lines at the start of `bytes`.
fn complete_lines_len(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .rposition(|byte| *byte == b'\n')
        .map(|index| index + 1)
        .unwrap_or(0)
}

// Bound exceptional reads separately from the normal polling window.
const MAX_IMAGE_ROW: usize = 16 * 1024 * 1024;

/// Borrow inline data from the original JSON and omit only those byte ranges.
/// Preserve the entire envelope, including chain IDs and tool results.
fn compact_image_prompt(line: &[u8]) -> Option<Vec<u8>> {
    #[derive(Deserialize)]
    struct Prompt<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        #[serde(borrow)]
        message: Message<'a>,
    }
    #[derive(Deserialize)]
    struct Message<'a> {
        #[serde(borrow)]
        content: Vec<Block<'a>>,
    }
    #[derive(Deserialize)]
    struct Block<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        #[serde(borrow)]
        source: Option<Source<'a>>,
    }
    #[derive(Deserialize)]
    struct Source<'a> {
        #[serde(rename = "type")]
        kind: &'a str,
        #[serde(borrow)]
        data: Option<&'a str>,
    }
    // Bound the block vector before deserializing untrusted oversized rows.
    if line.iter().filter(|&&b| b == b'{').nth(4096).is_some() {
        return None;
    }
    let prompt: Prompt = serde_json::from_slice(line).ok()?;
    if prompt.kind != "user" {
        return None;
    }
    let mut out = Vec::new();
    let mut pos = 0;
    for block in prompt.message.content {
        if block.kind != "image" {
            continue;
        }
        let source = block.source?;
        if source.kind != "base64" {
            continue;
        }
        let data = source.data?;
        let start = (data.as_ptr() as usize).checked_sub(line.as_ptr() as usize)?;
        let part = line.get(pos..start)?;
        if out.len() + part.len() > MAX_RECORD_BYTES {
            return None;
        }
        out.extend_from_slice(part);
        pos = start + data.len();
    }
    if out.len() + line.len() - pos > MAX_RECORD_BYTES {
        return None;
    }
    out.extend_from_slice(&line[pos..]);
    Some(out)
}
