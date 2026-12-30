//! The resolved-state formats and the raw-input walk formats answer different
//! questions.
//!
//! `resolve-state` shows the state after refusing events a server would reject.
//! `hamt`, `deltas` and `timeline` walk the raw input history, so an event that
//! the complete-history resolver refuses still appears there. These tests pin
//! that distinction so a future change to one family does not silently change
//! the other's contract.

use std::process::Command;

const REFUSED: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/refused-events.jsonl"
);

fn run(format: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_rezzy"))
        .args(["-i", REFUSED, "-f", format, "-q"])
        .output()
        .expect("run rezzy");
    assert!(
        output.status.success(),
        "{format}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 JSON output")
}

fn state_holder(json: &str, event_type: &str) -> Option<String> {
    let value = rezzy::JsonValue::parse(json).expect("valid JSON");
    value
        .get("resolved_state")
        .and_then(|v| v.as_array())
        .expect("resolved_state")
        .iter()
        .find(|entry| {
            entry.get("type").and_then(|v| v.as_str()) == Some(event_type)
                && entry.get("state_key").and_then(|v| v.as_str()) == Some("")
        })
        .and_then(|entry| entry.get("event_id").and_then(|v| v.as_str()))
        .map(str::to_owned)
}

#[test]
fn resolve_state_refuses_an_unauthorized_topic() {
    let json = run("resolve-state");
    assert_eq!(
        state_holder(&json, "m.room.topic").as_deref(),
        Some("$topic")
    );
}

#[test]
fn raw_input_formats_still_walk_the_refused_event() {
    let deltas = rezzy::JsonValue::parse(&run("deltas")).expect("valid JSON");
    assert!(
        deltas
            .as_array()
            .expect("deltas array")
            .iter()
            .any(|checkpoint| {
                checkpoint.get("event_id").and_then(|v| v.as_str()) == Some("$bad-topic")
            }),
        "deltas represents raw input events, including refused ones"
    );

    let hamt = rezzy::JsonValue::parse(&run("hamt")).expect("valid JSON");
    assert!(
        hamt.get("roots")
            .and_then(|v| v.as_array())
            .expect("hamt roots")
            .iter()
            .any(|root| { root.get("event_id").and_then(|v| v.as_str()) == Some("$bad-topic") }),
        "hamt represents raw input events, including refused ones"
    );

    let output = Command::new(env!("CARGO_BIN_EXE_rezzy"))
        .args(["-i", REFUSED, "-f", "timeline", "-q"])
        .output()
        .expect("run rezzy timeline");
    assert!(output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("changed room topic to \"bad\""),
        "timeline represents raw input events unless flagged rejected: {stderr}"
    );
}
