//! The attention contract: every example validates, every negative example is
//! refused, and the generated Rust types carry each example without loss.

mod common;

use std::fs;
use std::path::Path;

use common::{errors, repo_root, schema_validator, ATTENTION};
use latch::attention::contract::{
    AttentionCategory, AttentionDestination, AttentionEvent, AttentionEventType,
    AttentionEventsResponse, AttentionHistory, AttentionIncident, AttentionKind, AttentionList,
    AttentionPreferences, AttentionSummaryCode,
};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};

const REMOTE: &str = "https://latch.cooperativ.dev/schemas/remote-access/v2";

fn read(path: &Path) -> Value {
    let text = fs::read_to_string(path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path:?}: {error}"))
}

fn json_files(directory: &str) -> Vec<(String, Value)> {
    let mut files: Vec<_> = fs::read_dir(repo_root().join(directory))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.extension()
                .is_some_and(|extension| extension == "json")
        })
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            (name, read(&path))
        })
        .collect();
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

/// The schema an example belongs to: `event-opened.json` and
/// `event.unknown-type.json` are both checked against attention-event.
fn attention_schema(file: &str) -> String {
    let prefix = file.split(['-', '.']).next().unwrap();
    format!("{ATTENTION}/attention-{prefix}.schema.json")
}

fn examples() -> Vec<(String, Value)> {
    json_files("fixtures/attention/v1")
        .into_iter()
        .filter(|(name, _)| !name.starts_with("remote-"))
        .collect()
}

#[test]
fn every_example_validates() {
    for (name, value) in examples() {
        let errors = errors(&schema_validator(&attention_schema(&name)), &value);
        assert!(errors.is_empty(), "{name}: {errors:#?}");
    }
}

#[test]
fn every_schema_and_event_type_has_an_example() {
    let names: Vec<String> = examples().into_iter().map(|(name, _)| name).collect();
    for schema in json_files("schemas/attention/v1") {
        let prefix = schema
            .0
            .trim_start_matches("attention-")
            .trim_end_matches(".schema.json")
            .to_owned();
        assert!(
            names.iter().any(|name| name.starts_with(&prefix)),
            "no example for {}",
            schema.0
        );
    }
    for kind in ["opened", "updated", "acknowledged", "resolved"] {
        assert!(names.contains(&format!("event-{kind}.json")), "{kind}");
    }
}

#[test]
fn every_negative_example_is_refused() {
    let invalid = json_files("fixtures/attention/v1/invalid");
    assert!(invalid.len() >= 6);
    for (name, value) in invalid {
        assert!(
            !schema_validator(&attention_schema(&name)).is_valid(&value),
            "{name} must not validate"
        );
    }
}

fn round_trips<T: DeserializeOwned + Serialize>(name: &str, value: &Value) -> T {
    let parsed: T =
        serde_json::from_value(value.clone()).unwrap_or_else(|error| panic!("{name}: {error}"));
    assert_eq!(&serde_json::to_value(&parsed).unwrap(), value, "{name}");
    parsed
}

#[test]
fn generated_types_carry_every_example_unchanged() {
    for (name, value) in examples() {
        match name.split(['-', '.']).next().unwrap() {
            "incident" => drop(round_trips::<AttentionIncident>(&name, &value)),
            "event" => drop(round_trips::<AttentionEvent>(&name, &value)),
            "list" => drop(round_trips::<AttentionList>(&name, &value)),
            "history" => drop(round_trips::<AttentionHistory>(&name, &value)),
            "destination" => drop(round_trips::<AttentionDestination>(&name, &value)),
            "preferences" => drop(round_trips::<AttentionPreferences>(&name, &value)),
            "snapshot" => {
                let parsed = round_trips::<AttentionEventsResponse>(&name, &value);
                assert_eq!(
                    matches!(parsed, AttentionEventsResponse::GapSnapshot(_)),
                    value["gap"] == json!(true),
                    "{name}"
                );
            }
            other => panic!("unrecognised example {other}"),
        }
    }
}

/// Compatibility within version 1: a reader keeps working when a newer host
/// adds a field or a category.
#[test]
fn readers_tolerate_newer_values() {
    let mut value = read(&repo_root().join("fixtures/attention/v1/event-opened.json"));
    value["category"] = json!("disk_full");
    value["summary"] = json!("waiting_for_disk");
    value["addedLater"] = json!(1);
    let event: AttentionEvent = serde_json::from_value(value).unwrap();
    assert_eq!(event.category, AttentionCategory::Unknown);
    assert_eq!(event.summary, AttentionSummaryCode::Unknown);
    assert_eq!(event.event_type, AttentionEventType::Opened);

    let mut value = read(&repo_root().join("fixtures/attention/v1/incident-needs-input.json"));
    value["kind"] = json!("disk_prompt");
    let incident: AttentionIncident = serde_json::from_value(value).unwrap();
    assert_eq!(incident.kind, AttentionKind::Unknown);
}

#[test]
fn remote_access_additions_are_optional_and_closed() {
    let sessions = schema_validator(&format!("{REMOTE}/session-list.schema.json"));
    let with = read(&repo_root().join("fixtures/attention/v1/remote-session-list.json"));
    assert!(
        errors(&sessions, &with).is_empty(),
        "{:#?}",
        errors(&sessions, &with)
    );
    let without = read(&repo_root().join("fixtures/remote-access/v2/session-list.json"));
    assert!(sessions.is_valid(&without));
    let mut leaking = with.clone();
    leaking["sessions"][0]["attention"]["screenText"] = json!("Do you trust this folder?");
    assert!(!sessions.is_valid(&leaking));

    let capabilities = schema_validator(&format!("{REMOTE}/gateway-capabilities.schema.json"));
    let mut document = json!({
        "protocolVersion": 2,
        "productVersion": "0",
        "capabilities": {
            "create": true, "openViewer": true, "localAttach": true,
            "cloudAttach": false, "selfUpdate": true, "extensions": []
        },
        "endpoints": { "sessions": true, "terminal": true, "conversation": true },
        "features": { "exclusiveTerminal": true },
        "gatewayInstanceId": "gw-1-1",
        "operationRetentionSeconds": 600
    });
    assert!(capabilities.is_valid(&document));
    document["features"]["attention"] = json!(1);
    assert!(errors(&capabilities, &document).is_empty());
    document["features"]["attention"] = json!(0);
    assert!(!capabilities.is_valid(&document));
}
