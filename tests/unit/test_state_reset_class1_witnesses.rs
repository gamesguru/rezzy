//! Class 1 (fold-order inversion) witnesses for the state-reset taxonomy.
//!
//! In each, the causally *older* event wins full v2.1 resolution because the
//! resolver orders conflicted events by `(sender power, ts, id)` and
//! `(mainline position, ts, id)`, not by `prev_events` ancestry. They measure
//! rezzy's behaviour and pin it as a witness for `StateReset.lean`; they do not
//! claim the outcome is desirable.

use crate::test_lib::make_event;
use rezzy::json;
use rezzy::*;

const ALICE: &str = "@alice:example.com";
const BOB: &str = "@bob:example.com";

#[allow(clippy::too_many_arguments)]
fn event(
    id: &str,
    event_type: &str,
    state_key: Option<&str>,
    sender: &str,
    content: rezzy::JsonValue,
    depth: u64,
    timestamp: u64,
    power_level: i64,
    prev_events: &[&str],
    auth_events: &[&str],
) -> LeanEvent {
    let mut e = make_event(id, event_type, state_key, sender, content);
    e.depth = depth;
    e.origin_server_ts = timestamp;
    e.power_level = power_level;
    e.prev_events = prev_events.iter().map(|id| (*id).to_owned()).collect();
    e.auth_events = auth_events.iter().map(|id| (*id).to_owned()).collect();
    e
}

fn key_of(event: &LeanEvent) -> (rezzy::basespec::event_types::EventType, String) {
    (
        rezzy::basespec::event_types::EventType::from(event.event_type.as_str()),
        event.state_key.clone().unwrap_or_default(),
    )
}

/// Shared prefix: Alice creates, Bob joins, and a power-levels event lets Bob
/// (PL 50) set `m.room.join_rules` and `m.room.topic`.
fn prefix() -> Vec<LeanEvent> {
    vec![
        event(
            "$create",
            "m.room.create",
            Some(""),
            ALICE,
            json!({"creator": ALICE, "room_version": "12"}),
            1,
            1,
            100,
            &[],
            &[],
        ),
        event(
            "$alice_join",
            "m.room.member",
            Some(ALICE),
            ALICE,
            json!({"membership": "join"}),
            2,
            2,
            100,
            &["$create"],
            &["$create"],
        ),
        event(
            "$jr0",
            "m.room.join_rules",
            Some(""),
            ALICE,
            json!({"join_rule": "public"}),
            3,
            3,
            100,
            &["$alice_join"],
            &["$create", "$alice_join"],
        ),
        event(
            "$pl",
            "m.room.power_levels",
            Some(""),
            ALICE,
            json!({
                "users": {"@bob:example.com": 50},
                "events": {"m.room.join_rules": 50, "m.room.topic": 50},
                "state_default": 50,
            }),
            4,
            4,
            100,
            &["$jr0"],
            &["$create", "$alice_join"],
        ),
        event(
            "$bob_join",
            "m.room.member",
            Some(BOB),
            BOB,
            json!({"membership": "join"}),
            5,
            5,
            0,
            &["$pl"],
            &["$create", "$jr0", "$pl"],
        ),
    ]
}

const SHARED: [&str; 5] = ["$create", "$alice_join", "$jr0", "$pl", "$bob_join"];

fn resolve_pair(
    events: &[LeanEvent],
    tip_a: &str,
    tip_b: &str,
) -> rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), String> {
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let state_for = |tip: &str| {
        let mut state = rezzy::PersistentOrdMap::new();
        for id in SHARED.iter().copied().chain([tip]) {
            let e = &context[id];
            state.insert(key_of(e), e.event_id.clone());
        }
        state
    };
    let (a, b) = (state_for(tip_a), state_for(tip_b));
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[a, b], &context, StateResVersion::V2_1)
    )
}

/// Phase 1 (Kahn over power events). `$jr_bob` (PL 50) is an ancestor of
/// `$jr_alice` (PL 100) by `prev_events`, but neither cites the other in
/// `auth_events`, so the power sort orders them by sender power: Alice first,
/// Bob last. Bob's older `join_rules` overwrites Alice's newer one.
#[test]
fn class1_phase1_lower_pl_ancestor_overwrites_higher_pl_descendant_join_rules() {
    let mut events = prefix();
    events.push(event(
        "$jr_bob",
        "m.room.join_rules",
        Some(""),
        BOB,
        json!({"join_rule": "invite"}),
        6,
        10,
        50,
        &["$bob_join"],
        &["$create", "$bob_join", "$pl"],
    ));
    events.push(event(
        "$jr_alice",
        "m.room.join_rules",
        Some(""),
        ALICE,
        json!({"join_rule": "public"}),
        7,
        20,
        100,
        &["$jr_bob"],
        &["$create", "$alice_join", "$pl"],
    ));

    let resolved = resolve_pair(&events, "$jr_bob", "$jr_alice");
    let key = key_of(&events[2]);
    assert_eq!(
        resolved.get(&key),
        Some(&"$jr_bob".to_owned()),
        "the causal ancestor wins because Kahn applies the lower-PL sender last"
    );
    // The same outcome in either input order: resolution is symmetric.
    let swapped = resolve_pair(&events, "$jr_alice", "$jr_bob");
    assert_eq!(swapped.get(&key), resolved.get(&key));
}

/// Phase 2 (mainline over non-power events). Both topics cite the same power
/// event, so they share a mainline position and fall back to `origin_server_ts`.
/// `$topic_new` descends from `$topic_old` but carries an earlier timestamp,
/// so it is applied first and the older event wins.
#[test]
fn class1_phase2_backdated_descendant_loses_topic_to_causal_ancestor() {
    let mut events = prefix();
    events.push(event(
        "$topic_old",
        "m.room.topic",
        Some(""),
        BOB,
        json!({"topic": "old"}),
        6,
        100,
        50,
        &["$bob_join"],
        &["$create", "$bob_join", "$pl"],
    ));
    events.push(event(
        "$topic_new",
        "m.room.topic",
        Some(""),
        BOB,
        json!({"topic": "new"}),
        7,
        50,
        50,
        &["$topic_old"],
        &["$create", "$bob_join", "$pl"],
    ));

    let resolved = resolve_pair(&events, "$topic_old", "$topic_new");
    let key = key_of(&events[5]);
    assert_eq!(
        resolved.get(&key),
        Some(&"$topic_old".to_owned()),
        "a backdated origin_server_ts reorders a causal descendant before its ancestor"
    );
}
