//! `resolve-state` on complete histories, where the default mode and `--exact`
//! must both give the state that the spec defines. The expected results are what
//! Synapse's resolver returns for the same rooms.

use std::process::Command;

/// The event that holds `(event_type, state_key)` in the resolved state.
fn holder(fixture: &str, event_type: &str, state_key: &str, extra: &[&str]) -> Option<String> {
    let room = format!("{}/tests/fixtures/{fixture}", env!("CARGO_MANIFEST_DIR"));
    holder_in(&room, event_type, state_key, extra)
}

/// [`holder`] for a room stored at any path.
fn holder_in(room: &str, event_type: &str, state_key: &str, extra: &[&str]) -> Option<String> {
    let out = Command::new(env!("CARGO_BIN_EXE_rezzy"))
        .args(["-i", room, "-f", "resolve-state", "-q"])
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
            text(entry, "type").as_deref() == Some(event_type)
                && text(entry, "state_key").as_deref() == Some(state_key)
        })
        .and_then(|entry| text(entry, "event_id"))
}

/// Every way to ask for the state at the end of a room whose last event, `$end`,
/// changes no state.
const MODES: [&[&str]; 4] = [
    &[],
    &["--exact"],
    &["--at", "$end"],
    &["--at", "$end", "--exact"],
];

/// Alice leaves on both branches, but on one of them she rejoined first. That
/// rejoin is in the auth difference between the two states and lets her second
/// leave win. `--at $end` resolves two heads, and one of them is Carol's topic,
/// whose own auth chain does not contain the rejoin.
#[test]
fn several_heads_resolve_the_difference_between_their_states() {
    for mode in MODES {
        assert_eq!(
            holder(
                "leaves-on-two-branches.jsonl",
                "m.room.member",
                "@alice:x",
                mode
            )
            .as_deref(),
            Some("$alice-leaves-again"),
            "{mode:?}"
        );
    }
}

/// Alice created this room v10 and changes the join rule on one branch before
/// any power levels exist there. An event that cites no power levels has power
/// 100 if the creator sent it, so her rule is replayed before Bob's (power 50)
/// and his wins.
#[test]
fn the_creator_has_power_before_the_first_power_levels() {
    for mode in MODES {
        assert_eq!(
            holder(
                "join-rules-before-power-levels.jsonl",
                "m.room.join_rules",
                "",
                mode
            )
            .as_deref(),
            Some("$rule-bob"),
            "{mode:?}"
        );
    }
}

/// A create event that is not behind the requested event has no say in who the
/// creator is, wherever it stands in the input.
#[test]
fn an_unrelated_create_event_changes_nothing() {
    for (fixture, version, event_type, state_key, expected) in [
        (
            "join-rules-before-power-levels.jsonl",
            "10",
            "m.room.join_rules",
            "",
            "$rule-bob",
        ),
        (
            "leaves-on-two-branches.jsonl",
            "12",
            "m.room.member",
            "@alice:x",
            "$alice-leaves-again",
        ),
    ] {
        let folder = env!("CARGO_MANIFEST_DIR");
        let room = std::fs::read_to_string(format!("{folder}/tests/fixtures/{fixture}")).unwrap();
        let stray = format!(
            r#"{{"event_id":"$stray","type":"m.room.create","state_key":"","sender":"@mallory:z","room_id":"!r:x","depth":1,"origin_server_ts":0,"content":{{"room_version":"{version}","creator":"@mallory:z"}},"prev_events":[],"auth_events":[]}}"#
        );
        for (place, input) in [
            ("first", format!("{stray}\n{room}")),
            ("last", format!("{room}\n{stray}\n")),
        ] {
            let path = std::env::temp_dir().join(format!(
                "rezzy-stray-create-{version}-{place}-{}.jsonl",
                std::process::id()
            ));
            std::fs::write(&path, input).unwrap();
            // Hash maps are ordered differently in each run.
            let answers: Vec<_> = (0..8)
                .map(|_| {
                    holder_in(
                        path.to_str().unwrap(),
                        event_type,
                        state_key,
                        &["--at", "$end"],
                    )
                })
                .collect();
            std::fs::remove_file(&path).unwrap();
            assert!(
                answers.iter().all(|id| id.as_deref() == Some(expected)),
                "v{version}, {place}: {answers:?}"
            );
        }
    }
}

/// An event that a server refuses on receipt never changes the state. Each
/// `$bad-…` event here is refused for one reason:
///
/// - `$bad-topic`: Dave lost his power before it, and it cites his old power.
/// - `$bad-name`: Carol has the power, but it cites power levels without her.
/// - `$bad-levels`: it cites no power levels, and Dave is not the creator.
/// - `$bad-avatar`: it cites `$bad-levels`, which was refused.
/// - `$bad-alias`: it cites two power levels events.
#[test]
fn refused_events_do_not_change_the_state() {
    for mode in MODES {
        for (event_type, expected) in [
            ("m.room.topic", "$topic"),
            ("m.room.name", "$name"),
            ("m.room.power_levels", "$levels"),
            ("m.room.avatar", "$avatar"),
            ("m.room.canonical_alias", "$alias"),
        ] {
            assert_eq!(
                holder("refused-events.jsonl", event_type, "", mode).as_deref(),
                Some(expected),
                "{mode:?}"
            );
        }
    }
}
