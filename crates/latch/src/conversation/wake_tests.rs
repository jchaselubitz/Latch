//! Wake alerts against a person's identical words, through the real Hub.
use serde_json::json;

use super::super::*;
use super::{is_alert_text, label_cached};
use crate::cli::serve::routes::Grant;

/// The example strings of Overlord's `packages/core/service/inbox-alert.test.ts`.
const DELIVERED: &str = "Overlord inbox alert. A worker delivered. Check your Overlord inbox and decide whether to act or wait.";
const GENERIC: &str = "Overlord inbox alert. Check your Overlord inbox.";
const CODEX: &str = "Overlord inbox alert. A worker delivered. Read the inbox for orchestration orch_1 in mission coo:1566 using your existing coordinator credentials, then decide whether to act or wait.";

struct Idle;
impl Connector for Idle {
    fn detect(&self) -> Detection {
        Detection::Supported(ConnectorIdentity {
            id: "idle".into(),
            version: "1".into(),
        })
    }
    fn poll(&mut self, _: PollBudget) -> anyhow::Result<PollResult> {
        unreachable!("tests apply observations directly")
    }
    fn actions(&self) -> Vec<ActionDescriptor> {
        vec![ActionDescriptor {
            id: ACTION_SEND_MESSAGE.into(),
            required_grant: Grant::Interact,
            enabled: true,
            reason: None,
        }]
    }
    fn apply(&mut self, _: ConnectorAction, _: std::time::Duration) -> anyhow::Result<ApplyResult> {
        unreachable!("tests finish actions directly")
    }
    fn checkpoint_snapshot(&self) -> anyhow::Result<Vec<u8>> {
        Ok(Vec::new())
    }
}

struct Fixture {
    temp: tempfile::TempDir,
    hub: Option<ConversationHub>,
    id: ConversationId,
}
impl Fixture {
    fn new() -> Self {
        let mut fixture = Self {
            temp: tempfile::tempdir().unwrap(),
            hub: None,
            id: ConversationId::new("ses_wake"),
        };
        fixture.open();
        fixture
    }
    fn open(&mut self) {
        self.hub = None;
        let hub = ConversationHub::new(self.temp.path()).unwrap();
        hub.watch(
            self.id.clone(),
            Box::new(Idle),
            ConversationState::starting(None),
        )
        .unwrap();
        self.hub = Some(hub);
    }
    fn hub(&self) -> &ConversationHub {
        self.hub.as_ref().unwrap()
    }
    fn begin(&self, device: Option<&str>, operation: &str, payload: serde_json::Value) {
        let (subscriber, _) = self
            .hub()
            .subscribe_device(
                &self.id,
                Grant::Interact,
                device.map(str::to_owned),
                ResumePosition::default(),
                InitialSnapshot::Full,
            )
            .unwrap();
        let epoch = self.hub().snapshot(&self.id, 0).unwrap().operation_epoch;
        let action = ConnectorAction {
            id: ACTION_SEND_MESSAGE.into(),
            payload,
        };
        assert_eq!(
            self.hub()
                .begin_action(&self.id, subscriber, &epoch, operation.into(), &action)
                .unwrap(),
            OperationOutcome::Started
        );
    }
    fn finish(&self, operation: &str, result: ApplyResult) -> OperationOutcome {
        self.hub()
            .finish_action(&self.id, operation, Ok(result))
            .unwrap()
    }
    fn accept(&self, operation: &str) {
        self.finish(operation, ApplyResult::Accepted { correlation: None });
    }
    fn observe(&self, mutations: Vec<ConnectorMutation>) {
        self.hub().apply_poll(&self.id, mutations).unwrap();
    }
    fn rebuild(&self) {
        self.observe(vec![ConnectorMutation::Rebuild {
            reason: "test".into(),
        }]);
    }
    fn roles(&self) -> Vec<MessageRole> {
        self.hub()
            .snapshot(&self.id, 50)
            .unwrap()
            .items
            .into_iter()
            .map(|item| match item.kind {
                ConversationItemKind::Message { role, .. } => role,
                other => panic!("unexpected item {other:?}"),
            })
            .collect()
    }
}

fn row_at(id: &str, text: &str, created_at: String) -> ConnectorMutation {
    ConnectorMutation::Upsert(ObservedItem {
        parent_subagent_id: None,
        id: ConversationItemId::native(id),
        created_at,
        kind: ConversationItemKind::Message {
            role: MessageRole::User,
            text: text.into(),
            status: MessageStatus::Observed,
        },
    })
}
fn row(id: &str, text: &str) -> ConnectorMutation {
    row_at(
        id,
        text,
        crate::time::rfc3339(crate::util::unix_millis() + 5),
    )
}
fn old_row(id: &str, text: &str) -> ConnectorMutation {
    row_at(id, text, "2026-12-01T00:00:00Z".into())
}

#[test]
fn only_a_whole_listed_alert_matches() {
    let cloud = GENERIC.replacen("alert.", "alert (0d5c1f0e-6a0b-4a8e-9b1c-2f3a4b5c6d7e).", 1);
    let cloud_delivered = DELIVERED.replacen("alert.", "alert (wake_1).", 1);
    for text in [DELIVERED, GENERIC, CODEX, &cloud, &cloud_delivered] {
        assert!(is_alert_text(text), "{text}");
        assert!(is_alert_text(&format!("\n  {text} \n")), "{text}");
        for changed in [
            format!("{text} Also fix the build."),
            format!("What does \"{text}\" mean?"),
            format!("> {text}"),
            text.to_lowercase(),
            text.trim_end_matches('.').to_owned(),
            text.replacen(". ", ".  ", 1),
        ] {
            assert!(!is_alert_text(&changed), "{changed}");
        }
    }
    for text in [
        "",
        "Overlord inbox alert",
        "Overlord inbox alert.",
        "Overlord inbox alert (). Check your Overlord inbox.",
        "Overlord inbox alert (-wake). Check your Overlord inbox.",
        "Overlord inbox alert (a b). Check your Overlord inbox.",
        &CODEX.replace("orch_1", ""),
        &CODEX.replace("orch_1", "orch 1"),
        &CODEX.replace("orch_1", &"a".repeat(129)),
        &CODEX.replacen("alert.", "alert (wake_1).", 1),
    ] {
        assert!(!is_alert_text(text), "{text}");
    }
    assert!(is_alert_text(&CODEX.replace("orch_1", &"a".repeat(128))));
}

#[test]
fn an_admitted_alert_is_a_wake_from_submission_to_transcript() {
    for (operation, payload) in [
        (
            "any",
            json!({"text": "a future alert", "origin": "wake_alert"}),
        ),
        ("overlord-inbox-1", json!({"text": DELIVERED})),
        ("overlord-inbox-2", json!({"text": CODEX})),
    ] {
        let fixture = Fixture::new();
        let text = payload["text"].as_str().unwrap().to_owned();
        fixture.begin(None, operation, payload);
        fixture.accept(operation);
        assert_eq!(fixture.roles(), [MessageRole::Wake]);
        fixture.observe(vec![row("source", &text)]);
        assert_eq!(fixture.roles(), [MessageRole::Wake]);
        // The source is read again: the receipt still names the row.
        fixture.rebuild();
        fixture.observe(vec![row("source", &text)]);
        assert_eq!(fixture.roles(), [MessageRole::Wake]);
    }
}

#[test]
fn a_persons_identical_words_stay_theirs() {
    let mut fixture = Fixture::new();
    // From a phone, whatever it claims.
    fixture.begin(
        Some("phone"),
        "overlord-inbox-9",
        json!({"text": DELIVERED, "origin": "wake_alert"}),
    );
    fixture.accept("overlord-inbox-9");
    fixture.observe(vec![row("phone-row", DELIVERED)]);
    // From another client on this Mac that claims nothing.
    fixture.begin(None, "local", json!({"text": DELIVERED}));
    fixture.accept("local");
    fixture.observe(vec![row("local-row", DELIVERED)]);
    // Typed at the terminal, so Latch holds no receipt for it.
    fixture.observe(vec![row("typed-row", DELIVERED)]);
    // Overlord's id with other words is not an alert.
    fixture.begin(None, "overlord-inbox-3", json!({"text": "hello"}));
    fixture.accept("overlord-inbox-3");
    fixture.observe(vec![row("hello-row", "hello")]);
    let user = vec![MessageRole::User; 4];
    assert_eq!(fixture.roles(), user);

    // A reload keeps every label, and so does reading the source again once
    // the receipts have expired and the rows are older than any receipt.
    fixture.open();
    assert_eq!(fixture.roles(), user);
    fixture.hub().forget_operations(&fixture.id);
    fixture.open();
    fixture.rebuild();
    fixture.observe(vec![
        old_row("phone-row", DELIVERED),
        old_row("local-row", DELIVERED),
        old_row("typed-row", DELIVERED),
        old_row("hello-row", "hello"),
    ]);
    assert_eq!(fixture.roles(), user);
}

#[test]
fn equal_texts_from_a_person_and_an_alert_keep_their_own_labels() {
    let fixture = Fixture::new();
    fixture.begin(Some("phone"), "mine", json!({"text": GENERIC}));
    fixture.accept("mine");
    fixture.begin(None, "overlord-inbox-1", json!({"text": GENERIC}));
    fixture.accept("overlord-inbox-1");
    let expected = [MessageRole::User, MessageRole::Wake];
    assert_eq!(fixture.roles(), expected);
    fixture.observe(vec![row("one", GENERIC), row("two", GENERIC)]);
    assert_eq!(fixture.roles(), expected);
    fixture.rebuild();
    fixture.observe(vec![row("one", GENERIC), row("two", GENERIC)]);
    assert_eq!(fixture.roles(), expected);
}

#[test]
fn history_older_than_any_receipt_is_decided_by_text() {
    let fixture = Fixture::new();
    fixture.observe(vec![
        old_row("alert", CODEX),
        old_row("quote", &format!("What is this? {CODEX}")),
        row_at("undated", GENERIC, "now".into()),
    ]);
    assert_eq!(
        fixture.roles(),
        [MessageRole::Wake, MessageRole::User, MessageRole::Wake]
    );
}

#[test]
fn an_alert_without_a_settled_outcome_claims_only_its_own_row() {
    let mut fixture = Fixture::new();
    fixture.begin(None, "overlord-inbox-1", json!({"text": GENERIC}));
    // The gateway stopped before the agent answered; the receipt is ambiguous.
    fixture.open();
    assert!(fixture.roles().is_empty());
    fixture.observe(vec![row("sent", GENERIC), row("typed", GENERIC)]);
    assert_eq!(fixture.roles(), [MessageRole::Wake, MessageRole::User]);
    fixture.open();
    assert_eq!(fixture.roles(), [MessageRole::Wake, MessageRole::User]);
}

#[test]
fn a_queued_alert_appears_only_once_it_leaves_for_the_agent() {
    let fixture = Fixture::new();
    let update = |item: &ConversationItemId, delivery| ConnectorMutation::QueueUpdate {
        item_id: item.clone(),
        delivery,
    };
    let queue = |operation: &str| {
        fixture.begin(None, operation, json!({"text": CODEX}));
        match fixture.finish(operation, ApplyResult::HostQueued) {
            OperationOutcome::Queued {
                correlation: Some(item),
            } => item,
            other => panic!("expected a queued alert, got {other:?}"),
        }
    };
    let delivered = queue("overlord-inbox-1");
    let refused = queue("overlord-inbox-2");
    assert!(fixture.roles().is_empty());
    fixture.observe(vec![update(&delivered, QueueDelivery::HandoffPending)]);
    assert_eq!(fixture.roles(), [MessageRole::Wake]);
    fixture.observe(vec![
        update(
            &delivered,
            QueueDelivery::Delivered {
                source_item_id: ConversationItemId::native("source"),
            },
        ),
        row("source", CODEX),
        update(&refused, QueueDelivery::HandoffPending),
    ]);
    assert_eq!(fixture.roles(), [MessageRole::Wake, MessageRole::Wake]);
    fixture.observe(vec![update(
        &refused,
        QueueDelivery::Refused {
            reason: "closed".into(),
        },
    )]);
    assert_eq!(fixture.roles(), [MessageRole::Wake]);
}

#[test]
fn a_cache_from_before_labels_is_labelled_by_text() {
    let item = |text: &str, parent: Option<&str>| ObservedItem {
        parent_subagent_id: parent.map(ConversationItemId::native),
        ..match row("row", text) {
            ConnectorMutation::Upsert(item) => item,
            _ => unreachable!(),
        }
    };
    let role = |item: &ObservedItem| match &item.kind {
        ConversationItemKind::Message { role, .. } => role.clone(),
        _ => unreachable!(),
    };
    let mut projection = Projection::new(
        OperationEpoch::new("epoch"),
        ConversationState::starting(None),
    );
    projection
        .apply_connector(ConnectorMutation::Upsert(item(DELIVERED, None)))
        .unwrap();
    let mut snapshot = projection.snapshot(10);
    let mut journal = [
        ConnectorMutation::Upsert(item(CODEX, None)),
        ConnectorMutation::Upsert(item("hello", None)),
        ConnectorMutation::Upsert(item(CODEX, Some("agent"))),
    ];
    label_cached(&mut snapshot, &mut journal.iter_mut());
    assert!(matches!(
        &snapshot.items[0].kind,
        ConversationItemKind::Message {
            role: MessageRole::Wake,
            ..
        }
    ));
    let roles: Vec<_> = journal
        .iter()
        .map(|mutation| match mutation {
            ConnectorMutation::Upsert(item) => role(item),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        roles,
        [MessageRole::Wake, MessageRole::User, MessageRole::User]
    );
}

#[test]
fn a_row_recorded_before_its_receipt_settles_is_shown_once() {
    for (device, text, role) in [
        (None, DELIVERED, MessageRole::Wake),
        (Some("phone"), DELIVERED, MessageRole::User),
        (Some("phone"), "hello", MessageRole::User),
    ] {
        let mut fixture = Fixture::new();
        fixture.begin(device, "overlord-inbox-1", json!({"text": text}));
        fixture.observe(vec![row("early", text)]);
        assert_eq!(
            fixture.finish(
                "overlord-inbox-1",
                ApplyResult::Accepted { correlation: None }
            ),
            OperationOutcome::Accepted {
                correlation: Some(ConversationItemId::native("early"))
            }
        );
        assert_eq!(fixture.roles(), std::slice::from_ref(&role), "{text}");
        // The receipt is spent: the same words again are another message.
        fixture.observe(vec![row("typed", text)]);
        assert_eq!(fixture.roles(), [role.clone(), MessageRole::User], "{text}");
        fixture.open();
        assert_eq!(fixture.roles(), [role, MessageRole::User], "{text}");
    }
}
