//! Re-run the proposed 4511-C three-tier auth-difference scenario with
//! contested state keys removed from the checkpoint seed and explicit
//! `power_level` fields on the events used by Kahn sorting.

use crate::test_lib::make_event;
use rezzy::auth::{validate_forward_extremity, ForwardExtremityResult, RoomState};
use rezzy::json;
use rezzy::*;

const ALICE: &str = "@alice:example.com";
const CAROL: &str = "@carol:example.com";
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

fn put(state: &mut RoomState, event: &LeanEvent) {
    state.insert(
        (
            event.event_type.clone(),
            event.state_key.clone().unwrap_or_default(),
        ),
        event.clone(),
    );
}

fn key_of(event: &LeanEvent) -> (rezzy::basespec::event_types::EventType, String) {
    (
        rezzy::basespec::event_types::EventType::from(event.event_type.as_str()),
        event.state_key.clone().unwrap_or_default(),
    )
}

#[test]
#[allow(clippy::too_many_lines)]
fn three_tier_checkpoint_reentry_with_explicit_power_fields() {
    let events = [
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
            &[],
        ),
        event(
            "$join_rules",
            "m.room.join_rules",
            Some(""),
            ALICE,
            json!({"join_rule": "public"}),
            3,
            3,
            100,
            &["$alice_join"],
            &["$alice_join"],
        ),
        event(
            "$carol_join",
            "m.room.member",
            Some(CAROL),
            CAROL,
            json!({"membership": "join"}),
            4,
            4,
            0,
            &["$join_rules"],
            &["$join_rules"],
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
            &["$carol_join"],
            &["$join_rules"],
        ),
        event(
            "$pl_init",
            "m.room.power_levels",
            Some(""),
            ALICE,
            json!({
                "users": {"@carol:example.com": 80, "@bob:example.com": 50},
                "state_default": 50,
                "events_default": 0,
                "invite": 0,
            }),
            6,
            6,
            100,
            &["$bob_join"],
            &["$alice_join"],
        ),
        event(
            "$pl_grant",
            "m.room.power_levels",
            Some(""),
            ALICE,
            json!({
                "users": {"@carol:example.com": 80, "@bob:example.com": 50},
                "state_default": 50,
                "events_default": 0,
                "invite": 10,
            }),
            7,
            10,
            100,
            &["$pl_init"],
            &["$alice_join", "$pl_init"],
        ),
        event(
            "$pl_override",
            "m.room.power_levels",
            Some(""),
            CAROL,
            json!({
                "users": {"@carol:example.com": 80, "@bob:example.com": 50},
                "state_default": 50,
                "events_default": 0,
                "invite": 20,
            }),
            7,
            20,
            80,
            &["$pl_init"],
            &["$carol_join", "$pl_init"],
        ),
        event(
            "$checkpoint_merge",
            "m.room.message",
            None,
            ALICE,
            json!({"msgtype": "m.text", "body": "merge"}),
            8,
            25,
            100,
            &["$pl_grant", "$pl_override"],
            &["$alice_join", "$pl_override"],
        ),
        event(
            "$suffix_alice",
            "m.room.power_levels",
            Some(""),
            ALICE,
            json!({
                "users": {"@carol:example.com": 80, "@bob:example.com": 0},
                "state_default": 50,
                "events_default": 0,
                "invite": 10,
            }),
            9,
            30,
            100,
            &["$checkpoint_merge"],
            &["$alice_join", "$pl_grant"],
        ),
        event(
            "$suffix_bob",
            "m.room.power_levels",
            Some(""),
            BOB,
            json!({
                "users": {"@carol:example.com": 80, "@bob:example.com": 50},
                "state_default": 50,
                "events_default": 10,
                "invite": 20,
            }),
            9,
            40,
            50,
            &["$checkpoint_merge"],
            &["$bob_join", "$pl_override"],
        ),
    ];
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
    let shared = [
        "$create",
        "$alice_join",
        "$join_rules",
        "$carol_join",
        "$bob_join",
    ];
    let prefix_a_ids: Vec<_> = shared.iter().copied().chain(["$pl_grant"]).collect();
    let prefix_b_ids: Vec<_> = shared.iter().copied().chain(["$pl_override"]).collect();
    let prefix_a = state_for(&prefix_a_ids);
    let prefix_b = state_for(&prefix_b_ids);
    let checkpoint_state = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[prefix_a, prefix_b], &context, StateResVersion::V2_1)
    );
    let power_key = key_of(&context["$pl_init"]);
    assert_eq!(
        checkpoint_state.get(&power_key),
        Some(&"$pl_override".to_owned())
    );

    let mut alice_auth = RoomState::new();
    for id in ["$create", "$alice_join", "$pl_grant"] {
        put(&mut alice_auth, &context[id]);
    }
    let mut current = RoomState::new();
    for id in [
        "$create",
        "$alice_join",
        "$join_rules",
        "$carol_join",
        "$bob_join",
        "$pl_override",
    ] {
        put(&mut current, &context[id]);
    }
    assert_eq!(
        validate_forward_extremity(
            &context["$suffix_alice"],
            &alice_auth,
            &current,
            StateResVersion::V2_1,
            None,
        ),
        ForwardExtremityResult::Valid
    );
    assert_eq!(
        validate_forward_extremity(
            &context["$suffix_bob"],
            &current,
            &current,
            StateResVersion::V2_1,
            None,
        ),
        ForwardExtremityResult::Valid
    );

    let suffix_a_ids: Vec<_> = shared.iter().copied().chain(["$suffix_alice"]).collect();
    let suffix_b_ids: Vec<_> = shared.iter().copied().chain(["$suffix_bob"]).collect();
    let full_a = state_for(&suffix_a_ids);
    let full_b = state_for(&suffix_b_ids);
    let full = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[full_a, full_b], &context, StateResVersion::V2_1)
    );

    // The contested PL key is excluded from the checkpoint base. Every
    // suffix event and its complete auth chain remain available to the join.
    let unconflicted = crate::utils_extra::build_unconflicted_state_from_ids(&context, &shared);
    let conflicted: rezzy::HashMap<String, LeanEvent> = ["$suffix_alice", "$suffix_bob"]
        .into_iter()
        .map(|id| (id.to_owned(), context[id].clone()))
        .collect();
    let seeded = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_iterative_sort_rules(
            rules,
            rezzy::IterativeInputs::new(
                &unconflicted,
                &conflicted,
                &context,
                StateResVersion::V2_1,
                &mut rezzy::HashMap::new(),
                &String::new(),
            ),
        )
    );

    assert_eq!(full.get(&power_key), Some(&"$suffix_bob".to_owned()));
    assert_eq!(seeded.get(&power_key), Some(&"$suffix_bob".to_owned()));

    // Pinned behaviour of the deprecated flat `resolve_from_checkpoint_rules`:
    // bounding the auth context at the checkpoint by dropping the losing grant
    // (referenced only by the stale-citation suffix) does not change the winner.
    let mut flat_pruned = context.clone();
    flat_pruned.remove("$pl_grant");
    #[allow(deprecated)]
    let flat = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_from_checkpoint_rules(
            rules,
            &checkpoint_state,
            &conflicted,
            &flat_pruned,
            StateResVersion::V2_1,
            &mut rezzy::HashMap::new(),
            &String::new(),
        )
    );
    assert_eq!(flat.get(&power_key), Some(&"$suffix_bob".to_owned()));

    // Pruned-context variants (measured). Dropping only the *losing*
    // pre-checkpoint power event changes nothing. Dropping the checkpoint's own
    // winning power event (`$pl_override`, cited by `$suffix_bob`) silently
    // flips the result: the join neither panics nor errors, it resolves
    // `$suffix_alice`. So a pruned context is safe only if it retains every
    // event the suffix cites that is part of the checkpoint state; a missing
    // cited auth event is not a fail-closed condition in the current resolver.
    for (dropped, expected) in [
        (&["$pl_grant"][..], "$suffix_bob"),
        (&["$pl_grant", "$pl_init"][..], "$suffix_bob"),
        (&["$pl_override"][..], "$suffix_alice"),
        (
            &["$pl_grant", "$pl_override", "$pl_init"][..],
            "$suffix_alice",
        ),
    ] {
        let mut pruned = context.clone();
        for d in dropped {
            pruned.remove(*d);
        }
        let resolved = rezzy::with_rules!(StateResVersion::V2_1, rules =>
            rezzy::resolve_iterative_sort_rules(
                rules,
                rezzy::IterativeInputs::new(
                    &unconflicted, &conflicted, &pruned, StateResVersion::V2_1,
                    &mut rezzy::HashMap::new(), &String::new(),
                ),
            )
        );
        assert_eq!(
            resolved.get(&power_key),
            Some(&expected.to_owned()),
            "pruned {dropped:?}"
        );
    }
}
