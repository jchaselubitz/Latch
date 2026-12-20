//! The `Connector` trait surface the Hub drives. Each method validates and
//! delegates; the mechanics live in the sibling modules.
use super::*;

impl Connector for JsonlConnector {
    fn detect(&self) -> Detection {
        // The agent itself is supported even before it emits SessionStart. The
        // first poll advertises `starting` until its source binding arrives.
        Detection::Supported(self.identity())
    }

    fn wait_for_activity(
        &mut self,
        fallback_poll: Duration,
        event_timeout: Duration,
        wake: &crate::conversation::ObservationWake,
    ) -> Result<()> {
        if !self.live_screen {
            wake.wait(fallback_poll, None)?;
            return Ok(());
        }
        let event_timeout = if self.id == "codex" {
            // App-server events can arrive independently of a terminal paint.
            event_timeout.min(fallback_poll)
        } else {
            event_timeout
        };
        let wake = self
            .control()?
            .wait_for_activity_or_refresh(event_timeout, wake)?;
        // A timeout still performs bounded source catch-up, covering hooks or
        // transcript writes that did not coincide with terminal output. It
        // does not take a screen snapshot. Every actual event and every event
        // stream reconnect does, which is the resynchronization boundary.
        if !matches!(wake, ConversationWake::Timeout) {
            self.refresh_screen = true;
        }
        Ok(())
    }

    fn poll(&mut self, budget: PollBudget) -> Result<PollResult> {
        let binding_replaced = self.refresh_binding();
        let checkpoint = self.capture_checkpoint();
        let mut attempt = budget;
        attempt.max_bytes = attempt
            .max_bytes
            .min(crate::conversation::MAX_CONVERSATION_BATCH_BYTES);
        loop {
            let result = self.poll_sources(&attempt, binding_replaced);
            let fits = match &result {
                Ok((result, _)) => {
                    // Reserve the maximum numeric stamp envelope per mutation
                    // and the batch wrapper. Runtime is measured in its actual
                    // journal encoding, including base64, rather than raw bytes.
                    serde_json::to_vec(&(&result.mutations, &result.checkpoint_delta))?.len()
                        + result.mutations.len() * 128
                        + 1024
                        <= attempt.max_bytes
                }
                Err(_) => false,
            };
            if fits {
                return result.map(|(result, _)| result);
            }
            self.adopt_checkpoint(checkpoint.clone());
            self.refresh_screen = self.live_screen;
            let (_, consumed_records) = result?;
            if consumed_records <= 1 {
                anyhow::bail!("conversation source record exceeds poll byte budget");
            }
            // A single JSONL record can expand into several normalized items.
            // Retry a smaller prefix without committing its offsets or runtime.
            attempt.max_records = consumed_records / 2;
        }
    }

    fn invalidate_state(&mut self) {
        self.last_state = None;
        self.refresh_screen = self.live_screen;
    }

    fn recover_observation(&mut self, checkpoint: &[u8]) -> Result<()> {
        self.recover_saved_checkpoint(checkpoint)
    }

    fn actions(&self) -> Vec<ActionDescriptor> {
        self.action_descriptors()
    }

    fn apply(&mut self, action: ConnectorAction, deadline: Duration) -> Result<ApplyResult> {
        self.apply_action(action, deadline)
    }

    fn restore_checkpoint(&mut self, checkpoint: &[u8]) -> Result<()> {
        self.restore_saved_checkpoint(checkpoint)
    }

    fn apply_checkpoint_delta(&mut self, delta: &CheckpointDelta) -> Result<()> {
        self.merge_checkpoint_delta(delta)
    }

    fn checkpoint_snapshot(&self) -> Result<Vec<u8>> {
        self.saved_checkpoint()
    }
}

impl JsonlConnector {
    fn poll_sources(
        &mut self,
        budget: &PollBudget,
        binding_replaced: bool,
    ) -> Result<(PollResult, usize)> {
        let runtime_before = self.runtime_checkpoint();
        use crate::observer::codex::queue::OwnerStatus;
        // Sample liveness before reading journal updates. After an owner
        // dies, settle retained rows only after its last evidence is read.
        let owner = self.codex_queue_status();
        self.codex_queue_live = owner == OwnerStatus::Live;
        #[cfg(test)]
        {
            self.last_read_bytes = 0;
        }
        let mut mutations = Vec::new();
        if binding_replaced {
            mutations.push(ConnectorMutation::Rebuild {
                reason: "authoritative source binding changed".to_owned(),
            });
        }
        let mut delta = CheckpointDelta {
            source_offsets: Vec::new(),
            active_branch_delta: Vec::new(),
            connector_state: None,
        };
        // Hooks are an independent append-only source. They carry the
        // authoritative SessionStart binding and out-of-band permissions, so
        // never fold them into the transcript offset or re-read either source
        // after an unrelated append.
        let mut source_budget = super::source::SourceBudget::new(budget);
        if matches!(self.id, "claude" | "cursor") {
            self.read_hook_sidecar(&mut source_budget, &mut mutations, &mut delta)?;
        }
        if let Some(source) = self.source.clone() {
            self.read_transcript(source, &mut source_budget, &mut mutations, &mut delta)?;
            if self.id == "claude" {
                self.read_subagent_transcripts(&mut source_budget, &mut mutations);
            }
        }
        if owner == OwnerStatus::Lost && !source_budget.has_more {
            mutations.push(ConnectorMutation::QueueOwnerLost);
        }
        // An open control channel delivers kernel events; before it opens,
        // the screen is refreshed on source progress or a slow timer.
        let event_driven = self.control.is_some();
        let refresh_screen = self.live_screen
            && (self.source.is_some() || matches!(self.id, "codex" | "cursor"))
            && if event_driven {
                self.refresh_screen
            } else {
                !delta.source_offsets.is_empty()
                    || self
                        .last_screen_refresh
                        .map(|last| last.elapsed() >= Duration::from_millis(1_500))
                        .unwrap_or(true)
            };
        if refresh_screen {
            match self.current_screen(budget.deadline) {
                Ok(screen) => mutations.extend(self.observe_screen(&screen)),
                // A stopped PTY must not discard the final queue journal
                // evidence or prevent recovery of messages still held.
                Err(_) if owner == OwnerStatus::Lost => self.screen_can_send = Some(false),
                Err(error) => return Err(error),
            }
            self.last_screen_refresh = Some(Instant::now());
            self.refresh_screen = false;
        }
        let state = self.state();
        if self.last_state.as_ref() != Some(&state) {
            self.last_state = Some(state.clone());
            mutations.push(ConnectorMutation::State(state));
        }
        let runtime_after = self.runtime_checkpoint();
        if runtime_after != runtime_before {
            delta.connector_state = Some(serde_json::to_vec(&runtime_after)?);
        }
        Ok((
            PollResult {
                mutations,
                checkpoint_delta: delta,
                has_more_source_work: source_budget.consumed_records > 0 && source_budget.has_more,
            },
            source_budget.consumed_records,
        ))
    }

    fn action_descriptors(&self) -> Vec<ActionDescriptor> {
        // Descriptors remain static because the Hub caches them when it creates
        // the actor. `apply` repeats the live validation immediately before
        // touching the kernel; pushed `ConversationState` is the UI availability.
        vec![
            ActionDescriptor {
                id: crate::conversation::ACTION_CANCEL_TURN.to_owned(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            },
            ActionDescriptor {
                id: crate::conversation::ACTION_STEER_MESSAGE.to_owned(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            },
            ActionDescriptor {
                id: crate::conversation::ACTION_WITHDRAW_MESSAGE.to_owned(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            },
            ActionDescriptor {
                id: ACTION_SEND_MESSAGE.to_owned(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            },
            ActionDescriptor {
                id: ACTION_RESOLVE_REQUEST.to_owned(),
                required_grant: Grant::Interact,
                enabled: true,
                reason: None,
            },
        ]
    }

    fn apply_action(&mut self, action: ConnectorAction, deadline: Duration) -> Result<ApplyResult> {
        use crate::observer::codex::queue::{self, OwnerStatus};
        if self.id == "codex" {
            let owner = self.codex_queue_status();
            let thread = self.agent_session_id.as_deref();
            let submit = |payload| queue::submit(&self.home, &self.session, payload, deadline);
            if owner != OwnerStatus::Live
                && (action.id == crate::conversation::ACTION_WITHDRAW_MESSAGE
                    || (action.id == crate::conversation::ACTION_STEER_MESSAGE
                        && action.payload["queuedItemId"].is_string()))
            {
                return Ok(ApplyResult::Refused {
                    reason: "The Codex host queue is unavailable.".into(),
                });
            }
            match action.id.as_str() {
                crate::conversation::ACTION_WITHDRAW_MESSAGE => {
                    return submit(serde_json::json!({
                        "action":"withdraw","threadId":thread,"itemId":action.payload["itemId"]
                    }));
                }
                crate::conversation::ACTION_STEER_MESSAGE if owner == OwnerStatus::Live => {
                    return submit(serde_json::json!({
                        "action":"steer","threadId":thread,"itemId":action.payload["queuedItemId"],
                        "turnId":action.payload["expectedTurnId"],"text":action.payload["text"]
                    }));
                }
                ACTION_SEND_MESSAGE
                    if owner == OwnerStatus::Live
                        && (self.turn_open || self.tool_running)
                        && self.pending_request.is_none() =>
                {
                    return submit(serde_json::json!({
                        "action":"enqueue","threadId":thread,"itemId":action.payload["itemId"],
                        "text":action.payload["text"]
                    }));
                }
                _ => {}
            }
        }
        if action.id == crate::conversation::ACTION_STEER_MESSAGE {
            let text = action.payload["text"].as_str().unwrap_or_default();
            if text.trim().is_empty() || text.trim_start().starts_with('/') {
                return Ok(ApplyResult::Refused {
                    reason: "Steering requires a plain text message.".into(),
                });
            }
            let expected = action.payload["expectedTurnId"].as_str();
            if self.id == "claude" {
                if let Some(turn) = self.steer_turn_id().filter(|turn| expected == Some(turn)) {
                    let turn = turn.to_owned();
                    let queued = action.payload.get("queuedItemId").and_then(Value::as_str);
                    return self.steer_claude(turn, text, queued, deadline);
                }
            } else if let (Some(turn), Some(thread)) =
                (self.steer_turn_id(), &self.agent_session_id)
            {
                if expected == Some(turn) {
                    return crate::observer::codex::steer(
                        &self.home.session(&self.session),
                        thread,
                        turn,
                        text,
                        deadline,
                    );
                }
            }
            return Ok(ApplyResult::Refused {
                reason: "The selected turn can no longer be steered.".into(),
            });
        }
        if action.id == crate::conversation::ACTION_WITHDRAW_MESSAGE {
            return self.withdraw_message(&action.payload, deadline);
        }
        if action.id == crate::conversation::ACTION_CANCEL_TURN {
            return self.cancel_turn(&action.payload, deadline);
        }
        if action.id == ACTION_RESOLVE_REQUEST && self.id == "codex" {
            if !self.pending_request.as_ref().is_some_and(|pending| {
                action.payload["requestId"] == pending.id
                    && pending.metadata.answerable == Some(true)
            }) {
                return Ok(ApplyResult::Refused {
                    reason: "Codex no longer offers this request. Refresh or answer at the Mac."
                        .into(),
                });
            }
            return crate::observer::codex::submit_answer(
                &self.home,
                &self.session,
                &action.payload,
                deadline,
            );
        }
        if action.id == ACTION_RESOLVE_REQUEST && action.payload.get("answers").is_some() {
            return self.answer_structured_questions(&action.payload, deadline);
        }
        if action.id == ACTION_RESOLVE_REQUEST && self.id == "claude" {
            if let Some(result) = self.answer_dialog(&action.payload, deadline)? {
                return Ok(result);
            }
        }
        if action.id == ACTION_RESOLVE_REQUEST
            && self
                .pending_request
                .as_ref()
                .is_some_and(|r| r.questions.len() > 1)
        {
            return Ok(ApplyResult::Refused {
                reason: "this request requires one answer per question".into(),
            });
        }
        let semantic_choice;
        let text = match action.id.as_str() {
            ACTION_SEND_MESSAGE
                if (self.source.is_some() || matches!(self.id, "codex" | "cursor"))
                    && self.pending_request.is_none()
                    && (self.bridge_version.is_some()
                        || (!self.tool_running && !self.turn_open)) =>
            {
                action.payload.get("text").and_then(Value::as_str)
            }
            ACTION_RESOLVE_REQUEST
                if self.source.is_some()
                    && self
                        .pending_request
                        .as_ref()
                        .map(|request| request.id.as_str())
                        == action
                            .payload
                            .get("requestId")
                            .or_else(|| action.payload.get("request_id"))
                            .and_then(Value::as_str) =>
            {
                if let Some(option_id) = action.payload.get("optionId").and_then(Value::as_str) {
                    if self.id != "claude"
                        || action.payload.get("text").is_some()
                        || action.payload.get("form").is_some()
                    {
                        return Ok(ApplyResult::Refused {
                            reason: "this connector cannot apply the selected request option"
                                .into(),
                        });
                    }
                    semantic_choice = self
                        .pending_request
                        .as_ref()
                        .filter(|request| {
                            request.bridge_call && request.request_type == RequestType::Permission
                        })
                        .and_then(|request| {
                            request
                                .choices
                                .iter()
                                .find(|label| permission_option_id(label) == Some(option_id))
                        })
                        .cloned();
                    semantic_choice.as_deref()
                } else {
                    action.payload.get("choice").and_then(Value::as_str)
                }
            }
            _ => {
                return Ok(ApplyResult::Refused {
                    reason: "action is not currently available".to_owned(),
                })
            }
        };
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            return Ok(ApplyResult::Refused {
                reason: "action payload is empty".to_owned(),
            });
        };
        // Pushed state can become stale while the operation is in flight, so
        // validate the live session immediately before affecting the kernel.
        let started = Instant::now();
        let remaining = || {
            deadline
                .checked_sub(started.elapsed())
                .filter(|remaining| !remaining.is_zero())
                .ok_or_else(|| anyhow::anyhow!("connector action deadline exceeded"))
        };
        if self.id == "claude" && self.bridge_version.is_some() {
            let mut payload = serde_json::Map::new();
            let command = if action.id == ACTION_SEND_MESSAGE {
                // Commands run only from the engine's own idle prompt box.
                (!text.trim_start().starts_with(['/', '!'])).then(|| {
                    payload.insert("text".to_owned(), Value::from(text));
                    if let Some(item) = action.payload.get("itemId").and_then(Value::as_str) {
                        payload.insert("prompt_id".to_owned(), item.into());
                        if self.bridge_queue_lifecycle {
                            payload.insert("queue_lifecycle".to_owned(), true.into());
                        }
                    }
                    "submit_prompt"
                })
            } else {
                match self.pending_request.as_ref() {
                    // The bridge answers a question by its call id, so the
                    // answer cannot land on another prompt and need not be
                    // one of the offered labels: free text and comma-joined
                    // multi-select answers are the tool's own. Multi-question
                    // requests require the structured answer map handled above.
                    Some(request)
                        if request.request_type == RequestType::Question
                            && !request.prompt.is_empty()
                            && (request.questions.len() == 1 || !request.prompt.contains('\n')) =>
                    {
                        payload.insert("tool_use_id".to_owned(), Value::from(request.id.clone()));
                        payload.insert(
                            "answers".to_owned(),
                            serde_json::json!({ request.prompt.clone(): text }),
                        );
                        Some("answer_question")
                    }
                    // A permission the bridge announced is answered by its
                    // call id with the two decisions the bridge can carry
                    // out. A label that also writes a rule ("Yes, and don't
                    // ask again") is the dialog's own and stays on the key path.
                    Some(request)
                        if request.request_type == RequestType::Permission
                            && request.bridge_call =>
                    {
                        bridge_permission_decision(text).map(|decision| {
                            payload
                                .insert("tool_use_id".to_owned(), Value::from(request.id.clone()));
                            payload.insert("decision".to_owned(), Value::from(decision));
                            "answer_permission"
                        })
                    }
                    _ => None,
                }
            };
            if let Some(kind) = command {
                let owned = payload.get("queue_lifecycle") == Some(&Value::Bool(true));
                match self.ask_bridge(kind, payload, remaining()?)? {
                    BridgeAnswer::Queued if owned => return Ok(ApplyResult::HostQueued),
                    BridgeAnswer::Queued => return Ok(ApplyResult::Queued { correlation: None }),
                    BridgeAnswer::Accepted => {
                        if let Some(answered) = (action.id == ACTION_RESOLVE_REQUEST)
                            .then(|| self.pending_request.as_ref().map(|r| r.id.clone()))
                            .flatten()
                        {
                            self.close_request(&answered);
                        }
                        self.screen_can_send = Some(false);
                        self.last_screen_refresh = None;
                        return Ok(ApplyResult::Accepted { correlation: None });
                    }
                    BridgeAnswer::Refused(reason) => return Ok(ApplyResult::Refused { reason }),
                    // Nothing reached the agent, so the terminal is still safe.
                    BridgeAnswer::NotTaken => {
                        self.bridge_version = None;
                        if owned {
                            return Ok(ApplyResult::Refused {
                                reason: "The Claude bridge is no longer live.".into(),
                            });
                        }
                    }
                }
            }
        }
        if action.id == ACTION_SEND_MESSAGE && (self.tool_running || self.turn_open) {
            return Ok(ApplyResult::Refused {
                reason: "agent is working; terminal sending is unavailable".into(),
            });
        }
        let screen = self.current_screen(remaining()?)?;
        if action.id == ACTION_SEND_MESSAGE {
            if !screen.lines().any(|line| is_empty_composer(self.id, line)) {
                return Ok(ApplyResult::Refused {
                    reason: format!("the {} composer is no longer empty", self.id),
                });
            }
            if self.id == "cursor" {
                // Cursor coalesces an Enter arriving in the same input batch
                // as bracketed paste into the paste. Give its input handler
                // a separate event-loop turn before sending the submit key.
                let settle = Duration::from_millis(100);
                if remaining()? <= settle {
                    return Ok(ApplyResult::Refused {
                        reason: "not enough time to submit to Cursor".to_owned(),
                    });
                }
                self.control()?.paste(text, remaining()?)?;
                std::thread::sleep(settle);
                self.control()?.key(&["Enter".to_owned()], remaining()?)?;
                self.turn_open = true;
                self.turn_outcome = None;
            } else {
                self.control()?.submit(text, remaining()?)?;
            }
        } else {
            let key = match self.terminal_choice_key(&screen, text) {
                Ok(key) => key,
                Err(reason) => return Ok(ApplyResult::Refused { reason }),
            };
            self.control()?.key(&[key], remaining()?)?;
            let answered = self
                .pending_request
                .as_ref()
                .expect("checked above")
                .id
                .clone();
            self.close_request(&answered);
        }
        self.screen_can_send = Some(false);
        self.last_screen_refresh = None;
        Ok(ApplyResult::Accepted { correlation: None })
    }
}
