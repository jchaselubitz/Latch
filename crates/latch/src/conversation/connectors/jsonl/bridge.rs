//! The session's bridge module: what the engine itself reports (requests under
//! their call ids, turn boundaries, the command catalog), and the commands
//! Latch hands it in place of typing into the terminal.
use super::*;
use crate::conversation::{InterruptReason, InterruptRequester, TurnInterruption};

/// Why a call inside a Code Mode script asks, when its own input gives no
/// reason.
const SCRIPT_CALL_REASON: &str =
    "A Code Mode script made this call. No refuses this call only; the script goes on.";

impl JsonlConnector {
    /// One record from the session's bridge module: what the engine itself
    /// reported, as opposed to what the transcript or screen imply.
    pub(super) fn claude_bridge_record(
        &mut self,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ConnectorMutation> {
        match string(object, "bridge_event").as_deref() {
            // The transcript gains a question's call only once it is answered,
            // so the bridge is what knows one is open and under which id.
            Some("question.open") => {
                let Some(id) = string(object, "tool_use_id") else {
                    return Vec::new();
                };
                let input = Value::Object(object.clone());
                return self.announce_bridge_request(PendingRequest {
                    id,
                    request_type: RequestType::Question,
                    prompt: claude_question_prompt(Some(&input)),
                    choices: claude_question_choices(Some(&input)),
                    questions: bridge_questions(&input),
                    screen_seen: false,
                    announced_at: string(object, "timestamp"),
                    bridge_call: true,
                    metadata: claude_question_metadata(),
                });
            }
            // The engine's permission hook carries no call id. The bridge
            // matches the dialog to the running call and announces it under
            // that call's id, which is what the Hub answers by.
            Some("permission.open") => {
                let Some(id) = string(object, "tool_use_id") else {
                    return Vec::new();
                };
                let tool = string(object, "tool").unwrap_or_else(|| "this tool".to_owned());
                // The same words the permission hook would give it, so the
                // dialog on the screen is found by either.
                let mut prompt = object
                    .get("input")
                    .and_then(|input| input.get("description"))
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| format!("Allow {tool}?"));
                let mut metadata = claude_permission_metadata(
                    &tool,
                    object.get("input"),
                    object.get("cwd").and_then(Value::as_str),
                );
                super::dialogs::apply_permission_extras(&tool, object, &mut prompt, &mut metadata);
                // A call a Code Mode script made: the bridge settles it through
                // the permission hook, and a No refuses this call alone.
                if object.get("in_script").and_then(Value::as_bool) == Some(true) {
                    metadata
                        .details
                        .entry("reason")
                        .or_insert_with(|| Value::String(SCRIPT_CALL_REASON.to_owned()));
                }
                return self.announce_bridge_request(PendingRequest {
                    id,
                    request_type: RequestType::Permission,
                    prompt,
                    // What the bridge can carry out. The labels Claude paints
                    // replace these once the dialog is on the screen. A plan
                    // has no such yes and no: its options are the bridge's.
                    choices: if tool == "ExitPlanMode" {
                        Vec::new()
                    } else {
                        vec!["Yes".to_owned(), "No".to_owned()]
                    },
                    questions: Vec::new(),
                    screen_seen: false,
                    announced_at: string(object, "timestamp"),
                    bridge_call: true,
                    metadata,
                });
            }
            // A dialog raised inside a tool, which only the terminal can
            // answer (computer-use app access).
            Some("terminal.open") => {
                return match super::dialogs::terminal_request_from_bridge(object) {
                    Some(request) => self.announce_bridge_request(request),
                    None => Vec::new(),
                };
            }
            // Answered at the terminal, from Latch, or by nobody: the next
            // dialog of a parallel batch is shown once the shown one closes.
            Some("question.closed") | Some("permission.closed") | Some("terminal.closed") => {
                if let Some(closed) = string(object, "tool_use_id") {
                    use crate::conversation::ResolutionSource;
                    let source = match object.get("answered_by").and_then(Value::as_str) {
                        Some("latch") => Some(ResolutionSource::Phone),
                        Some("terminal") => Some(ResolutionSource::Terminal),
                        _ => None,
                    };
                    let decision = match object.get("decision").and_then(Value::as_str) {
                        Some("allow") => Some("allow_once"),
                        Some("deny") => Some("deny"),
                        Some("submitted") => Some("submitted"),
                        Some(option) if option.len() <= 64 => Some(option),
                        _ => None,
                    };
                    return self.settle_request(&closed, source, decision);
                }
            }
            Some("hello") => {
                self.bridge_version = object
                    .get("bridge_version")
                    .and_then(Value::as_u64)
                    .and_then(|version| u32::try_from(version).ok());
                // What this copy of the module can do: an older one is still
                // loaded in a session that predates an update.
                let offers = |name: &str| {
                    object
                        .get("capabilities")
                        .and_then(Value::as_array)
                        .is_some_and(|list| list.iter().any(|entry| entry == name))
                };
                self.bridge_steers = offers("steer_prompt");
                self.bridge_withdraws = offers("withdraw_prompt");
                self.bridge_queue_lifecycle =
                    self.bridge_version.is_some_and(|version| version >= 7)
                        && self.bridge_withdraws
                        && offers("queue_lifecycle");
                // A greeting that names no commands leaves the catalog
                // unknown rather than empty.
                self.commands = object
                    .get("commands")
                    .and_then(Value::as_array)
                    .map(|list| bridge_commands(list));
            }
            Some("queue.update") if self.bridge_queue_lifecycle => {
                if let Some(update) = queue_update(object) {
                    return vec![update];
                }
            }
            Some("session.usage") => self.bridge_usage(object),
            // A command a Latch stop could not end. No `Stop` follows a stopped
            // turn, so this is the only word that it still runs. The turn its
            // finish starts ends in a `Stop` that lists what is left.
            Some("command.left_running") => {
                let work =
                    self.background_work
                        .get_or_insert(crate::conversation::BackgroundWork {
                            count: 0,
                            kinds: Vec::new(),
                        });
                work.count = work.count.saturating_add(1);
                if !work.kinds.iter().any(|kind| kind == "shell") {
                    work.kinds.push("shell".to_owned());
                }
                self.background_work_at = string(object, "timestamp");
            }
            Some("turn.start") => {
                self.turn_open = true;
                self.turn_outcome = None;
                self.turn_interruption = None;
                self.turn_opened_at = string(object, "timestamp");
                self.bridge_turn_id = string(object, "turn_id");
            }
            Some("turn.complete") => {
                if let Some(running) = &self.bridge_turn_id {
                    if string(object, "turn_id")
                        .as_ref()
                        .is_some_and(|id| id != running)
                    {
                        return Vec::new();
                    }
                }
                // Answered, interrupted, refused, or failed: the main loop
                // has stopped, so nothing of this turn is still running.
                self.turn_open = false;
                self.bridge_turn_id = None;
                self.tool_running = false;
                self.last_turn_close = string(object, "timestamp").or(self.last_turn_close.take());
                self.turn_outcome = turn_outcome(string(object, "reason").as_deref());
                // The `Interrupt` hook runs beside this record, and either may
                // be read first.
                if let Some(requester) = string(object, "stopped_by")
                    .as_deref()
                    .and_then(InterruptRequester::from_latch)
                {
                    self.turn_interruption =
                        Some(interruption_between(requester, self.turn_interruption));
                }
            }
            // `/clear` ends the conversation and keeps the process, and with
            // it the loaded module. Every other end takes the module along.
            Some("session.end") if string(object, "reason").as_deref() != Some("clear") => {
                self.bridge_version = None;
                self.bridge_turn_id = None;
                self.turn_open = false;
                self.commands = None;
                self.screen_dismissed_requests.clear();
                return self.drop_waiting_requests();
            }
            _ => {}
        }
        Vec::new()
    }

    /// The agent's `Interrupt` hook: a turn of the main loop was stopped. With
    /// a bridge the turn's own close says so too; without one this is the only
    /// word of it, as `Stop` never fires for a stopped turn.
    pub(super) fn claude_interrupt(
        &mut self,
        object: &serde_json::Map<String, Value>,
    ) -> Vec<ConnectorMutation> {
        use crate::conversation::TurnOutcome;
        let at = string(object, "timestamp").unwrap_or_default();
        // The hook runs beside the session, which may have gone on to the next
        // prompt before its record was written.
        if self
            .turn_opened_at
            .as_deref()
            .is_some_and(|opened| !super::claude::turn_closed_at_or_after(&at, opened))
        {
            return Vec::new();
        }
        let hook = hook_interruption(object);
        let ended_otherwise = self.bridge_version.is_some()
            && self.turn_outcome.is_some_and(|o| o != TurnOutcome::Aborted);
        // Going back to an earlier message stops a turn only if one is running.
        let only_rewound = hook.reason == Some(InterruptReason::Rewind);
        if !self.turn_open && (ended_otherwise || only_rewound) {
            return Vec::new();
        }
        self.turn_interruption = Some(match self.turn_interruption {
            Some(known) if self.bridge_version.is_some() && is_latch_stop(known) => {
                interruption_between(known.requester, Some(hook))
            }
            _ => hook,
        });
        self.turn_open = false;
        self.tool_running = false;
        self.turn_outcome = Some(TurnOutcome::Aborted);
        if self
            .last_turn_close
            .as_deref()
            .is_none_or(|close| turn_closes_later(&at, close))
        {
            self.last_turn_close = Some(at);
        }
        self.dismiss_terminal_only()
    }

    /// Hands one command to the bridge module and waits for its word on it.
    pub(super) fn ask_bridge(
        &mut self,
        kind: &str,
        payload: serde_json::Map<String, Value>,
        budget: Duration,
    ) -> Result<BridgeAnswer> {
        let paths = self.home.session(&self.session);
        let sidecar = paths.conversation_source_hooks();
        let results_from = fs::metadata(&sidecar).map(|meta| meta.len()).unwrap_or(0);
        let id = format!("{kind}-{:x}", crate::util::unix_nanos());
        let command = crate::observer::queue_claude_bridge_command(&paths, &id, kind, payload)?;
        let started = Instant::now();
        let pause = Duration::from_millis(40);
        while command.exists() {
            if started.elapsed() >= BRIDGE_CLAIM_TIMEOUT.min(budget) {
                // Removing the command first is what makes the terminal
                // fallback safe: a module that wakes later finds nothing.
                if fs::remove_file(&command).is_ok() {
                    return Ok(BridgeAnswer::NotTaken);
                }
                break;
            }
            std::thread::sleep(pause);
        }
        loop {
            if let Some(result) = bridge_command_result(&sidecar, results_from, &id) {
                return Ok(match string(&result, "outcome").as_deref() {
                    Some("accepted") => BridgeAnswer::Accepted,
                    Some("queued") => BridgeAnswer::Queued,
                    Some("refused") => BridgeAnswer::Refused(
                        string(&result, "detail")
                            .unwrap_or_else(|| "the agent refused the request".to_owned()),
                    ),
                    _ => anyhow::bail!("the agent did not confirm the command outcome"),
                });
            }
            if started.elapsed() >= budget {
                anyhow::bail!("the agent took the request but did not confirm it");
            }
            std::thread::sleep(pause);
        }
    }

    /// Sends a message into the running turn, or moves a queued one there.
    pub(super) fn steer_claude(
        &mut self,
        turn: String,
        text: &str,
        queued_item: Option<&str>,
        deadline: Duration,
    ) -> Result<ApplyResult> {
        let mut payload = serde_json::Map::new();
        payload.insert("turn_id".to_owned(), turn.into());
        payload.insert("text".to_owned(), text.into());
        if let Some(item) = queued_item {
            payload.insert("prompt_id".to_owned(), item.into());
        }
        self.ask_bridge_only("steer_prompt", payload, deadline)
    }

    /// Takes a message back from the bridge before the agent reads it.
    pub(super) fn withdraw_message(
        &mut self,
        payload: &Value,
        deadline: Duration,
    ) -> Result<ApplyResult> {
        let item = payload.get("itemId").and_then(Value::as_str);
        let Some(item) = item.filter(|_| self.state().can_withdraw) else {
            return Ok(ApplyResult::Refused {
                reason: "Queued messages cannot be changed in this session.".into(),
            });
        };
        let mut command = serde_json::Map::new();
        command.insert("prompt_id".to_owned(), item.into());
        self.ask_bridge_only("withdraw_prompt", command, deadline)
    }

    /// A command only the bridge can carry out: never typed instead.
    fn ask_bridge_only(
        &mut self,
        kind: &str,
        payload: serde_json::Map<String, Value>,
        deadline: Duration,
    ) -> Result<ApplyResult> {
        Ok(match self.ask_bridge(kind, payload, deadline)? {
            BridgeAnswer::Accepted | BridgeAnswer::Queued => {
                ApplyResult::Accepted { correlation: None }
            }
            BridgeAnswer::Refused(reason) => ApplyResult::Refused { reason },
            BridgeAnswer::NotTaken => {
                self.bridge_version = None;
                ApplyResult::Refused {
                    reason: "the bridge is no longer live".into(),
                }
            }
        })
    }

    /// Asks the bridge to abort the running turn, saying who asked: the agent
    /// only learns that a plugin did.
    pub(super) fn cancel_turn(
        &mut self,
        payload: &Value,
        deadline: Duration,
    ) -> Result<ApplyResult> {
        if !self.state().cancel_turn.enabled {
            return Ok(ApplyResult::Refused {
                reason: "no running turn with a live bridge".into(),
            });
        }
        let mut command = serde_json::Map::new();
        if let Some(requester) = payload["requester"]
            .as_str()
            .filter(|name| InterruptRequester::from_latch(name).is_some())
        {
            command.insert("requester".to_owned(), requester.into());
        }
        Ok(match self.ask_bridge("abort_turn", command, deadline)? {
            BridgeAnswer::Accepted => ApplyResult::Accepted { correlation: None },
            BridgeAnswer::Refused(reason) => ApplyResult::Refused { reason },
            BridgeAnswer::NotTaken => {
                self.bridge_version = None;
                ApplyResult::Refused {
                    reason: "the bridge is no longer live".into(),
                }
            }
            BridgeAnswer::Queued => ApplyResult::Refused {
                reason: "the bridge did not cancel the turn".into(),
            },
        })
    }

    /// Answers every question of the shown structured request through the
    /// bridge, by its call id. Never falls back to the terminal.
    pub(super) fn answer_structured_questions(
        &mut self,
        payload: &Value,
        deadline: Duration,
    ) -> Result<ApplyResult> {
        let request_id = payload.get("requestId").and_then(Value::as_str);
        let Some(request) = self.pending_request.as_ref().filter(|r| {
            Some(r.id.as_str()) == request_id
                && r.request_type == RequestType::Question
                && !r.questions.is_empty()
                && self.bridge_version.is_some()
        }) else {
            return Ok(ApplyResult::Refused {
                reason: "structured answers require the current question and a live bridge".into(),
            });
        };
        let Some(answers) = payload.get("answers").and_then(Value::as_object) else {
            return Ok(ApplyResult::Refused {
                reason: "answers must be a question-to-text map".into(),
            });
        };
        let keys: std::collections::HashSet<_> = request
            .questions
            .iter()
            .map(|q| q.question.as_str())
            .collect();
        if keys.len() != request.questions.len()
            || answers.len() != keys.len()
            || !keys.iter().all(|key| {
                answers
                    .get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|v| !v.trim().is_empty() && v.len() <= 4096)
            })
        {
            return Ok(ApplyResult::Refused {
                reason: "provide exactly one nonempty answer per question".into(),
            });
        }
        let mut payload = serde_json::Map::new();
        payload.insert("tool_use_id".into(), Value::from(request.id.clone()));
        payload.insert("answers".into(), Value::Object(answers.clone()));
        Ok(
            match self.ask_bridge("answer_question", payload, deadline)? {
                BridgeAnswer::Accepted => {
                    if let Some(answered) = request_id {
                        self.close_request(answered);
                    }
                    self.last_screen_refresh = None;
                    ApplyResult::Accepted { correlation: None }
                }
                BridgeAnswer::Refused(reason) => ApplyResult::Refused { reason },
                BridgeAnswer::NotTaken => {
                    self.bridge_version = None;
                    ApplyResult::Refused {
                        reason: "the bridge is no longer live; answer at the terminal".into(),
                    }
                }
                BridgeAnswer::Queued => ApplyResult::Refused {
                    reason: "the bridge did not answer the question".into(),
                },
            },
        )
    }
}

/// The bridge can report its own claims and drops. Provider delivery requires
/// a source item ID, which Claude's prompt submission does not return.
fn queue_update(object: &serde_json::Map<String, Value>) -> Option<ConnectorMutation> {
    use crate::conversation::QueueDelivery;

    let id = object.get("prompt_id")?.as_str()?;
    let hash = id.strip_prefix("derived-")?;
    if hash.len() != 64 || !hash.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let delivery = match object.get("phase")?.as_str()? {
        "held" => QueueDelivery::Held,
        "handoff_pending" => QueueDelivery::HandoffPending,
        "uncertain" => QueueDelivery::Uncertain,
        "refused" => QueueDelivery::Refused {
            reason: bounded_chars(
                &string(object, "detail")
                    .filter(|detail| !detail.is_empty())
                    .unwrap_or_else(|| "Claude refused the queued message.".to_owned()),
                300,
            ),
        },
        "withdrawn" => QueueDelivery::Withdrawn,
        _ => return None,
    };
    Some(ConnectorMutation::QueueUpdate {
        item_id: ConversationItemId::native(id),
        delivery,
    })
}

/// How long the bridge module has to take a queued command. It looks twice a
/// second, so a command still waiting after this long has no one to take it.
const BRIDGE_CLAIM_TIMEOUT: Duration = Duration::from_millis(2_500);

pub(super) enum BridgeAnswer {
    Accepted,
    Queued,
    Refused(String),
    /// The module never took the command, and it has been withdrawn.
    NotTaken,
}

/// The bridge module's answer to one command, read from the hook sidecar
/// without disturbing the observation connector's own offset into it.
fn bridge_command_result(
    sidecar: &std::path::Path,
    from: u64,
    id: &str,
) -> Option<serde_json::Map<String, Value>> {
    read_bounded(File::open(sidecar).ok()?, from)
        .ok()?
        .split(|byte| *byte == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|value| match value {
            Value::Object(object) => Some(object),
            _ => None,
        })
        .find(|object| {
            string(object, "bridge_event").as_deref() == Some("command.result")
                && string(object, "command_id").as_deref() == Some(id)
        })
}

/// The most commands a greeting may advertise, and how long each part may
/// be, as the contract bounds them.
const MAX_ADVERTISED_COMMANDS: usize = 200;

const MAX_COMMAND_NAME_CHARS: usize = 128;

pub(super) const MAX_COMMAND_DESCRIPTION_CHARS: usize = 512;

const MAX_COMMAND_SOURCE_CHARS: usize = 64;

/// The command catalog a bridge greeting carries. An entry without a usable
/// name is left out; the rest are bounded, not refused.
fn bridge_commands(list: &[Value]) -> Vec<crate::conversation::AdvertisedCommand> {
    list.iter()
        .filter_map(|entry| {
            let object = entry.as_object()?;
            let name = string(object, "name")?;
            if name.is_empty() || name.chars().count() > MAX_COMMAND_NAME_CHARS {
                return None;
            }
            Some(crate::conversation::AdvertisedCommand {
                name,
                description: bounded_chars(
                    &string(object, "description").unwrap_or_default(),
                    MAX_COMMAND_DESCRIPTION_CHARS,
                ),
                source: string(object, "source")
                    .map(|source| bounded_chars(&source, MAX_COMMAND_SOURCE_CHARS)),
            })
        })
        .take(MAX_ADVERTISED_COMMANDS)
        .collect()
}

/// The bridge decision a permission label stands for, or none when the label
/// is one only the dialog itself can honour.
pub(super) fn bridge_permission_decision(label: &str) -> Option<&'static str> {
    let label = label.trim();
    if label.eq_ignore_ascii_case("yes") || label.eq_ignore_ascii_case("allow") {
        Some("allow")
    } else if label.eq_ignore_ascii_case("no") || label.eq_ignore_ascii_case("deny") {
        Some("deny")
    } else {
        None
    }
}

/// What the `Interrupt` hook says of a stop. A word this Latch does not know is
/// `System` or `Other`, the agent's own catch-alls.
fn hook_interruption(object: &serde_json::Map<String, Value>) -> TurnInterruption {
    let word = |key: &str| object.get(key).and_then(Value::as_str);
    TurnInterruption {
        requester: match (word("source"), word("via")) {
            (Some("user"), Some("terminal")) => InterruptRequester::Terminal,
            (Some("user"), Some("client")) => InterruptRequester::Client,
            (Some("user"), _) => InterruptRequester::User,
            (Some("session"), _) => InterruptRequester::Session,
            _ => InterruptRequester::System,
        },
        reason: word("reason").map(|reason| match reason {
            "stop" => InterruptReason::Stop,
            "permission_denied" => InterruptReason::PermissionDenied,
            "rewind" => InterruptReason::Rewind,
            _ => InterruptReason::Other,
        }),
    }
}

fn is_latch_stop(interruption: TurnInterruption) -> bool {
    matches!(
        interruption.requester,
        InterruptRequester::Phone | InterruptRequester::Overlord | InterruptRequester::Local
    )
}

/// Who stopped a turn Latch was asked to stop. The agent calls a plugin's stop
/// `System`; any other word means someone else stopped the turn first.
fn interruption_between(
    latch: InterruptRequester,
    hook: Option<TurnInterruption>,
) -> TurnInterruption {
    match hook {
        Some(hook) if hook.requester != InterruptRequester::System => hook,
        _ => TurnInterruption {
            requester: latch,
            reason: Some(InterruptReason::Stop),
        },
    }
}

fn turn_closes_later(at: &str, close: &str) -> bool {
    super::claude::turn_closed_at_or_after(at, close)
}

/// The bridge's `turn.complete` reason as the contract names it. A reason
/// this Latch does not know is no outcome rather than a guess.
fn turn_outcome(reason: Option<&str>) -> Option<crate::conversation::TurnOutcome> {
    use crate::conversation::TurnOutcome;
    match reason {
        Some("answer") => Some(TurnOutcome::Answer),
        Some("aborted") => Some(TurnOutcome::Aborted),
        Some("refusal") => Some(TurnOutcome::Refusal),
        Some("error") => Some(TurnOutcome::Error),
        _ => None,
    }
}
