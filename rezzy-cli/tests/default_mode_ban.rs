//! `resolve-state` on a complete, unforked room, with and without `--exact`.
//! Complete history selects the exact path by default.

use std::process::Command;

const ROOM: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/ban-then-promotion.jsonl"
);

/// The event that holds Eve's membership at the end of the room.
fn eve(extra: &[&str]) -> Option<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_rezzy"))
        .args(["-i", ROOM, "-s", "v2_1", "-f", "resolve-state", "-q"])
        .args(extra)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json = rezzy::JsonValue::parse(&String::from_utf8(out.stdout).unwrap()).unwrap();
    let text = |entry: &rezzy::JsonValue, field: &str| {
        entry.get(field).and_then(|v| v.as_str()).map(str::to_owned)
    };
    json.get("resolved_state")
        .and_then(|v| v.as_array())
        .expect("the output lists the resolved state")
        .iter()
        .find(|entry| {
            text(entry, "type").as_deref() == Some("m.room.member")
                && text(entry, "state_key").as_deref() == Some("@eve:z")
        })
        .and_then(|entry| text(entry, "event_id"))
}

/// The moderator bans Eve, then Alice raises Eve to the moderator's level. The
/// room never forks, so nothing is in conflict and the ban must stand. The old
/// approximation resolved Eve's join against her ban as if they conflicted and
/// lost the ban; complete history now selects exact resolution by default.
#[test]
fn a_ban_survives_a_later_promotion_of_the_banned_user() {
    assert_eq!(eve(&["--exact"]).as_deref(), Some("$mod-bans-eve"));
    assert_eq!(eve(&[]).as_deref(), Some("$mod-bans-eve"));
}
