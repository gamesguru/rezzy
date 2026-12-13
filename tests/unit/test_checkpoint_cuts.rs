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

fn power_levels(id: &str, users: rezzy::JsonValue) -> LeanEvent {
    make_event(
        id,
        "m.room.power_levels",
        Some(""),
        ALICE,
        json!({"users": users, "ban": 50, "kick": 50}),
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
        json!({"@alice:example.com": 100, "@priya:example.com": 50}),
    );
    let demote = power_levels(
        "$pl_demote_priya",
        json!({"@alice:example.com": 100, "@priya:example.com": 0}),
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
        json!({"@alice:example.com": 100, "@priya:example.com": 50}),
    );
    let winner = power_levels(
        "$pl_override",
        json!({"@alice:example.com": 100, "@priya:example.com": 0}),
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
