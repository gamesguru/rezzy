//! Default-mode selection between exact and approximate state resolution.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

const LOST_BAN: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/ban-then-promotion.jsonl"
);

struct TempFixture(PathBuf);

impl TempFixture {
    fn new(contents: &str) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().join(format!(
            "rezzy-history-{}-{}.jsonl",
            std::process::id(),
            NEXT_ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&path, contents).expect("write fixture");
        Self(path)
    }
}

impl Drop for TempFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn run(path: &Path, extra: &[&str]) -> Output {
    let output = run_raw(path, extra);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn run_raw(path: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_rezzy"))
        .args(["-i"])
        .arg(path)
        .args(["-s", "v2_1", "-f", "resolve-state"])
        .args(extra)
        .output()
        .expect("run rezzy")
}

fn eve(output: &Output) -> Option<String> {
    let json = rezzy::JsonValue::parse(&String::from_utf8(output.stdout.clone()).unwrap()).unwrap();
    let text = |entry: &rezzy::JsonValue, field: &str| {
        entry.get(field).and_then(|v| v.as_str()).map(str::to_owned)
    };
    json.get("resolved_state")
        .and_then(|v| v.as_array())
        .expect("resolved_state array")
        .iter()
        .find(|entry| {
            text(entry, "type").as_deref() == Some("m.room.member")
                && text(entry, "state_key").as_deref() == Some("@eve:z")
        })
        .and_then(|entry| text(entry, "event_id"))
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn approximate_warning(output: &Output) -> bool {
    let warning = stderr(output);
    warning.contains("incomplete")
        && warning.contains("approximate")
        && warning.contains("results may be incorrect")
}

#[test]
fn complete_history_uses_exact_resolution_by_default() {
    let output = run(Path::new(LOST_BAN), &[]);
    assert_eq!(eve(&output).as_deref(), Some("$mod-bans-eve"));
    assert!(!approximate_warning(&output));

    let exact = run(Path::new(LOST_BAN), &["--exact"]);
    assert_eq!(eve(&exact).as_deref(), Some("$mod-bans-eve"));
    assert!(!approximate_warning(&exact));
}

#[test]
fn incomplete_history_keeps_the_approximation_and_warns() {
    let contents = std::fs::read_to_string(LOST_BAN).expect("read lost-ban fixture");
    let incomplete: String = contents
        .lines()
        .filter(|line| !line.contains(r#""event_id":"$levels-alice","#))
        .flat_map(|line| [line, "\n"])
        .collect();
    let fixture = TempFixture::new(&incomplete);

    let output = run(&fixture.0, &[]);
    assert!(approximate_warning(&output));
    assert_eq!(eve(&output).as_deref(), Some("$eve-joins-eve"));

    let exact = run_raw(&fixture.0, &["--exact"]);
    assert!(!exact.status.success());
    let stderr = stderr(&exact);
    assert!(
        stderr.contains("E021_INCOMPLETE_HISTORY"),
        "explicit --exact on incomplete history must fail structurally: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn non_create_event_without_prev_events_is_incomplete() {
    let contents = std::fs::read_to_string(LOST_BAN).expect("read lost-ban fixture");
    let fixture = TempFixture::new(&format!(
        "{contents}{}\n",
        r#"{"event_id":"$cut","type":"m.room.message","sender":"@alice:x","room_id":"!create","depth":20,"origin_server_ts":5000,"content":{},"prev_events":[],"auth_events":["$levels-alice-2"]}"#
    ));

    let output = run(&fixture.0, &[]);
    assert!(approximate_warning(&output));

    let exact = run_raw(&fixture.0, &["--exact"]);
    assert!(!exact.status.success());
    let stderr = stderr(&exact);
    assert!(stderr.contains("E021_INCOMPLETE_HISTORY"), "{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn missing_auth_event_is_incomplete_and_exact_does_not_panic() {
    let contents = std::fs::read_to_string(LOST_BAN).expect("read lost-ban fixture");
    let with_missing_auth: String = contents
        .lines()
        .map(|line| {
            if line.contains(r#""event_id":"$end""#) {
                line.replace(r#""auth_events":["#, r#""auth_events":["$missing-auth","#)
            } else {
                line.to_owned()
            }
        })
        .flat_map(|line| [line, "\n".to_string()])
        .collect();
    let fixture = TempFixture::new(&with_missing_auth);

    let output = run(&fixture.0, &[]);
    assert!(approximate_warning(&output));

    let exact = run_raw(&fixture.0, &["--exact"]);
    assert!(!exact.status.success());
    let stderr = stderr(&exact);
    assert!(
        stderr.contains("E021_INCOMPLETE_HISTORY"),
        "missing auth must be reported as an incomplete history, not a panic: {stderr}"
    );
    assert!(!stderr.contains("panicked"), "{stderr}");
}

#[test]
fn unrelated_incomplete_branch_does_not_downgrade_at_query() {
    let contents = std::fs::read_to_string(LOST_BAN).expect("read lost-ban fixture");
    let mixed = format!(
        "{contents}{}\n",
        r#"{"event_id":"$orphan","type":"m.room.message","sender":"@alice:x","room_id":"!create","depth":100,"origin_server_ts":5000,"content":{},"prev_events":["$missing","$levels-alice-2"],"auth_events":["$levels-alice-2"]}"#
    );
    let fixture = TempFixture::new(&mixed);

    // With all heads, the orphan gap makes the query incomplete, so the
    // approximation runs and keeps the lost-ban result.
    let all = run(&fixture.0, &[]);
    assert!(approximate_warning(&all));
    assert_eq!(eve(&all).as_deref(), Some("$eve-joins-eve"));

    // The event's own reachable history is complete; the unrelated orphan is
    // outside it, so `--at` uses exact resolution and keeps the ban.
    let at = run(&fixture.0, &["--at", "$end"]);
    assert!(!approximate_warning(&at));
    assert_eq!(eve(&at).as_deref(), Some("$mod-bans-eve"));

    let at_exact = run(&fixture.0, &["--at", "$end", "--exact"]);
    assert!(!approximate_warning(&at_exact));
    assert_eq!(eve(&at_exact).as_deref(), Some("$mod-bans-eve"));

    // Targeting the incomplete branch still reports the approximation.
    let at_orphan = run(&fixture.0, &["--at", "$orphan"]);
    assert!(approximate_warning(&at_orphan));
}
