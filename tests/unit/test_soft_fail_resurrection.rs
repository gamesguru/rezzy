//! Merge-time soft-fail resurrection.
//!
//! `SoftFail.lean` and `heads_soft_failed_suffix_event_matches_full_resolution`
//! cover the *retention* rule: a `soft_fail` event is not filtered out of
//! resolution. This file covers the stronger, previously untested case: an
//! event that `validate_forward_extremity` soft-fails against the receiving
//! server's current state can still pass iterative auth after a concurrent
//! branch is merged, and is then admitted to the resolved state.
//!
//! Concretely:
//!
//! * `@carol` has PL 50 and may change the join rules; `@bob` has PL 0.
//! * Branch A (the receiving server's current state): Alice sets the room to
//!   invite-only (`$jr_invite`).
//! * Branch B: Carol concurrently sets the room back to public
//!   (`$jr_public`), and then Bob joins (`$bob_join`), citing `$jr_public`.
//! * The server sees Bob's join while it holds Branch A, so the current-state
//!   pass soft-fails it. The join remains in the DAG.
//! * At the merge the power phase applies higher sender power first, so
//!   Alice's invite rule (PL 100) is overwritten by Carol's public rule
//!   (PL 50). The iterative auth pass then admits Bob's join.
//!
//! This pins the difference between soft failure (a local, context-dependent
//! decision) and rejection (a permanent exclusion): the same event is
//! soft-failed before the merge and admitted after it.

use crate::test_lib::make_event;
use rezzy::auth::{validate_forward_extremity, ForwardExtremityResult, RoomState};
use rezzy::json;
use rezzy::*;

const ALICE: &str = "@alice:example.com";
const BOB: &str = "@bob:example.com";
const CAROL: &str = "@carol:example.com";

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

fn room_key_of(event: &LeanEvent) -> (String, String) {
    (
        event.event_type.clone(),
        event.state_key.clone().unwrap_or_default(),
    )
}

#[allow(clippy::too_many_lines)]
fn events() -> Vec<LeanEvent> {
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
                "users": {"@carol:example.com": 50},
                "events": {"m.room.join_rules": 50},
                "state_default": 50,
            }),
            4,
            4,
            100,
            &["$jr0"],
            &["$create", "$alice_join"],
        ),
        event(
            "$carol_join",
            "m.room.member",
            Some(CAROL),
            CAROL,
            json!({"membership": "join"}),
            5,
            5,
            50,
            &["$pl"],
            &["$create", "$jr0", "$pl"],
        ),
        event(
            "$jr_invite",
            "m.room.join_rules",
            Some(""),
            ALICE,
            json!({"join_rule": "invite"}),
            6,
            10,
            100,
            &["$carol_join"],
            &["$create", "$alice_join", "$pl"],
        ),
        event(
            "$jr_public",
            "m.room.join_rules",
            Some(""),
            CAROL,
            json!({"join_rule": "public"}),
            6,
            20,
            50,
            &["$carol_join"],
            &["$create", "$carol_join", "$pl"],
        ),
        event(
            "$bob_join",
            "m.room.member",
            Some(BOB),
            BOB,
            json!({"membership": "join"}),
            7,
            30,
            0,
            &["$jr_public"],
            &["$create", "$jr_public", "$pl"],
        ),
    ]
}

const BRANCH_A: [&str; 6] = [
    "$create",
    "$alice_join",
    "$jr0",
    "$pl",
    "$carol_join",
    "$jr_invite",
];
const BRANCH_B: [&str; 7] = [
    "$create",
    "$alice_join",
    "$jr0",
    "$pl",
    "$carol_join",
    "$jr_public",
    "$bob_join",
];
/// Branch B's state *before* the candidate, for the forward-extremity check.
const BRANCH_B_BEFORE_JOIN: [&str; 6] = [
    "$create",
    "$alice_join",
    "$jr0",
    "$pl",
    "$carol_join",
    "$jr_public",
];

fn room_state(context: &rezzy::HashMap<String, LeanEvent>, ids: &[&str]) -> RoomState {
    let mut state = RoomState::new();
    for id in ids {
        let e = &context[*id];
        state.insert(room_key_of(e), e.clone());
    }
    state
}

fn resolve(
    events: &[LeanEvent],
) -> rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), String> {
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let state_for = |ids: &[&str]| {
        let mut state = rezzy::PersistentOrdMap::new();
        for id in ids {
            let e = &context[*id];
            state.insert(key_of(e), e.event_id.clone());
        }
        state
    };
    let (a, b) = (state_for(&BRANCH_A), state_for(&BRANCH_B));
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[a, b], &context, StateResVersion::V2_1)
    )
}

/// Before the merge, Bob's join is soft-failed against the server's current
/// invite-only state, while it is valid on its own public branch.
#[test]
fn soft_failed_join_is_soft_failed_before_merge() {
    let events = events();
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let join = &context["$bob_join"];
    let auth_state = {
        let mut state = RoomState::new();
        for id in &join.auth_events {
            let e = &context[id];
            state.insert(room_key_of(e), e.clone());
        }
        state
    };
    let branch_a = room_state(&context, &BRANCH_A);
    let branch_b = room_state(&context, &BRANCH_B_BEFORE_JOIN);
    assert!(
        matches!(
            validate_forward_extremity(join, &auth_state, &branch_a, StateResVersion::V2_1, None),
            ForwardExtremityResult::SoftFailed(_)
        ),
        "the join is soft-failed against the receiving server's invite-only state"
    );
    assert_eq!(
        validate_forward_extremity(join, &auth_state, &branch_b, StateResVersion::V2_1, None),
        ForwardExtremityResult::Valid,
        "the same join is valid on the branch whose public rule it cites"
    );
}

/// After the merge, the public rule wins the power phase and the soft-failed
/// join passes iterative auth and is admitted. This is the resurrection.
#[test]
fn soft_failed_join_is_resurrected_by_the_merge() {
    let resolved = resolve(&events());
    let join_rules_key = (
        rezzy::basespec::event_types::EventType::from("m.room.join_rules"),
        String::new(),
    );
    let member_key = (
        rezzy::basespec::event_types::EventType::from("m.room.member"),
        BOB.to_owned(),
    );
    assert_eq!(
        resolved.get(&join_rules_key),
        Some(&"$jr_public".to_owned()),
        "the lower-power public rule is applied last in the power phase"
    );
    assert_eq!(
        resolved.get(&member_key),
        Some(&"$bob_join".to_owned()),
        "the join soft-failed against the pre-merge state is admitted after the merge"
    );
}

/// The `soft_fail` marker is irrelevant to resolution: the same DAG with the
/// marker set still admits the join. This is the retention rule from
/// `SoftFail.lean`, now exercised on an event that actually soft-failed.
#[test]
fn soft_fail_marker_does_not_block_admission() {
    let mut events = events();
    for e in &mut events {
        if e.event_id == "$bob_join" {
            e.soft_fail = true;
        }
    }
    let resolved = resolve(&events);
    let member_key = (
        rezzy::basespec::event_types::EventType::from("m.room.member"),
        BOB.to_owned(),
    );
    assert_eq!(
        resolved.get(&member_key),
        Some(&"$bob_join".to_owned()),
        "soft_fail = true is retained as a resolution candidate"
    );
}

/// In contrast, an explicitly rejected event is permanently excluded, even
/// when the merge would otherwise authorize it. This separates soft failure
/// from rejection.
#[test]
fn rejected_event_is_not_resurrected() {
    let mut events = events();
    for e in &mut events {
        if e.event_id == "$bob_join" {
            e.rejected = true;
        }
    }
    let resolved = resolve(&events);
    let member_key = (
        rezzy::basespec::event_types::EventType::from("m.room.member"),
        BOB.to_owned(),
    );
    assert_eq!(
        resolved.get(&member_key),
        None,
        "a rejected event is excluded no matter what the merge authorizes"
    );
}
