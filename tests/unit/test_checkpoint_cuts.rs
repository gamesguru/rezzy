//! Ingestion-side probes for `docs/4511-checkpoint-compositionality.md`.
//!
//! These pin which entry points enforce "a suffix event's `auth_events` are the
//! *current* authorization state" (condition C3 of the 4511-C cut analysis).
//! They measure rezzy's behaviour; they do not assert that the behaviour is the
//! desired protocol. In particular they do not run full-vs-checkpoint-seeded
//! resolution, so they say nothing about `auth_difference` divergence.

use crate::test_lib::make_event;
use rezzy::auth::*;
use rezzy::json;
use rezzy::*;

const ALICE: &str = "@alice:example.com";
const PRIYA: &str = "@priya:example.com";
const TROLL: &str = "@troll:example.com";

fn put(state: &mut RoomState, ev: &LeanEvent) {
    state.insert(
        (
            ev.event_type.clone(),
            ev.state_key.clone().unwrap_or_default(),
        ),
        ev.clone(),
    );
}

fn create() -> LeanEvent {
    make_event(
        "$create",
        "m.room.create",
        Some(""),
        ALICE,
        json!({"room_version": "12"}),
    )
}

fn member(id: &str, user: &str, sender: &str, membership: &str) -> LeanEvent {
    make_event(
        id,
        "m.room.member",
        Some(user),
        sender,
        json!({"membership": membership}),
    )
}

fn power_levels(id: &str, users: &rezzy::JsonValue) -> LeanEvent {
    make_event(
        id,
        "m.room.power_levels",
        Some(""),
        ALICE,
        json!({"users": users.clone(), "ban": 50, "kick": 50}),
    )
}

/// Event `$ban` cites the *superseded* `$pl_grant_priya`; the state at its
/// `prev_events` already holds `$pl_demote_priya` (Priya = 0).
struct Probe19c {
    event: LeanEvent,
    auth_state: RoomState,
    room_state: RoomState,
    provider: rezzy::HashMap<String, LeanEvent>,
}

fn probe_19c() -> Probe19c {
    let create = create();
    let alice_join = member("$alice_join", ALICE, ALICE, "join");
    let priya_join = member("$priya_join", PRIYA, PRIYA, "join");
    let troll_join = member("$troll_join", TROLL, TROLL, "join");
    let grant = power_levels(
        "$pl_grant_priya",
        &json!({"@alice:example.com": 100, "@priya:example.com": 50}),
    );
    let demote = power_levels(
        "$pl_demote_priya",
        &json!({"@alice:example.com": 100, "@priya:example.com": 0}),
    );

    let mut event = member("$priya_bans_troll", TROLL, PRIYA, "ban");
    event.prev_events = vec!["$pl_demote_priya".into()];
    // v12: `$create` is not cited.
    event.auth_events = vec![
        "$priya_join".into(),
        "$pl_grant_priya".into(),
        "$troll_join".into(),
    ];

    let mut auth_state = RoomState::new();
    for e in [&create, &priya_join, &grant, &troll_join] {
        put(&mut auth_state, e);
    }
    let mut room_state = RoomState::new();
    for e in [&create, &alice_join, &priya_join, &troll_join, &demote] {
        put(&mut room_state, e);
    }
    let mut provider = rezzy::HashMap::new();
    for e in [
        &create,
        &alice_join,
        &priya_join,
        &troll_join,
        &grant,
        &demote,
    ] {
        provider.insert(e.event_id.clone(), e.clone());
    }
    Probe19c {
        event,
        auth_state,
        room_state,
        provider,
    }
}

#[test]
fn stale_citation_19c_entry_points_disagree() {
    let p = probe_19c();
    let v = StateResVersion::V2_1;

    // Rule 2.2 runs only when an auth context is supplied: hard reject.
    let with_ctx = check_auth_with_context(&p.event, &p.room_state, v, None, Some(&p.provider));
    assert!(
        matches!(with_ctx, Err(AuthError::IncompleteAuthEvents { .. })),
        "check_auth_with_context: {with_ctx:?}"
    );

    // Without a context the stale citation is invisible; only the demotion fails.
    let no_ctx = check_auth(&p.event, &p.room_state, v, None);
    assert!(
        matches!(no_ctx, Err(AuthError::InsufficientPowerLevel { .. })),
        "check_auth: {no_ctx:?}"
    );

    // Forward-extremity validation uses no auth context either: soft fail.
    let fwd = validate_forward_extremity(&p.event, &p.auth_state, &p.room_state, v, None);
    assert!(
        matches!(fwd, ForwardExtremityResult::SoftFailed(_)),
        "validate_forward_extremity: {fwd:?}"
    );
}

/// The sharper variant: the sender is authorized under *both* the losing and the
/// winning power-levels event, so the stale citation is not caught by the
/// current-state pass either.
#[test]
fn stale_citation_authorized_under_both_is_not_caught_by_forward_extremity() {
    let create = create();
    let alice_join = member("$alice_join", ALICE, ALICE, "join");
    let grant = power_levels(
        "$pl_grant",
        &json!({"@alice:example.com": 100, "@priya:example.com": 50}),
    );
    let winner = power_levels(
        "$pl_override",
        &json!({"@alice:example.com": 100, "@priya:example.com": 0}),
    );

    let mut event = make_event(
        "$topic",
        "m.room.topic",
        Some(""),
        ALICE,
        json!({"topic": "x"}),
    );
    event.prev_events = vec!["$pl_override".into()];
    event.auth_events = vec!["$alice_join".into(), "$pl_grant".into()];

    let mut auth_state = RoomState::new();
    for e in [&create, &alice_join, &grant] {
        put(&mut auth_state, e);
    }
    let mut room_state = RoomState::new();
    for e in [&create, &alice_join, &winner] {
        put(&mut room_state, e);
    }
    let mut provider = rezzy::HashMap::new();
    for e in [&create, &alice_join, &grant, &winner] {
        provider.insert(e.event_id.clone(), e.clone());
    }
    let v = StateResVersion::V2_1;

    // Neither pass of forward-extremity validation notices the stale citation.
    let fwd = validate_forward_extremity(&event, &auth_state, &room_state, v, None);
    assert_eq!(fwd, ForwardExtremityResult::Valid, "{fwd:?}");

    // The context-aware path does.
    let with_ctx = check_auth_with_context(&event, &room_state, v, None, Some(&provider));
    assert!(
        matches!(with_ctx, Err(AuthError::IncompleteAuthEvents { .. })),
        "check_auth_with_context: {with_ctx:?}"
    );
}

/// A committed prefix resolves the competing `$pl_grant` / `$pl_override`
/// events to `$pl_override`. Two suffix heads descend from the merge event;
/// one cites the losing grant and the other cites the winner. Both suffix
/// power-level updates are authored by Alice, who has PL 100 in either auth
/// view. The full resolver sees `$pl_grant` in only one suffix auth chain,
/// while checkpoint-seeded resolution receives only the checkpoint's agreed
/// state and the two suffix candidates. This is a negative probe: with these
/// values and timestamps, both paths select `$suffix_override`, so this DAG
/// does not establish a compositionality counterexample.
#[test]
#[allow(clippy::too_many_lines)]
fn losing_precheckpoint_power_event_smoke_probe() {
    let mut create = create();
    create.depth = 1;
    let mut alice_join = member("$alice_join", ALICE, ALICE, "join");
    alice_join.depth = 2;
    alice_join.prev_events = vec!["$create".into()];
    alice_join.auth_events = vec!["$create".into()];

    let mut pl_init = power_levels("$pl_init", &json!({"@alice:example.com": 100}));
    pl_init.depth = 3;
    pl_init.prev_events = vec!["$alice_join".into()];
    pl_init.auth_events = vec!["$alice_join".into()];

    let mut grant = power_levels(
        "$pl_grant",
        &json!({"@alice:example.com": 100, "@bob:example.com": 50}),
    );
    grant.depth = 4;
    grant.prev_events = vec!["$pl_init".into()];
    grant.auth_events = vec!["$alice_join".into(), "$pl_init".into()];

    let mut override_event = power_levels(
        "$pl_override",
        &json!({"@alice:example.com": 100, "@bob:example.com": 0}),
    );
    override_event.depth = 4;
    override_event.prev_events = vec!["$pl_init".into()];
    override_event.auth_events = vec!["$alice_join".into(), "$pl_init".into()];

    let mut checkpoint = make_event(
        "$checkpoint_merge",
        "m.room.message",
        None,
        ALICE,
        json!({"msgtype": "m.text", "body": "checkpoint merge"}),
    );
    checkpoint.depth = 5;
    checkpoint.prev_events = vec!["$pl_grant".into(), "$pl_override".into()];
    checkpoint.auth_events = vec!["$alice_join".into(), "$pl_override".into()];

    let mut suffix_grant = power_levels(
        "$suffix_grant",
        &json!({"@alice:example.com": 100, "@bob:example.com": 25}),
    );
    suffix_grant.depth = 6;
    suffix_grant.prev_events = vec!["$checkpoint_merge".into()];
    suffix_grant.auth_events = vec!["$alice_join".into(), "$pl_grant".into()];

    let mut suffix_override = power_levels(
        "$suffix_override",
        &json!({"@alice:example.com": 100, "@bob:example.com": 10}),
    );
    suffix_override.depth = 6;
    suffix_override.prev_events = vec!["$checkpoint_merge".into()];
    suffix_override.auth_events = vec!["$alice_join".into(), "$pl_override".into()];

    let events = [
        create,
        alice_join,
        pl_init,
        grant,
        override_event,
        checkpoint,
        suffix_grant,
        suffix_override,
    ];
    let event_context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|event| (event.event_id.clone(), event))
        .collect();

    assert_eq!(event_context["$suffix_grant"].prev_events.len(), 1);
    assert_eq!(
        event_context["$suffix_grant"].prev_events[0],
        "$checkpoint_merge"
    );
    assert_eq!(event_context["$suffix_override"].prev_events.len(), 1);
    assert_eq!(
        event_context["$suffix_override"].prev_events[0],
        "$checkpoint_merge"
    );
    let auth_chain = |root: &str| {
        let mut seen = std::collections::HashSet::new();
        let mut pending = vec![root.to_owned()];
        while let Some(id) = pending.pop() {
            if seen.insert(id.clone()) {
                if let Some(event) = event_context.get(&id) {
                    pending.extend(event.auth_events.iter().cloned());
                }
            }
        }
        seen
    };
    let grant_chain = auth_chain("$suffix_grant");
    let override_chain = auth_chain("$suffix_override");
    assert!(grant_chain.contains("$pl_grant"));
    assert!(!override_chain.contains("$pl_grant"));

    let mut prefix_grant = rezzy::PersistentOrdMap::new();
    let mut prefix_override = rezzy::PersistentOrdMap::new();
    for (id, into_grant, into_override) in [
        ("$create", true, true),
        ("$alice_join", true, true),
        ("$pl_grant", true, false),
        ("$pl_override", false, true),
    ] {
        let event = &event_context[id];
        let key = (
            rezzy::basespec::event_types::EventType::from(event.event_type.as_str()),
            event.state_key.clone().unwrap_or_default(),
        );
        if into_grant {
            prefix_grant.insert(key.clone(), id.to_owned());
        }
        if into_override {
            prefix_override.insert(key, id.to_owned());
        }
    }
    let checkpoint_state = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[prefix_grant, prefix_override], &event_context, StateResVersion::V2_1)
    );
    let power_key = (
        rezzy::basespec::event_types::EventType::from("m.room.power_levels"),
        String::new(),
    );
    assert_eq!(
        checkpoint_state.get(&power_key),
        Some(&"$pl_override".to_owned())
    );

    // Verify the stale-auth branch is accepted by the forward-extremity
    // receipt path: the sender is authorized against both cited and current
    // power-level events, while that path supplies no Rule 2.2 auth context.
    let mut auth_state = RoomState::new();
    for id in ["$create", "$alice_join", "$pl_grant"] {
        put(&mut auth_state, &event_context[id]);
    }
    let mut current_state = RoomState::new();
    for id in ["$create", "$alice_join", "$pl_override"] {
        put(&mut current_state, &event_context[id]);
    }
    assert_eq!(
        validate_forward_extremity(
            &event_context["$suffix_grant"],
            &auth_state,
            &current_state,
            StateResVersion::V2_1,
            None,
        ),
        ForwardExtremityResult::Valid
    );

    // The two suffix tips differ only at the power-level key; all other
    // checkpoint state is shared. This models the full resolver's input maps.
    let mut head_grant = rezzy::PersistentOrdMap::new();
    let mut head_override = rezzy::PersistentOrdMap::new();
    for (id, into_grant, into_override) in [
        ("$create", true, true),
        ("$alice_join", true, true),
        ("$suffix_grant", true, false),
        ("$suffix_override", false, true),
    ] {
        let event = &event_context[id];
        let key = (
            rezzy::basespec::event_types::EventType::from(event.event_type.as_str()),
            event.state_key.clone().unwrap_or_default(),
        );
        if into_grant {
            head_grant.insert(key.clone(), id.to_owned());
        }
        if into_override {
            head_override.insert(key, id.to_owned());
        }
    }
    let full = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[head_grant, head_override], &event_context, StateResVersion::V2_1)
    );

    // The power-level key is changed on both suffix branches, so it is not an
    // unconflicted checkpoint key. The losing pre-checkpoint grant remains
    // available for auth lookup but is not itself a candidate in this join.
    let unconflicted = crate::utils_extra::build_unconflicted_state_from_ids(
        &event_context,
        &["$create", "$alice_join"],
    );
    let conflicted: rezzy::HashMap<String, LeanEvent> = ["$suffix_grant", "$suffix_override"]
        .into_iter()
        .map(|id| (id.to_owned(), event_context[id].clone()))
        .collect();
    let seeded = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_iterative_sort_rules(
            rules,
            rezzy::IterativeInputs::new(
                &unconflicted,
                &conflicted,
                &event_context,
                StateResVersion::V2_1,
                &mut rezzy::HashMap::new(),
                &String::new(),
            ),
        )
    );

    assert_eq!(full.get(&power_key), Some(&"$suffix_override".to_owned()));
    assert_eq!(seeded.get(&power_key), Some(&"$suffix_override".to_owned()));
}

/// Three sender-power tiers were proposed to make a pre-checkpoint winner sort
/// after a post-checkpoint demotion in full resolution. With rezzy's actual
/// partial-join API, the complete auth context is retained and MSC4297 routes
/// ancestral power events into the power phase, so the old grant and override
/// remain available to the seeded sort too. This checks the concrete behavior
/// rather than assuming that a checkpoint call drops those ordering inputs.
#[test]
#[allow(clippy::too_many_lines)]
#[allow(deprecated)]
fn three_tier_losing_branch_with_complete_auth_context_smoke_probe() {
    const CAROL: &str = "@carol:example.com";
    const BOB: &str = "@bob:example.com";

    let mut create = create();
    create.depth = 1;

    let mut alice_join = member("$alice_join", ALICE, ALICE, "join");
    alice_join.depth = 2;
    alice_join.prev_events = vec!["$create".into()];

    let mut join_rules = make_event(
        "$join_rules",
        "m.room.join_rules",
        Some(""),
        ALICE,
        json!({"join_rule": "public"}),
    );
    join_rules.depth = 3;
    join_rules.prev_events = vec!["$alice_join".into()];
    join_rules.auth_events = vec!["$alice_join".into()];

    let mut carol_join = member("$carol_join", CAROL, CAROL, "join");
    carol_join.depth = 4;
    carol_join.prev_events = vec!["$join_rules".into()];
    carol_join.auth_events = vec!["$join_rules".into()];

    let mut bob_join = member("$bob_join", BOB, BOB, "join");
    bob_join.depth = 5;
    bob_join.prev_events = vec!["$carol_join".into()];
    bob_join.auth_events = vec!["$join_rules".into()];

    let mut pl_init = make_event(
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
    );
    pl_init.depth = 6;
    pl_init.prev_events = vec!["$bob_join".into()];
    pl_init.auth_events = vec!["$alice_join".into()];

    let mut pl_grant = make_event(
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
    );
    pl_grant.depth = 7;
    pl_grant.origin_server_ts = 10;
    pl_grant.prev_events = vec!["$pl_init".into()];
    pl_grant.auth_events = vec!["$alice_join".into(), "$pl_init".into()];

    let mut pl_override = make_event(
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
    );
    pl_override.depth = 7;
    pl_override.origin_server_ts = 20;
    pl_override.prev_events = vec!["$pl_init".into()];
    pl_override.auth_events = vec!["$carol_join".into(), "$pl_init".into()];

    let mut checkpoint = make_event(
        "$checkpoint_merge",
        "m.room.message",
        None,
        ALICE,
        json!({"msgtype": "m.text", "body": "merge"}),
    );
    checkpoint.depth = 8;
    checkpoint.prev_events = vec!["$pl_grant".into(), "$pl_override".into()];
    checkpoint.auth_events = vec!["$alice_join".into(), "$pl_override".into()];

    let mut suffix_alice = make_event(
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
    );
    suffix_alice.depth = 9;
    suffix_alice.origin_server_ts = 30;
    suffix_alice.prev_events = vec!["$checkpoint_merge".into()];
    // The stale citation is accepted by validate_forward_extremity because
    // Alice remains the v12 creator and therefore has infinite power.
    suffix_alice.auth_events = vec!["$alice_join".into(), "$pl_grant".into()];

    let mut suffix_bob = make_event(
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
    );
    suffix_bob.depth = 9;
    suffix_bob.origin_server_ts = 40;
    suffix_bob.prev_events = vec!["$checkpoint_merge".into()];
    suffix_bob.auth_events = vec!["$bob_join".into(), "$pl_override".into()];

    let events = [
        create,
        alice_join,
        join_rules,
        carol_join,
        bob_join,
        pl_init,
        pl_grant,
        pl_override,
        checkpoint,
        suffix_alice,
        suffix_bob,
    ];
    let event_context: rezzy::HashMap<String, LeanEvent> = events
        .iter()
        .cloned()
        .map(|event| (event.event_id.clone(), event))
        .collect();

    let state_map = |ids: &[&str]| {
        let mut state = rezzy::PersistentOrdMap::new();
        for id in ids {
            let event = &event_context[*id];
            state.insert(
                (
                    rezzy::basespec::event_types::EventType::from(event.event_type.as_str()),
                    event.state_key.clone().unwrap_or_default(),
                ),
                event.event_id.clone(),
            );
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
    let prefix_grant_ids: Vec<_> = shared.iter().copied().chain(["$pl_grant"]).collect();
    let prefix_override_ids: Vec<_> = shared.iter().copied().chain(["$pl_override"]).collect();
    let checkpoint_grant = state_map(&prefix_grant_ids);
    let checkpoint_override = state_map(&prefix_override_ids);
    let checkpoint_state = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(
            rules,
            &[checkpoint_grant, checkpoint_override],
            &event_context,
            StateResVersion::V2_1,
        )
    );
    let power_key = (
        rezzy::basespec::event_types::EventType::from("m.room.power_levels"),
        String::new(),
    );
    assert_eq!(
        checkpoint_state.get(&power_key),
        Some(&"$pl_override".to_owned()),
        "the prefix cut must resolve Carol's lower-tier override"
    );

    let mut grant_auth_state = RoomState::new();
    for id in ["$create", "$alice_join", "$pl_grant"] {
        put(&mut grant_auth_state, &event_context[id]);
    }
    let mut current_auth_state = RoomState::new();
    for id in [
        "$create",
        "$alice_join",
        "$join_rules",
        "$carol_join",
        "$bob_join",
        "$pl_override",
    ] {
        put(&mut current_auth_state, &event_context[id]);
    }
    for event_id in ["$suffix_alice", "$suffix_bob"] {
        let event = &event_context[event_id];
        let auth_state = if event_id == "$suffix_alice" {
            &grant_auth_state
        } else {
            &current_auth_state
        };
        assert_eq!(
            validate_forward_extremity(
                event,
                auth_state,
                &current_auth_state,
                StateResVersion::V2_1,
                None,
            ),
            ForwardExtremityResult::Valid,
            "{event_id} must pass both receipt auth checks"
        );
    }

    let full_alice_ids: Vec<_> = shared.iter().copied().chain(["$suffix_alice"]).collect();
    let full_bob_ids: Vec<_> = shared.iter().copied().chain(["$suffix_bob"]).collect();
    let full_grant = state_map(&full_alice_ids);
    let full_bob = state_map(&full_bob_ids);
    let full = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(
            rules,
            &[full_grant, full_bob],
            &event_context,
            StateResVersion::V2_1,
        )
    );

    // Both suffixes replace the power-level key, so the checkpoint base has
    // no unconflicted value for that key. Only suffix candidates are supplied;
    // the old grant/override remain available as auth context.
    let unconflicted =
        crate::utils_extra::build_unconflicted_state_from_ids(&event_context, &shared);
    let conflicted: rezzy::HashMap<String, LeanEvent> = ["$suffix_alice", "$suffix_bob"]
        .into_iter()
        .map(|id| (id.to_owned(), event_context[id].clone()))
        .collect();
    let seeded = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_iterative_sort_rules(
            rules,
            rezzy::IterativeInputs::new(
                &unconflicted,
                &conflicted,
                &event_context,
                StateResVersion::V2_1,
                &mut rezzy::HashMap::new(),
                &String::new(),
            ),
        )
    );

    assert_eq!(full.get(&power_key), Some(&"$suffix_bob".to_owned()));
    assert_eq!(seeded.get(&power_key), Some(&"$suffix_bob".to_owned()));

    // Pruned row: bound the seeded auth context at the checkpoint (drop the
    // losing grant, which only the stale-citation suffix references).
    let pruned_context: rezzy::HashMap<String, LeanEvent> = event_context
        .iter()
        .filter(|(id, _)| *id != "$pl_grant")
        .map(|(id, ev)| (id.clone(), ev.clone()))
        .collect();
    let pruned = rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_from_checkpoint_rules(
            rules,
            &checkpoint_state,
            &conflicted,
            &pruned_context,
            StateResVersion::V2_1,
            &mut rezzy::HashMap::new(),
            &String::new(),
        )
    );
    // Removing the losing grant from the seeded auth context does not create
    // a divergence for this DAG either: the stale-citation suffix loses its
    // auth context and `$suffix_bob` still wins both paths. Pruning changes
    // which suffix events are admissible, not the resolved winner here.
    assert_eq!(pruned.get(&power_key), Some(&"$suffix_bob".to_owned()));
}
