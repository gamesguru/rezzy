//! Contract for seeding `resolve_iterative_sort` with a checkpoint state.
//!
//! The 4511-C compositionality probes (`test_checkpoint_cuts.rs`) keep getting
//! different answers depending on which keys the harness puts in
//! `unconflicted_state`. This pins the convention on a DAG where full
//! resolution is unambiguous: Alice (PL 100, listed in `users`, so no v12
//! creator special case) sets the topic on two concurrent branches.

use crate::test_lib::make_event;
use rezzy::*;

const ALICE: &str = "@alice:example.com";

fn ev(
    id: &str,
    ty: &str,
    key: &str,
    prev: &[&str],
    auth: &[&str],
    ts: u64,
    c: rezzy::JsonValue,
) -> LeanEvent {
    let mut e = make_event(id, ty, Some(key), ALICE, c);
    e.origin_server_ts = ts;
    e.power_level = 100;
    e.prev_events = prev.iter().map(|s| (*s).to_owned()).collect();
    e.auth_events = auth.iter().map(|s| (*s).to_owned()).collect();
    e
}

fn key_of(e: &LeanEvent) -> (rezzy::basespec::event_types::EventType, String) {
    (
        rezzy::basespec::event_types::EventType::from(e.event_type.as_str()),
        e.state_key.clone().unwrap_or_default(),
    )
}

struct Dag {
    ctx: rezzy::HashMap<String, LeanEvent>,
}

fn dag() -> Dag {
    let events = [
        ev(
            "$create",
            "m.room.create",
            "",
            &[],
            &[],
            1,
            json!({"creator": ALICE, "room_version": "10"}),
        ),
        ev(
            "$join",
            "m.room.member",
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        ev(
            "$pl",
            "m.room.power_levels",
            "",
            &["$join"],
            &["$create", "$join"],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        ev(
            "$topic0",
            "m.room.topic",
            "",
            &["$pl"],
            &["$create", "$join", "$pl"],
            4,
            json!({"topic": "base"}),
        ),
        ev(
            "$topic1",
            "m.room.topic",
            "",
            &["$topic0"],
            &["$create", "$join", "$pl"],
            10,
            json!({"topic": "one"}),
        ),
        ev(
            "$topic2",
            "m.room.topic",
            "",
            &["$topic0"],
            &["$create", "$join", "$pl"],
            20,
            json!({"topic": "two"}),
        ),
    ];
    Dag {
        ctx: events
            .into_iter()
            .map(|e| (e.event_id.clone(), e))
            .collect(),
    }
}

fn full(
    d: &Dag,
) -> rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), String> {
    let mut h1 = rezzy::PersistentOrdMap::new();
    let mut h2 = rezzy::PersistentOrdMap::new();
    for id in ["$create", "$join", "$pl"] {
        h1.insert(key_of(&d.ctx[id]), id.to_owned());
        h2.insert(key_of(&d.ctx[id]), id.to_owned());
    }
    h1.insert(key_of(&d.ctx["$topic1"]), "$topic1".to_owned());
    h2.insert(key_of(&d.ctx["$topic2"]), "$topic2".to_owned());
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &[h1, h2], &d.ctx, StateResVersion::V2_1))
}

fn seeded(
    d: &Dag,
    base: &[&str],
) -> rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), String> {
    let unconflicted = crate::utils_extra::build_unconflicted_state_from_ids(&d.ctx, base);
    let conflicted: rezzy::HashMap<String, LeanEvent> = ["$topic1", "$topic2"]
        .into_iter()
        .map(|id| (id.to_owned(), d.ctx[id].clone()))
        .collect();
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
    rezzy::resolve_iterative_sort_rules(
        rules,
        rezzy::IterativeInputs::new(&unconflicted, &conflicted, &d.ctx,
            StateResVersion::V2_1, &mut rezzy::HashMap::new(), &String::new()),
    ))
}

/// Seeding with the checkpoint state *minus* keys the suffix contests matches
/// full resolution.
#[test]
fn seed_without_contested_keys_matches_full() {
    let d = dag();
    let f = full(&d);
    let s = seeded(&d, &["$create", "$join", "$pl"]);
    assert_eq!(f, s);
    assert_eq!(
        f.get(&key_of(&d.ctx["$topic1"])),
        Some(&"$topic2".to_owned())
    );
}

/// Current behaviour, pinned so it cannot change silently: passing the *whole*
/// checkpoint snapshot as `unconflicted_state` (the recipe in the
/// `resolve_iterative_sort` docs) lets the stale base value of a key that the
/// suffix contests (`$topic0`) shadow the suffix winner (`$topic2`), because
/// unconflicted values are restored in the final merge. A caller following the
/// documented recipe therefore diverges from full resolution whenever a suffix
/// event touches a key already in the snapshot. Callers must drop contested
/// keys from the base (see `seed_without_contested_keys_matches_full`), or the
/// API/docs should change. This test asserts the divergence; it is not an
/// endorsement of it.
#[test]
fn whole_snapshot_seed_shadows_contested_keys() {
    let d = dag();
    let f = full(&d);
    let s = seeded(&d, &["$create", "$join", "$pl", "$topic0"]);
    assert_eq!(
        f.get(&key_of(&d.ctx["$topic1"])),
        Some(&"$topic2".to_owned())
    );
    assert_eq!(
        s.get(&key_of(&d.ctx["$topic1"])),
        Some(&"$topic0".to_owned())
    );
}

/// The checkpoint entry point keeps the resolver's key-disjointness contract:
/// contested snapshot keys are left to the suffix, so the checkpoint base can
/// no longer shadow the suffix winner.
#[test]
fn resolve_from_checkpoint_strips_contested_keys() {
    let d = dag();
    let f = full(&d);
    let checkpoint = crate::utils_extra::build_unconflicted_state_from_ids(
        &d.ctx,
        &["$create", "$join", "$pl", "$topic0"],
    );
    let suffix: rezzy::HashMap<String, LeanEvent> = ["$topic1", "$topic2"]
        .into_iter()
        .map(|id| (id.to_owned(), d.ctx[id].clone()))
        .collect();
    let s = rezzy::with_rules!(StateResVersion::V2_1, rules =>
    rezzy::resolve_from_checkpoint_rules(
        rules,
        &checkpoint,
        &suffix,
        &d.ctx,
        StateResVersion::V2_1,
        &mut rezzy::HashMap::new(),
        &String::new(),
    ));
    assert_eq!(f, s);
    assert_eq!(
        s.get(&key_of(&d.ctx["$topic1"])),
        Some(&"$topic2".to_owned())
    );
}

/// If every suffix candidate for a contested key is rejected, the checkpoint
/// value survives instead of the key disappearing from resolved state.
#[test]
fn resolve_from_checkpoint_restores_rejected_contested_keys() {
    let d = dag();
    let mut bad = make_event(
        "$topic_bad",
        "m.room.topic",
        Some(""),
        "@mallory:example.com",
        json!({"topic": "bad"}),
    );
    bad.origin_server_ts = 30;
    bad.prev_events = vec!["$topic0".to_owned()];
    bad.auth_events = vec!["$create".to_owned(), "$join".to_owned(), "$pl".to_owned()];
    let mut ctx = d.ctx.clone();
    ctx.insert("$topic_bad".to_owned(), bad.clone());

    let checkpoint = crate::utils_extra::build_unconflicted_state_from_ids(
        &ctx,
        &["$create", "$join", "$pl", "$topic0"],
    );
    let mut suffix: rezzy::HashMap<String, LeanEvent> = rezzy::HashMap::new();
    suffix.insert("$topic_bad".to_owned(), bad);

    let s = rezzy::with_rules!(StateResVersion::V2_1, rules =>
    rezzy::resolve_from_checkpoint_rules(
        rules,
        &checkpoint,
        &suffix,
        &ctx,
        StateResVersion::V2_1,
        &mut rezzy::HashMap::new(),
        &String::new(),
    ));
    assert_eq!(s.get(&key_of(&ctx["$topic0"])), Some(&"$topic0".to_owned()));
}
