//! Claude's stop, model, attachment and handback signals (coo:1567.qzza). The
//! `interrupt` fixture's field shapes were captured from Claude Code 2.1.353.
use super::*;
use crate::conversation::{
    InterruptReason, InterruptRequester, TurnInterruption, TurnOutcome, ACTION_CANCEL_TURN,
};

fn fixture(file: &str) -> Vec<Value> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/conversation/claude/activity/interrupt")
        .join(file);
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn connector() -> JsonlConnector {
    JsonlConnector::fixture("claude", PathBuf::from("/nonexistent/s.jsonl"))
}

fn feed(connector: &mut JsonlConnector, record: &Value) -> Vec<ConnectorMutation> {
    let event = record["type"].as_str().unwrap_or_default().to_owned();
    connector.claude_record(record.as_object().unwrap(), &event, 1)
}

fn bridge(event: &str, at: &str, extra: Value) -> Value {
    let mut record = serde_json::json!({
        "hook_event_name": crate::observer::CLAUDE_BRIDGE_EVENT,
        "latch_observer_version": 6,
        "bridge_version": 8,
        "bridge_event": event,
        "timestamp": at,
    });
    for (key, value) in extra.as_object().unwrap() {
        record[key] = value.clone();
    }
    record
}

fn interrupt(source: &str, reason: &str, at: &str) -> Value {
    serde_json::json!({
        "hook_event_name": "Interrupt", "source": source, "reason": reason,
        "timestamp": at, "latch_observer_version": 6,
    })
}

fn stopped(requester: InterruptRequester, reason: InterruptReason) -> Option<TurnInterruption> {
    Some(TurnInterruption {
        requester,
        reason: Some(reason),
    })
}

fn messages(mutations: &[ConnectorMutation]) -> Vec<(String, String)> {
    mutations
        .iter()
        .filter_map(|mutation| match mutation {
            ConnectorMutation::Upsert(ObservedItem {
                id,
                kind: ConversationItemKind::Message { text, .. },
                ..
            }) => Some((id.as_str().to_owned(), text.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn each_interrupt_names_who_stopped_the_turn_and_how() {
    let expected = [
        (InterruptRequester::Terminal, InterruptReason::Stop),
        (InterruptRequester::Client, InterruptReason::Stop),
        (InterruptRequester::System, InterruptReason::Other),
        (InterruptRequester::Session, InterruptReason::Stop),
        (
            InterruptRequester::Terminal,
            InterruptReason::PermissionDenied,
        ),
        (InterruptRequester::Terminal, InterruptReason::Rewind),
    ];
    let records = fixture("hooks.jsonl");
    assert_eq!(records.len(), expected.len());
    for (record, (requester, reason)) in records.iter().zip(expected) {
        let mut connector = connector();
        connector.turn_open = true;
        feed(&mut connector, record);
        let state = connector.state();
        assert_eq!(state.phase, ConversationPhase::Idle);
        assert_eq!(state.turn_outcome, Some(TurnOutcome::Aborted));
        assert_eq!(state.turn_interruption, stopped(requester, reason));
    }
}

/// Hooks are read ahead of the transcript, and Claude files a row of its own
/// under the person after a stop. Neither may leave the turn looking open.
#[test]
fn without_a_bridge_an_interrupt_closes_the_turn_its_prompt_opened() {
    for hooks_first in [true, false] {
        let mut connector = connector();
        connector.hook_observer_version = Some(6);
        let hook = fixture("hooks.jsonl")[0].clone();
        let mut hook_after = hook.clone();
        hook_after["timestamp"] = Value::from("2026-12-20T09:12:49.742Z");
        if hooks_first {
            feed(&mut connector, &hook_after);
        }
        for row in fixture("transcript.jsonl") {
            feed(&mut connector, &row);
        }
        if !hooks_first {
            assert_eq!(connector.state().phase, ConversationPhase::Working);
            feed(&mut connector, &hook_after);
        }
        let state = connector.state();
        assert_eq!(state.phase, ConversationPhase::Idle, "{hooks_first}");
        assert_eq!(
            state.turn_interruption,
            stopped(InterruptRequester::Terminal, InterruptReason::Stop)
        );
    }
}

/// Claude reports a stop made through Latch as `system`. The two records of
/// it are written within milliseconds, in either order.
#[test]
fn a_stop_through_latch_names_the_side_that_asked_in_either_order() {
    for (name, requester) in [
        ("phone", InterruptRequester::Phone),
        ("overlord", InterruptRequester::Overlord),
        ("local", InterruptRequester::Local),
    ] {
        let close = bridge(
            "turn.complete",
            "2026-12-20T09:00:05.004Z",
            serde_json::json!({"turn_id": "t1", "reason": "aborted", "stopped_by": name}),
        );
        let hook = interrupt("system", "other", "2026-12-20T09:00:05.000Z");
        for order in [vec![&hook, &close], vec![&close, &hook], vec![&close]] {
            let mut connector = connector();
            feed(
                &mut connector,
                &bridge("hello", "2026-12-20T09:00:00.000Z", serde_json::json!({})),
            );
            feed(
                &mut connector,
                &bridge(
                    "turn.start",
                    "2026-12-20T09:00:01.000Z",
                    serde_json::json!({"turn_id": "t1"}),
                ),
            );
            for record in order {
                feed(&mut connector, record);
            }
            assert_eq!(
                connector.state().turn_interruption,
                stopped(requester, InterruptReason::Stop)
            );
        }
    }
}

#[test]
fn a_person_who_stopped_first_is_named_before_latch_and_an_unknown_name_is_not() {
    let mut connector = connector();
    let start = |id: &str, at: &str| bridge("turn.start", at, serde_json::json!({"turn_id": id}));
    let close = |id: &str, at: &str, by: &str| {
        bridge(
            "turn.complete",
            at,
            serde_json::json!({"turn_id": id, "reason": "aborted", "stopped_by": by}),
        )
    };
    feed(
        &mut connector,
        &bridge("hello", "2026-12-20T09:00:00.000Z", serde_json::json!({})),
    );
    feed(&mut connector, &start("t1", "2026-12-20T09:00:01.000Z"));
    let mut esc = interrupt("user", "stop", "2026-12-20T09:00:05.000Z");
    esc["via"] = Value::from("terminal");
    feed(&mut connector, &esc);
    feed(
        &mut connector,
        &close("t1", "2026-12-20T09:00:05.004Z", "phone"),
    );
    assert_eq!(
        connector.state().turn_interruption.unwrap().requester,
        InterruptRequester::Terminal
    );

    // Nothing of the last stop carries over.
    feed(&mut connector, &start("t2", "2026-12-20T09:01:01.000Z"));
    assert_eq!(connector.state().turn_interruption, None);
    feed(
        &mut connector,
        &close("t2", "2026-12-20T09:01:05.000Z", "somebody"),
    );
    let state = connector.state();
    assert_eq!(state.turn_outcome, Some(TurnOutcome::Aborted));
    assert_eq!(state.turn_interruption, None);
}

#[test]
fn a_late_or_idle_interrupt_does_not_stop_another_turn() {
    let mut connector = connector();
    for record in [
        bridge("hello", "2026-12-20T09:00:00.000Z", serde_json::json!({})),
        bridge(
            "turn.start",
            "2026-12-20T09:00:06.000Z",
            serde_json::json!({"turn_id": "t2"}),
        ),
        // The stop of the turn before, written after this one began.
        interrupt("user", "stop", "2026-12-20T09:00:05.900Z"),
    ] {
        feed(&mut connector, &record);
    }
    assert_eq!(connector.state().phase, ConversationPhase::Working);

    feed(
        &mut connector,
        &bridge(
            "turn.complete",
            "2026-12-20T09:00:09.000Z",
            serde_json::json!({"turn_id": "t2", "reason": "answer"}),
        ),
    );
    // Rewinding a finished conversation stops nothing.
    feed(
        &mut connector,
        &interrupt("user", "rewind", "2026-12-20T09:00:20.000Z"),
    );
    let state = connector.state();
    assert_eq!(state.turn_outcome, Some(TurnOutcome::Answer));
    assert_eq!(state.turn_interruption, None);
}

#[test]
fn who_stopped_the_turn_survives_a_checkpoint() {
    let mut connector = connector();
    connector.turn_open = true;
    feed(&mut connector, &fixture("hooks.jsonl")[0]);
    let mut restored = self::connector();
    restored.restore_runtime(connector.runtime_checkpoint());
    assert_eq!(restored.state(), connector.state());
    assert!(restored.state().turn_interruption.is_some());
}

#[test]
fn a_stop_hands_the_bridge_only_a_requester_it_knows() {
    let temp = tempfile::tempdir().unwrap();
    for (given, sent) in [("overlord", Some("overlord")), ("terminal", None)] {
        let mut connector = super::tests::bridged_connector(temp.path());
        connector.turn_open = true;
        let module = super::tests::answer_next_bridge_command(&connector, "accepted");
        let action = ConnectorAction {
            id: ACTION_CANCEL_TURN.to_owned(),
            payload: serde_json::json!({ "requester": given }),
        };
        connector.apply(action, Duration::from_secs(5)).unwrap();
        let command = module.join().unwrap();
        assert_eq!(command["kind"], "abort_turn");
        assert_eq!(command["requester"].as_str(), sent);
    }
}

#[test]
fn without_a_bridge_the_context_comes_from_the_hooks_window_and_the_transcript() {
    let mut connector = connector();
    assert_eq!(connector.state().usage, None);
    feed(&mut connector, &fixture("hooks.jsonl")[0]);
    let state = connector.state();
    assert_eq!(state.model.as_deref(), Some("claude-opus-5-5"));
    let usage = state.usage.unwrap();
    assert_eq!(usage.context_window, Some(1_000_000));
    assert_eq!(usage.context_percent, None, "a window alone fills no meter");

    // A subagent's window is its own.
    let mut nested = fixture("hooks.jsonl")[0].clone();
    nested["hook_event_name"] = Value::from("SubagentStop");
    nested["agent_id"] = Value::from("a1");
    nested["context_window"]["context_window_size"] = Value::from(200_000);
    feed(&mut connector, &nested);

    for row in fixture("transcript.jsonl") {
        feed(&mut connector, &row);
    }
    let usage = connector.state().usage.unwrap();
    assert_eq!(usage.context_tokens, Some(250_000));
    assert_eq!(usage.context_window, Some(1_000_000));
    assert_eq!(usage.context_percent, Some(25));

    // A live bridge's own figures win.
    feed(
        &mut connector,
        &bridge("hello", "2026-12-20T09:20:00.000Z", serde_json::json!({})),
    );
    feed(
        &mut connector,
        &bridge(
            "session.usage",
            "2026-12-20T09:20:01.000Z",
            serde_json::json!({"context_tokens": 600_000, "context_window": 1_000_000, "context_percent": 60}),
        ),
    );
    assert_eq!(connector.state().usage.unwrap().context_percent, Some(60));
}

#[test]
fn a_prompts_files_join_its_own_message_by_kind_and_never_by_path() {
    let hook = serde_json::json!({
        "hook_event_name": "UserPromptSubmit",
        "prompt_id": "94139487-f8be-48ca-b4a9-7ba3ece50a06",
        "attachments": [
            {"type": "image", "media_type": "image/png", "file_path": "/Users/someone/secret.png"},
            {"type": "document", "media_type": "application/pdf"},
            {"type": "document", "media_type": "../../etc/passwd"},
        ],
    });
    let row = fixture("transcript.jsonl")[0].clone();

    let mut connector = connector();
    assert!(
        feed(&mut connector, &hook).is_empty(),
        "the hook makes no message"
    );
    assert_eq!(
        messages(&feed(&mut connector, &row))[0].1,
        "look at this\n\nAttached files:\n- image (PNG)\n- document (PDF)\n- document"
    );

    // Claude before 2.1.348 sends no attachments: the row's own blocks say.
    let mut connector = self::connector();
    assert_eq!(
        messages(&feed(&mut connector, &row))[0].1,
        "look at this\n\nAttached file: image (PNG)"
    );

    // An image on its own is still a message.
    let mut bare = row.clone();
    bare["message"]["content"].as_array_mut().unwrap().remove(0);
    let mut connector = self::connector();
    assert_eq!(
        messages(&feed(&mut connector, &bare))[0].1,
        "Attached file: image (PNG)"
    );
}

/// A finished subagent's thread ends in the report it gave its parent.
#[test]
fn a_handback_is_the_threads_last_message_once_per_run() {
    const AGENT: &str = "a1b2c3";
    let report = |text: &str| {
        serde_json::json!({
            "type": "assistant", "uuid": "r2", "timestamp": "2026-12-20T09:00:04.000Z",
            "message": {"content": [{"type": "tool_use", "id": "c2", "name": "SubagentHandback",
                "input": {"message": text}}]},
        })
    };
    let bash = serde_json::json!({
        "type": "assistant", "uuid": "r1", "timestamp": "2026-12-20T09:00:03.000Z",
        "message": {"content": [{"type": "tool_use", "id": "c1", "name": "Bash", "input": {"command": "ls"}}]},
    });
    // 2.1.353 repeats the handback in the hook; earlier the hook had only the
    // closing words. Without a handback the closing words are the report.
    for (rows, hook_text, shown) in [
        (
            vec![bash.clone(), report("Two files.")],
            "Two files.",
            "Two files.",
        ),
        (
            vec![bash.clone(), report("Two files.")],
            "Done.",
            "Two files.",
        ),
        (vec![bash.clone()], "Two files.", "Two files."),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("s.jsonl");
        fs::write(&source, "").unwrap();
        let dir = temp.path().join("s/subagents");
        fs::create_dir_all(&dir).unwrap();
        let lines: String = rows.iter().map(|row| format!("{row}\n")).collect();
        fs::write(dir.join(format!("agent-{AGENT}.jsonl")), lines).unwrap();

        let mut connector = JsonlConnector::fixture("claude", source);
        let mut mutations = Vec::new();
        for (event, text) in [("SubagentStart", ""), ("SubagentStop", hook_text)] {
            mutations.extend(feed(
                &mut connector,
                &serde_json::json!({
                    "hook_event_name": event, "agent_id": AGENT, "agent_type": "Explore",
                    "last_assistant_message": text, "timestamp": "2026-12-20T09:00:05Z",
                }),
            ));
        }
        let budget = || PollBudget {
            max_records: 64,
            max_bytes: 1024 * 1024,
            deadline: Duration::from_secs(5),
        };
        for _ in 0..4 {
            mutations.extend(connector.poll(budget()).unwrap().mutations);
        }
        let under_agent: Vec<_> = mutations
            .iter()
            .filter_map(|mutation| match mutation {
                ConnectorMutation::Upsert(item) if item.parent_subagent_id.is_some() => Some(item),
                _ => None,
            })
            .collect();
        assert!(matches!(
            under_agent[0].kind,
            ConversationItemKind::Tool { .. }
        ));
        assert_eq!(
            messages(&mutations),
            vec![(format!("subagent:{AGENT}:report:0"), shown.to_owned())]
        );
        assert!(
            !under_agent.iter().any(|item| matches!(&item.kind,
                ConversationItemKind::Tool { name, .. } if name == "SubagentHandback")),
            "the report is not also shown as a call"
        );

        // Resumed by a message, it reports again, after its first report.
        let mut again = Vec::new();
        for (event, text) in [("SubagentStart", ""), ("SubagentStop", "Three now.")] {
            again.extend(feed(
                &mut connector,
                &serde_json::json!({
                    "hook_event_name": event, "agent_id": AGENT, "agent_type": "Explore",
                    "last_assistant_message": text, "timestamp": "2026-12-20T09:01:05Z",
                }),
            ));
        }
        again.extend(connector.poll(budget()).unwrap().mutations);
        assert_eq!(
            messages(&again),
            vec![(
                format!("subagent:{AGENT}:report:1"),
                "Three now.".to_owned()
            )]
        );
    }
}
