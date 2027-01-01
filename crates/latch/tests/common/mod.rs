//! Helpers shared by this crate's integration tests. Every test binary
//! compiles its own copy, so [`serial`] still guards one binary at a time.

// Not every binary uses every helper.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use jsonschema::{Registry, Validator};
use serde_json::{json, Value};

pub const ATTENTION: &str = "https://latch.cooperativ.dev/schemas/attention/v1";

static SERIAL: Mutex<()> = Mutex::new(());

/// Holds this test binary's one-case-at-a-time lock.
pub fn serial() -> MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// `LATCH_E2E_LATCHD_BIN`, or the `latchd` built next to the `latch` binary.
pub fn daemon_binary() -> PathBuf {
    let path = std::env::var_os("LATCH_E2E_LATCHD_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_BIN_EXE_latch"))
                .parent()
                .expect("latch test binary has a parent")
                .join("latchd")
        });
    fs::canonicalize(&path).unwrap_or_else(|error| {
        panic!(
            "latchd binary {} is unavailable: {error}; run `cargo build -p latchd` or set LATCH_E2E_LATCHD_BIN",
            path.display()
        )
    })
}

/// Polls `predicate` every 25 ms until it holds.
pub fn wait_until(predicate: impl FnMut() -> bool, message: &str, within: Duration) {
    wait_until_every(Duration::from_millis(25), predicate, message, within);
}

pub fn wait_until_every(
    poll: Duration,
    mut predicate: impl FnMut() -> bool,
    message: &str,
    within: Duration,
) {
    let deadline = Instant::now() + within;
    while !predicate() {
        assert!(Instant::now() < deadline, "{message}");
        thread::sleep(poll);
    }
}

/// Compiles `target` (a schema `$id`, optionally with a `#` pointer), with
/// every schema in the tree available to `$ref`.
pub fn schema_validator(target: &str) -> Validator {
    let mut registry = Registry::new();
    for directory in ["schemas/attention/v1", "schemas/remote-access/v2"] {
        for entry in fs::read_dir(repo_root().join(directory)).unwrap() {
            let path = entry.unwrap().path();
            let schema: Value = serde_json::from_slice(&fs::read(&path).unwrap())
                .unwrap_or_else(|error| panic!("{path:?}: {error}"));
            let id = schema["$id"].as_str().expect("canonical $id").to_owned();
            registry = registry.add(id, schema).unwrap();
        }
    }
    let registry = registry.prepare().unwrap();
    jsonschema::options()
        .with_registry(&registry)
        .build(&json!({ "$ref": target }))
        .unwrap_or_else(|error| panic!("{target}: {error}"))
}

/// The validator for `attention-{name}.schema.json`.
pub fn attention_validator(name: &str) -> Validator {
    schema_validator(&format!("{ATTENTION}/attention-{name}.schema.json"))
}

pub fn errors(validator: &Validator, value: &Value) -> Vec<String> {
    validator
        .iter_errors(value)
        .map(|error| format!("{}: {error}", error.instance_path()))
        .collect()
}

/// Asserts that `value` satisfies `validator`; `what` names it in a failure.
pub fn assert_matches(validator: &Validator, value: &Value, what: &str) {
    let errors = errors(validator, value);
    assert!(errors.is_empty(), "{what}: {errors:#?}\n{value:#}");
}

/// Validates `value` against `schema` (`attention-list`, or a `$defs`
/// pointer such as `attention-incident.schema.json#/$defs/AttentionCoverage`).
pub fn assert_valid(schema: &str, value: &Value) {
    let target = if schema.contains('#') {
        format!("{ATTENTION}/{schema}")
    } else {
        format!("{ATTENTION}/{schema}.schema.json")
    };
    let errors = errors(&schema_validator(&target), value);
    assert!(errors.is_empty(), "{schema}: {errors:?}\n{value}");
}
