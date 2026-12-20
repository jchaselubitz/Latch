use super::*;
use crate::conversation::{ConversationActivity as Activity, TurnOutcome};

fn replay(path: &str) -> (Vec<ObservedItem>, Vec<ConversationState>) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures/conversation/codex")
        .join(path);
    let mut connector = JsonlConnector::fixture("codex", path);
    let mut items = Vec::new();
    let mut states = Vec::new();
    loop {
        let batch = connector
            .poll(PollBudget {
                max_records: 1,
                max_bytes: 256 * 1024,
                deadline: Duration::from_secs(1),
            })
            .unwrap();
        for change in batch.mutations {
            match change {
                ConnectorMutation::Upsert(item) => items.push(item),
                ConnectorMutation::State(state) => states.push(state),
                _ => {}
            }
        }
        if !batch.has_more_source_work {
            break;
        }
    }
    (items, states)
}

#[test]
fn captured_approval_clients_project_live_turns_and_the_command_lifecycle() {
    for path in [
        "app-server/command-approval.owner-client.jsonl",
        "app-server/command-approval.second-client.jsonl",
    ] {
        let (items, states) = replay(path);
        let tools: Vec<_> = items
            .iter()
            .filter_map(|item| match &item.kind {
                ConversationItemKind::Tool {
                    name,
                    summary,
                    status,
                    ..
                } if name == "exec_command" => {
                    assert!(summary.contains("touch probe-file.txt") && summary.contains("/work"));
                    Some((&item.id, status))
                }
                _ => None,
            })
            .collect();
        assert_eq!(tools.len(), 2);
        assert_eq!(tools[0], (tools[1].0, &ToolStatus::Running));
        assert_eq!(tools[1].1, &ToolStatus::Failed);
        assert!(items.iter().any(|item| matches!(
            item.kind,
            ConversationItemKind::Message {
                role: MessageRole::User,
                ..
            }
        )));
        assert!(states
            .iter()
            .any(|state| state.phase == ConversationPhase::Working));
        assert_eq!(states.last().unwrap().phase, ConversationPhase::Idle);
        assert_eq!(
            states.last().unwrap().turn_outcome,
            Some(TurnOutcome::Answer)
        );
    }
}

#[test]
fn rich_live_activity_links_file_diffs_and_keeps_child_messages_nested() {
    let (items, states) = replay("app-server/rich-activity.jsonl");
    let named = |id: &'static str| items.iter().filter(move |item| item.id.as_str() == id);
    assert!(matches!(&named("command").next_back().unwrap().kind,
        ConversationItemKind::Tool { summary, status: ToolStatus::Succeeded, .. }
            if summary.contains("exit 0") && summary.contains("sample output")));
    assert!(matches!(
        &named("generation").next_back().unwrap().kind,
        ConversationItemKind::Tool {
            status: ToolStatus::Failed,
            ..
        }
    ));
    assert!(matches!(&named("reason").next_back().unwrap().kind,
        ConversationItemKind::Activity(Activity::ReasoningSummary { text }) if text == "Check the file."));
    let diffs: Vec<_> = items.iter().filter(|item| matches!(&item.kind,
        ConversationItemKind::Activity(Activity::FileChange { tool_item_id: Some(tool), diff_summary, .. })
            if tool.as_str() == "patch" && diff_summary.contains("-old\n+new"))).collect();
    assert_eq!(diffs.len(), 2);
    assert_eq!(diffs[0].id, diffs[1].id);
    let child = named("codex:subagent:child").next_back().unwrap();
    assert!(matches!(&child.kind,
        ConversationItemKind::Activity(Activity::Subagent { status, .. }) if status == "completed"));
    assert_eq!(
        named("child-message")
            .next_back()
            .unwrap()
            .parent_subagent_id
            .as_ref(),
        Some(&child.id)
    );
    assert_eq!(
        named("child-tool")
            .next_back()
            .unwrap()
            .parent_subagent_id
            .as_ref(),
        Some(&child.id)
    );
    assert!(items.iter().any(|item| matches!(
        item.kind,
        ConversationItemKind::Activity(Activity::PlanUpdate { .. })
    )));
    assert!(items.iter().any(|item| matches!(&item.kind,
        ConversationItemKind::Activity(Activity::Notice { notice_kind, .. }) if notice_kind == "interrupted")));
    assert_eq!(
        states
            .last()
            .unwrap()
            .usage
            .as_ref()
            .unwrap()
            .context_percent,
        Some(40)
    );
    assert_eq!(states.last().unwrap().phase, ConversationPhase::Idle);
    assert_eq!(
        states.last().unwrap().turn_outcome,
        Some(TurnOutcome::Aborted)
    );
}

#[test]
fn rollout_recovers_completed_activity_and_turn_state_without_setup() {
    let (items, states) = replay("rollout-activity.jsonl");
    let encoded = serde_json::to_string(&items).unwrap();
    assert!(!encoded.contains("never project this"));
    for name in [
        "exec_command",
        "apply_patch",
        "example/lookup",
        "web_search",
        "view_image",
    ] {
        assert!(
            items.iter().any(|item| matches!(&item.kind,
            ConversationItemKind::Tool { name: observed, status, .. }
                if name == observed && *status != ToolStatus::Running)),
            "{name}"
        );
    }
    for kind in ["compaction", "model_reroute", "rate_limit", "interrupted"] {
        assert!(
            items.iter().any(|item| matches!(&item.kind,
            ConversationItemKind::Activity(Activity::Notice { notice_kind, .. })
                if kind == notice_kind)),
            "{kind}"
        );
    }
    assert!(encoded.contains("Read notes"));
    assert!(encoded.contains("Review the notes first."));
    assert!(encoded.contains("codex:subagent:child-1"));
    assert!(states
        .iter()
        .any(|state| state.turn_outcome == Some(TurnOutcome::Aborted)));
    assert!(states
        .iter()
        .any(|state| state.phase == ConversationPhase::Working));
    assert_eq!(states.last().unwrap().phase, ConversationPhase::Idle);
    assert_eq!(
        states
            .last()
            .unwrap()
            .usage
            .as_ref()
            .unwrap()
            .context_percent,
        Some(20)
    );
}

#[test]
fn oversized_codex_rows_keep_items_in_order_across_split_writes() {
    use serde_json::json;
    use std::io::Write;

    for hosted in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("codex.jsonl");
        let row = |item: Value| {
            if hosted {
                json!({"method":"item/completed","params":{"threadId":"fixture","turnId":"turn","item":item}})
            } else {
                json!({"type":"event_msg","payload":{"type":"item_completed","turn_id":"turn","item":item}})
            }
        };
        let prompt = row(json!({"type":if hosted {"userMessage"} else {"UserMessage"},
            "id":"prompt","content":[{"type":"text","text":"before"},
            {"type":"image","url":format!("data:image/png;base64,{}", "INLINE_PRIVATE".repeat(220_000))},
            {"type":"localImage","path":"/private/picture.png"},
            {"type":"text","text":"after"}]})).to_string();
        let command = row(
            json!({"type":if hosted {"commandExecution"} else {"CommandExecution"},
            "id":"command","command":"TOKEN=redact-me echo done","exit_code":0,
            "aggregated_output":"RAW_OUTPUT\n".repeat(300_000)}),
        );
        let next = row(json!({"type":"agentMessage","id":"next","text":"following"}));
        let mut writer = File::create(&source).unwrap();
        writer
            .write_all(&prompt.as_bytes()[..prompt.len() - 7])
            .unwrap();
        let mut connector = JsonlConnector::fixture("codex", source.clone());
        let budget = PollBudget {
            max_records: 1,
            max_bytes: crate::conversation::MAX_CONVERSATION_BATCH_BYTES,
            deadline: Duration::from_secs(1),
        };
        let pending = connector.poll(budget.clone()).unwrap();
        assert_eq!(connector.offset, 0, "an incomplete supported row must wait");
        assert!(!pending.has_more_source_work);
        writeln!(writer, "{}", &prompt[prompt.len() - 7..]).unwrap();
        let prompt_end = writer.stream_position().unwrap();
        writeln!(writer, "{command}\n{next}").unwrap();
        let mut items = Vec::new();
        let mut offsets = Vec::new();
        for _ in 0..5 {
            let batch = connector.poll(budget.clone()).unwrap();
            offsets.push(batch.checkpoint_delta.source_offsets[0].offset);
            items.extend(
                batch
                    .mutations
                    .into_iter()
                    .filter_map(|change| match change {
                        ConnectorMutation::Upsert(item) => Some(item),
                        _ => None,
                    }),
            );
            if !batch.has_more_source_work {
                break;
            }
        }
        assert_eq!(
            offsets,
            [
                prompt_end,
                prompt_end + command.to_string().len() as u64 + 1,
                writer.stream_position().unwrap()
            ]
        );
        assert_eq!(
            items
                .iter()
                .map(|item| item.id.as_str())
                .collect::<Vec<_>>(),
            ["prompt", "command", "next"]
        );
        assert!(
            matches!(&items[0].kind, ConversationItemKind::Message {role: MessageRole::User, text, ..}
            if text == "before\nafter\n\nAttached files:\n- image\n- image")
        );
        assert!(
            matches!(&items[1].kind, ConversationItemKind::Tool {status: ToolStatus::Succeeded, summary, ..}
            if summary.contains("TOKEN=[redacted]") && summary.contains("exit 0"))
        );
        let wire = serde_json::to_string(&items).unwrap();
        for private in [
            "INLINE_PRIVATE",
            "/private/picture.png",
            "RAW_OUTPUT",
            "redact-me",
        ] {
            assert!(!wire.contains(private));
        }
        assert!(connector.poll(budget).unwrap().mutations.is_empty());
    }
}

#[test]
fn oversized_codex_history_recovers_after_malformed_rows_and_hard_cap() {
    use crate::observer::codex::transcript::MAX_CODEX_ROW_BYTES;
    use serde_json::json;
    use std::io::Write;

    let temp = tempfile::tempdir().unwrap();
    let source = temp.path().join("codex.jsonl");
    let row = |id, content| {
        json!({"type":"event_msg","payload":{"type":"item_completed",
        "item":{"type":"UserMessage","id":id,"content":content}}})
    };
    let image = row(
        "image-only",
        json!([{"type":"image","url":"A".repeat(MAX_RECORD_BYTES)}]),
    );
    let unsupported = row(
        "oversized-text",
        json!([{"type":"text","text":"T".repeat(MAX_RECORD_BYTES)}]),
    );
    let fake = row("fragment", json!([{"type":"text","text":"bogus"}]));
    let following = row("following", json!([{"type":"text","text":"seen"}]));
    let mut writer = File::create(&source).unwrap();
    writeln!(writer, "{image}broken\n{unsupported}\n{image}").unwrap();
    let image_end = writer.stream_position().unwrap();
    let chunk = [b'X'; 8192];
    for _ in 0..MAX_CODEX_ROW_BYTES / chunk.len() {
        writer.write_all(&chunk).unwrap();
    }
    writeln!(writer, "{fake}\n{following}").unwrap();

    let mut connector = JsonlConnector::fixture("codex", source.clone());
    let budget = PollBudget {
        max_records: 8,
        max_bytes: crate::conversation::MAX_CONVERSATION_BATCH_BYTES,
        deadline: Duration::from_secs(1),
    };
    let mut ids = Vec::new();
    let mut reads = Vec::new();
    for _ in 0..10 {
        let batch = connector.poll(budget.clone()).unwrap();
        reads.push(connector.last_read_bytes);
        for change in batch.mutations {
            if let ConnectorMutation::Upsert(item) = change {
                if item.id.as_str() == "image-only" {
                    assert!(
                        matches!(&item.kind, ConversationItemKind::Message {text, ..}
                        if text == "Attached file: image")
                    );
                }
                ids.push(item.id);
            }
        }
        if connector.offset == image_end + MAX_CODEX_ROW_BYTES as u64 {
            let saved = connector.checkpoint_snapshot().unwrap();
            connector = JsonlConnector::fixture("codex", source.clone());
            connector.restore_checkpoint(&saved).unwrap();
        }
        if !batch.has_more_source_work {
            break;
        }
    }
    assert_eq!(
        ids.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
        ["image-only", "following"]
    );
    assert_eq!(connector.malformed_records, 3);
    assert_eq!(connector.offset, writer.stream_position().unwrap());
    assert_eq!(reads.iter().copied().max(), Some(MAX_CODEX_ROW_BYTES));
    eprintln!(
        "connector max raw window = {} bytes; read windows = {reads:?}",
        MAX_CODEX_ROW_BYTES
    );
}
