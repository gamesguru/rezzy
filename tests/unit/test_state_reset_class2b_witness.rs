//! Class 2b (`UnintendedAuthCollapse`) witness for the state-reset taxonomy.
//!
//! This is the minimal single-merge Room v12 shape the taxonomy was missing:
//! an event that is authorized on its own branch, is present in the conflicted
//! set, and fails iterative auth against the resolved state with **no
//! concurrent power-dominant blocker on any of its auth keys**.
//!
//! Concretely:
//!
//! * `@bob` is granted PL 100 but has not joined.
//! * Branch A: Bob joins under the room's public join rules (`$bob_join`).
//! * Branch B: `@carol` (PL 50) concurrently changes the join rule to
//!   `invite` (`$jr_invite`). Carol is authorized to set join rules (the
//!   event threshold is 50), and her event is not an ancestor of Bob's join.
//! * At the merge the power phase applies higher sender power first, so
//!   Alice's public rule (PL 100) is overwritten by Carol's invite rule
//!   (PL 50). Bob's join is then auth-checked against the resolved invite
//!   rule and rejected.
//!
//! The candidate passes `validate_forward_extremity` on its branch, so this
//! is not a malformed input. The rejection is not a legitimate concurrent
//! override in the taxonomy's sense: the blocker (`$jr_invite`) has sender
//! power 50, strictly below the candidate's sender power 100, so
//! `LegitimateAdminOverrideAt` does not apply. That is exactly
//! `UnintendedAuthCollapse`: a lower-power concurrent admin event collapses a
//! higher-power user's otherwise authorized membership.
//!
//! The concurrent shape above relies on the sender-power proxy: Carol is
//! authorized for `m.room.join_rules`, so one can argue her change is
//! legitimate for that key. The cascading witness at the end of this file
//! removes the question. Carol's `invite` is a causal *ancestor* of Alice's
//! reopening, which is an ancestor of Bob's (PL 0) join, so no concurrent
//! admin acted at all. The power phase still applies the superseded `invite`
//! last, and Bob's join is collapsed (a Class 1 inversion feeding a Class 2b
//! collapse).
//!
//! These tests measure rezzy's behaviour and pin it as a witness for
//! `StateResetExhaustive.lean`; they do not claim the outcome is desirable.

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

/// Shared prefix: Alice creates and joins, public join rules, and a
/// power-levels event that gives Bob PL 100, Carol PL 50, and requires PL 50
/// to change join rules.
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
            "$jr_public",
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
                "users": {"@bob:example.com": 100, "@carol:example.com": 50},
                "events": {"m.room.join_rules": 50},
                "state_default": 50,
            }),
            4,
            4,
            100,
            &["$jr_public"],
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
            &["$create", "$jr_public", "$pl"],
        ),
    ]
}

/// Events present in both branches. `$jr_public` is intentionally *not*
/// shared: Carol's branch replaces it with `invite`.
const SHARED: [&str; 4] = ["$create", "$alice_join", "$pl", "$carol_join"];

/// Branch A: Bob joins under the public rule.
/// Branch B: Carol concurrently restricts the room to invite-only.
fn merge_dag(invite_power: i64, invite_prev: &str) -> Vec<LeanEvent> {
    merge_dag_with_bob_power(invite_power, invite_prev, 100)
}

/// Variant used to exercise the sender-power proxy's other boundary: a
/// concurrent join-rule event can have at least the candidate's sender power
/// while still winning through Kahn's lower-power-last polarity against the
/// creator's public rule.
fn merge_dag_with_bob_power(
    invite_power: i64,
    invite_prev: &str,
    bob_power: i64,
) -> Vec<LeanEvent> {
    let mut events = prefix();
    let pl = events
        .iter_mut()
        .find(|e| e.event_id == "$pl")
        .expect("prefix contains power levels");
    pl.content["users"][BOB] = json!(bob_power);
    events.push(event(
        "$bob_join",
        "m.room.member",
        Some(BOB),
        BOB,
        json!({"membership": "join"}),
        6,
        50,
        bob_power,
        &["$carol_join"],
        &["$create", "$jr_public", "$pl"],
    ));
    events.push(event(
        "$jr_invite",
        "m.room.join_rules",
        Some(""),
        CAROL,
        json!({"join_rule": "invite"}),
        6,
        60,
        invite_power,
        &[invite_prev],
        &["$create", "$carol_join", "$pl"],
    ));
    events
}

fn resolve_merge(
    events: &[LeanEvent],
) -> rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), String> {
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let branch_a: Vec<&str> = SHARED
        .iter()
        .copied()
        .chain(["$jr_public", "$bob_join"])
        .collect();
    let branch_b: Vec<&str> = SHARED.iter().copied().chain(["$jr_invite"]).collect();
    let state_for = |ids: &[&str]| {
        let mut state = rezzy::PersistentOrdMap::new();
        for id in ids {
            let e = &context[*id];
            state.insert(key_of(e), e.event_id.clone());
        }
        state
    };
    let (a, b) = (state_for(&branch_a), state_for(&branch_b));
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[a, b], &context, StateResVersion::V2_1)
    )
}

/// The candidate is authorized on its own branch: the forward-extremity check
/// (against Branch A's state before the join) is `Valid`, not rejected and not soft-failed.
#[test]
fn class2b_candidate_is_valid_on_its_branch() {
    let events = merge_dag(50, "$carol_join");
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let mut branch_a = RoomState::new();
    // State *before* the candidate: Branch A without `$bob_join` itself.
    for id in SHARED.iter().copied().chain(["$jr_public"]) {
        let e = &context[id];
        branch_a.insert(room_key_of(e), e.clone());
    }
    let join = &context["$bob_join"];
    let auth_state = {
        let mut state = RoomState::new();
        for id in &join.auth_events {
            let e = &context[id];
            state.insert(room_key_of(e), e.clone());
        }
        state
    };
    assert_eq!(
        validate_forward_extremity(join, &auth_state, &branch_a, StateResVersion::V2_1, None),
        ForwardExtremityResult::Valid,
        "Bob's join is valid under the public rule on his own branch"
    );
}

/// The reset: Carol's lower-power invite rule wins the power phase, and Bob's
/// authorized join is rejected against it, collapsing his membership key.
#[test]
fn class2b_lower_power_join_rules_collapses_higher_power_join() {
    let events = merge_dag(50, "$carol_join");
    let resolved = resolve_merge(&events);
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
        Some(&"$jr_invite".to_owned()),
        "the lower-power concurrent rule wins because the power phase applies it last"
    );
    assert_eq!(
        resolved.get(&member_key),
        None,
        "Bob's otherwise-authorized join is rejected against the resolved invite rule"
    );

    // The cause is auth, not screening: re-checking the join against the
    // resolved state fails on the second (current-state) pass while the
    // first (auth_events) pass still succeeds, which is exactly a
    // merge-time rejection of an event that was valid on its branch.
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let mut resolved_state = RoomState::new();
    for (_, id) in &resolved {
        let e = &context[id];
        resolved_state.insert(room_key_of(e), e.clone());
    }
    let join = &context["$bob_join"];
    let auth_state = {
        let mut state = RoomState::new();
        for id in &join.auth_events {
            let e = &context[id];
            state.insert(room_key_of(e), e.clone());
        }
        state
    };
    assert!(
        matches!(
            validate_forward_extremity(
                join,
                &auth_state,
                &resolved_state,
                StateResVersion::V2_1,
                None
            ),
            ForwardExtremityResult::SoftFailed(_)
        ),
        "the join passes against its cited auth events but fails against the resolved invite rule"
    );
}

/// Control: with the same concurrency but no restrictive join-rule change,
/// Bob's join survives. This isolates the collapse to the auth-key conflict.
#[test]
fn class2b_public_rule_control_keeps_join() {
    let mut events = merge_dag(50, "$carol_join");
    for e in &mut events {
        if e.event_id == "$jr_invite" {
            e.content = json!({"join_rule": "public"});
        }
    }
    let resolved = resolve_merge(&events);
    let member_key = (
        rezzy::basespec::event_types::EventType::from("m.room.member"),
        BOB.to_owned(),
    );
    assert_eq!(
        resolved.get(&member_key),
        Some(&"$bob_join".to_owned()),
        "under a public rule the higher-power user's join is accepted"
    );
}

/// The blocker is concurrent and strictly less powerful than the candidate,
/// so `LegitimateAdminOverrideAt` does not apply. Carol's event is authorized
/// for its own type (the join-rules threshold is 50, and she has 50), but she
/// is not an authority over Bob: power 50 < 100.
#[test]
fn class2b_blocker_is_concurrent_but_not_power_dominant() {
    let events = merge_dag(50, "$carol_join");
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let join = &context["$bob_join"];
    let invite = &context["$jr_invite"];
    assert_eq!(join.power_level, 100);
    assert_eq!(invite.power_level, 50);
    assert!(
        join.power_level > invite.power_level,
        "the blocker is not power-dominant over the candidate"
    );
    assert!(
        !join.auth_events.iter().any(|id| id == "$jr_invite"),
        "the blocker is concurrent, not a cited causal ancestor"
    );
    assert!(
        join.auth_events.iter().any(|id| id == "$jr_public"),
        "the candidate cites the public rule that was valid on its branch"
    );
}

/// Case 4b: Carol's concurrent event is equal-or-higher power than Bob's
/// candidate, but it still does not semantically override Alice's creator
/// authority. Kahn applies Alice's public rule first and Carol's lower-power
/// invite rule last; iterative auth then rejects Bob's otherwise-valid PL-0
/// public join. This shows why sender-power dominance is only a proxy for
/// per-key authority.
#[test]
fn case4b_power_dominant_concurrent_rule_is_not_semantic_override() {
    let events = merge_dag_with_bob_power(50, "$carol_join", 0);
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    let join = &context["$bob_join"];
    let invite = &context["$jr_invite"];
    assert_eq!(join.power_level, 0);
    assert_eq!(invite.power_level, 50);
    assert!(invite.power_level >= join.power_level);
    assert!(!join.auth_events.iter().any(|id| id == "$jr_invite"));

    let mut branch = RoomState::new();
    for id in SHARED.iter().copied().chain(["$jr_public"]) {
        let e = &context[id];
        branch.insert(room_key_of(e), e.clone());
    }
    let auth_state = {
        let mut state = RoomState::new();
        for id in &join.auth_events {
            let e = &context[id];
            state.insert(room_key_of(e), e.clone());
        }
        state
    };
    assert_eq!(
        validate_forward_extremity(join, &auth_state, &branch, StateResVersion::V2_1, None),
        ForwardExtremityResult::Valid,
        "Bob's join is valid against the public rule on its branch"
    );

    let resolved = resolve_merge(&events);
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
        Some(&"$jr_invite".to_owned())
    );
    assert_eq!(resolved.get(&member_key), None);
}

// ---------------------------------------------------------------------------
// Cascading witness: Class 1 inversion feeding a Class 2b collapse, with no
// concurrent lock-down at all.
// ---------------------------------------------------------------------------

/// Carol (PL 50) sets `invite`; Alice later reopens the room (`public`), which
/// descends from Carol's event; Bob (PL 0) then joins under Alice's rule.
/// Branch A is a stale branch that still holds Carol's `invite` rule.
#[allow(clippy::too_many_lines)]
fn cascade_dag() -> Vec<LeanEvent> {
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
            CAROL,
            json!({"join_rule": "invite"}),
            6,
            60,
            50,
            &["$carol_join"],
            &["$create", "$carol_join", "$pl"],
        ),
        event(
            "$jr_reopen",
            "m.room.join_rules",
            Some(""),
            ALICE,
            json!({"join_rule": "public"}),
            7,
            70,
            100,
            &["$jr_invite"],
            &["$create", "$alice_join", "$pl"],
        ),
        event(
            "$bob_join",
            "m.room.member",
            Some(BOB),
            BOB,
            json!({"membership": "join"}),
            8,
            80,
            0,
            &["$jr_reopen"],
            &["$create", "$jr_reopen", "$pl"],
        ),
    ]
}

const CASCADE_SHARED: [&str; 5] = ["$create", "$alice_join", "$pl", "$carol_join", "$jr0"];

fn cascade_resolve(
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
    let stale: Vec<&str> = CASCADE_SHARED
        .iter()
        .copied()
        .chain(["$jr_invite"])
        .collect();
    let fresh: Vec<&str> = CASCADE_SHARED
        .iter()
        .copied()
        .chain(["$jr_invite", "$jr_reopen", "$bob_join"])
        .collect();
    let (a, b) = (state_for(&stale), state_for(&fresh));
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[a, b], &context, StateResVersion::V2_1)
    )
}

/// Nobody locks the room concurrently: Carol's `invite` is a causal ancestor
/// of Alice's reopening, which is a causal ancestor of Bob's join. Yet the
/// power phase applies the PL 100 reopening before the superseded PL 50
/// `invite`, so `invite` is the resolved rule and Bob (PL 0) is collapsed.
#[test]
fn class2b_cascade_superseded_rule_collapses_later_join() {
    let events = cascade_dag();
    let resolved = cascade_resolve(&events);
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
        Some(&"$jr_invite".to_owned()),
        "the superseded invite rule is applied last and wins"
    );
    assert_eq!(
        resolved.get(&member_key),
        None,
        "Bob's join, authorized under the reopened room, is rejected"
    );
}

/// The blocker is a strict causal ancestor of the candidate, so no concurrent
/// admin override of any kind explains the collapse, whatever the authority
/// definition.
#[test]
fn class2b_cascade_blocker_is_a_causal_ancestor() {
    let events = cascade_dag();
    let context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|e| (e.event_id.clone(), e))
        .collect();
    // `$bob_join` -> `$jr_reopen` -> `$jr_invite` along `prev_events`.
    assert_eq!(context["$bob_join"].prev_events, ["$jr_reopen"]);
    assert_eq!(context["$jr_reopen"].prev_events, ["$jr_invite"]);
}
