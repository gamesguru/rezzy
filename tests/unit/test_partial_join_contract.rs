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
#[allow(deprecated)]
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
#[allow(deprecated)]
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

// ---- resolve_from_checkpoint vs full resolution on contested checkpoint keys ----

const BOB: &str = "@bob:example.com";

#[allow(clippy::too_many_arguments)]
fn evs(
    id: &str,
    ty: &str,
    key: &str,
    sender: &str,
    prev: &[&str],
    auth: &[&str],
    ts: u64,
    c: rezzy::JsonValue,
) -> LeanEvent {
    let mut e = make_event(id, ty, Some(key), sender, c);
    e.origin_server_ts = ts;
    e.power_level = if sender == ALICE { 100 } else { 0 };
    e.prev_events = prev.iter().map(|s| (*s).to_owned()).collect();
    e.auth_events = auth.iter().map(|s| (*s).to_owned()).collect();
    e
}

type Map = rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), String>;
type Delta =
    rezzy::PersistentOrdMap<(rezzy::basespec::event_types::EventType, String), Option<String>>;

fn map_of(ctx: &rezzy::HashMap<String, LeanEvent>, ids: &[&str]) -> Map {
    let mut m = rezzy::PersistentOrdMap::new();
    for id in ids {
        m.insert(key_of(&ctx[*id]), (*id).to_owned());
    }
    m
}

fn full_of(ctx: &rezzy::HashMap<String, LeanEvent>, heads: &[Map]) -> Map {
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, heads, ctx, StateResVersion::V2_1))
}

#[allow(deprecated)]
fn from_checkpoint(ctx: &rezzy::HashMap<String, LeanEvent>, sigma: &Map, suffix: &[&str]) -> Map {
    let suffix: rezzy::HashMap<String, LeanEvent> = suffix
        .iter()
        .map(|id| ((*id).to_owned(), ctx[*id].clone()))
        .collect();
    rezzy::resolve_from_checkpoint(
        sigma,
        &suffix,
        ctx,
        StateResVersion::V2_1,
        &mut rezzy::HashMap::new(),
        &String::new(),
    )
}

fn base_events() -> Vec<LeanEvent> {
    vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": "@alice:example.com", "room_version": "10"}),
        ),
        evs(
            "$alice_join",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl",
            "m.room.power_levels",
            "",
            ALICE,
            &["$alice_join"],
            &["$create", "$alice_join"],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$jr",
            "m.room.join_rules",
            "",
            ALICE,
            &["$pl"],
            &["$create", "$alice_join", "$pl"],
            4,
            json!({"join_rule": "public"}),
        ),
        evs(
            "$bob_join",
            "m.room.member",
            BOB,
            BOB,
            &["$jr"],
            &["$create", "$jr", "$pl"],
            5,
            json!({"membership": "join"}),
        ),
        evs(
            "$bob_ban",
            "m.room.member",
            BOB,
            ALICE,
            &["$bob_join"],
            &["$create", "$alice_join", "$pl", "$bob_join"],
            6,
            json!({"membership": "ban"}),
        ),
        evs(
            "$topic0",
            "m.room.topic",
            "",
            ALICE,
            &["$bob_ban"],
            &["$create", "$alice_join", "$pl"],
            50,
            json!({"topic": "checkpoint"}),
        ),
        // Suffix: Bob rejoins, citing his pre-ban join (stale), on top of the ban.
        evs(
            "$bob_rejoin",
            "m.room.member",
            BOB,
            BOB,
            &["$topic0"],
            &["$create", "$jr", "$pl", "$bob_join"],
            60,
            json!({"membership": "join"}),
        ),
        // Suffix: a topic with a backdated timestamp, same power-level context.
        evs(
            "$topic1",
            "m.room.topic",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$alice_join", "$pl"],
            10,
            json!({"topic": "backdated"}),
        ),
    ]
}

fn ctx_of(events: Vec<LeanEvent>) -> rezzy::HashMap<String, LeanEvent> {
    events
        .into_iter()
        .map(|e| (e.event_id.clone(), e))
        .collect()
}

const SHARED: [&str; 4] = ["$create", "$alice_join", "$pl", "$jr"];

/// A suffix event on a key the checkpoint already decided (here a ban) is
/// evaluated by the wrapper with the checkpoint's ban stripped from the
/// partial state, so the rejoin can pass against its stale cited join.
/// Full resolution keeps the ban as a candidate and rejects the rejoin.
#[test]
fn checkpoint_wrapper_diverges_stale_rejoin_over_checkpoint_ban() {
    let ctx = ctx_of(base_events());
    let sigma = map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic0"]].concat());
    let h_rejoin = map_of(&ctx, &[&SHARED[..], &["$bob_rejoin", "$topic0"]].concat());
    let full = full_of(&ctx, &[h_rejoin, sigma.clone()]);
    let seeded = from_checkpoint(&ctx, &sigma, &["$bob_rejoin"]);
    let k = key_of(&ctx["$bob_join"]);
    // KNOWN BUG, pinned: not an endorsement. Full keeps the ban; the wrapper
    // lets the stale rejoin unban Bob. (A real caller may soft-fail the rejoin
    // at ingestion, but soft-failed events still reach resolution.)
    assert_eq!(full.get(&k), Some(&"$bob_ban".to_owned()));
    assert_eq!(seeded.get(&k), Some(&"$bob_rejoin".to_owned()));
}

/// Asymmetric branches: one head keeps the checkpoint topic, the other sets a
/// backdated one. Full resolution orders both; the wrapper never sees the
/// checkpoint topic as a candidate.
#[test]
fn checkpoint_wrapper_diverges_asymmetric_backdated_topic() {
    let ctx = ctx_of(base_events());
    let sigma = map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic0"]].concat());
    let h_new = map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic1"]].concat());
    let full = full_of(&ctx, &[h_new, sigma.clone()]);
    let seeded = from_checkpoint(&ctx, &sigma, &["$topic1"]);
    let k = key_of(&ctx["$topic0"]);
    // KNOWN BUG, pinned: full orders the checkpoint topic against the
    // backdated one and keeps `$topic0`; the wrapper never sees `$topic0` as a
    // candidate, so `$topic1` wins unconditionally.
    assert_eq!(full.get(&k), Some(&"$topic0".to_owned()));
    assert_eq!(seeded.get(&k), Some(&"$topic1".to_owned()));
}

// ---- resolve_from_checkpoint_heads: hit/miss cache ----

use rezzy::{CacheMissReason, CheckpointResolution};

fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| (*s).to_owned()).collect()
}

fn delta(ctx: &rezzy::HashMap<String, LeanEvent>, ids: &[&str]) -> Delta {
    let mut m = Delta::new();
    for id in ids {
        m.insert(key_of(&ctx[*id]), Some((*id).to_owned()));
    }
    m
}

fn drop_delta(ctx: &rezzy::HashMap<String, LeanEvent>, id: &str) -> Delta {
    let mut m = Delta::new();
    m.insert(key_of(&ctx[id]), None);
    m
}

fn heads_call(
    ctx: &rezzy::HashMap<String, LeanEvent>,
    sigma: &Map,
    deltas: &[Delta],
    frontier: &[&str],
    suffix: &[&str],
) -> CheckpointResolution<String> {
    rezzy::resolve_from_checkpoint_heads(
        sigma,
        deltas,
        &ids(frontier),
        &ids(suffix),
        ctx,
        StateResVersion::V2_1,
    )
}

fn sigma_of(ctx: &rezzy::HashMap<String, LeanEvent>) -> Map {
    map_of(ctx, &[&SHARED[..], &["$bob_ban", "$topic0"]].concat())
}

/// The asymmetric backdated topic is a hit and now equals full resolution
/// (the checkpoint topic competes, so the backdated one no longer wins).
#[test]
fn heads_asymmetric_backdated_topic_hits_and_matches_full() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [delta(&ctx, &["$topic1"]), Delta::new()];
    let full = full_of(
        &ctx,
        &[
            map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic1"]].concat()),
            sigma.clone(),
        ],
    );
    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic1"]) {
        CheckpointResolution::Hit(s) => assert_eq!(s, full),
        CheckpointResolution::Miss(r) => panic!("expected hit, got miss {r:?}"),
    }
}

/// An intermediate head can have dropped the checkpoint key before the
/// current merge. The explicit `None` delta must keep `$topic0` out of that
/// head's state, so the cache does not compare `$topic1` against a value that
/// full resolution no longer sees.
#[test]
fn heads_explicitly_dropped_checkpoint_key_matches_full() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let key = key_of(&ctx["$topic0"]);

    let mut dropped_delta = Delta::new();
    dropped_delta.insert(key.clone(), None);
    let updated_delta = delta(&ctx, &["$topic1"]);

    let mut dropped_head = sigma.clone();
    dropped_head.remove(&key);
    let updated_head = map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic1"]].concat());
    let full = full_of(&ctx, &[dropped_head, updated_head]);

    assert_eq!(full.get(&key), Some(&"$topic1".to_owned()));
    match heads_call(
        &ctx,
        &sigma,
        &[dropped_delta, updated_delta],
        &["$topic0"],
        &["$topic1"],
    ) {
        CheckpointResolution::Hit(cached) => assert_eq!(cached, full),
        CheckpointResolution::Miss(reason) => panic!("expected hit, got {reason:?}"),
    }
}

/// The stale rejoin over a checkpoint ban must miss (and full resolution keeps
/// the ban), so a caller falling back gets the right answer.
#[test]
fn heads_stale_rejoin_over_ban_misses() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [delta(&ctx, &["$bob_rejoin"]), Delta::new()];
    assert!(matches!(
        heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$bob_rejoin"]),
        CheckpointResolution::Miss(
            CacheMissReason::StalePreCheckpointAuth(_)
                | CacheMissReason::ContestedCheckpointAuthKey(_)
        )
    ));
}

/// A hit needs only the suffix and the checkpoint state events. The cache
/// bundle here omits every pre-checkpoint event not selected into `σ`, while
/// full resolution runs over the complete prefix; both must agree.
#[test]
fn heads_hits_with_only_checkpoint_and_suffix_context() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let suffix_ids = ["$topic1"];
    let mut pruned = rezzy::HashMap::new();
    for id in sigma.values() {
        pruned.insert(id.clone(), ctx[id].clone());
    }
    for id in suffix_ids {
        pruned.insert(id.to_owned(), ctx[id].clone());
    }
    assert!(
        !pruned.contains_key("$bob_join"),
        "the test must actually prune pre-checkpoint auth"
    );

    let deltas = [delta(&ctx, &suffix_ids), Delta::new()];
    let full = full_of(
        &ctx,
        &[
            map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic1"]].concat()),
            sigma.clone(),
        ],
    );

    match heads_call(&pruned, &sigma, &deltas, &["$topic0"], &suffix_ids) {
        CheckpointResolution::Hit(s) => assert_eq!(s, full),
        CheckpointResolution::Miss(r) => panic!("expected hit, got miss {r:?}"),
    }
}

/// The cache treats the checkpoint state as a common prefix: it does not walk
/// the auth closure of an unconflicted checkpoint event. `$hidden` cites an
/// event that is absent from the cache bundle; the hit still matches full
/// resolution run with that event present.
#[test]
fn heads_does_not_traverse_unconflicted_checkpoint_auth() {
    let mut events = base_events();
    let hidden = evs(
        "$hidden",
        "m.room.name",
        "",
        ALICE,
        &["$topic0"],
        &["$create", "$alice_join", "$pl", "$hidden_auth"],
        70,
        json!({"name": "n"}),
    );
    events.push(hidden);
    let ctx = ctx_of(events);
    let anchor = evs(
        "$hidden_auth",
        "m.room.topic",
        "anchor",
        ALICE,
        &["$create"],
        &["$create", "$alice_join", "$pl"],
        69,
        json!({"topic": "anchor"}),
    );
    let mut full_ctx = ctx.clone();
    full_ctx.insert(anchor.event_id.clone(), anchor);

    let sigma_ids = ["$bob_ban", "$topic0", "$hidden"];
    let sigma = map_of(&ctx, &[&SHARED[..], &sigma_ids].concat());
    let deltas = [delta(&ctx, &["$topic1"]), Delta::new()];
    let full = full_of(
        &full_ctx,
        &[
            map_of(
                &full_ctx,
                &[&SHARED[..], &["$bob_ban", "$topic1", "$hidden"]].concat(),
            ),
            map_of(&full_ctx, &[&SHARED[..], &sigma_ids].concat()),
        ],
    );

    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic1"]) {
        CheckpointResolution::Hit(s) => {
            assert_eq!(s, full);
            assert_eq!(s.get(&key_of(&ctx["$hidden"])), Some(&"$hidden".to_owned()));
        }
        CheckpointResolution::Miss(r) => panic!("expected hit, got miss {r:?}"),
    }
}

/// Edge 1: the checkpoint topic was created against `$pl_old`, but the
/// checkpoint state selects `$pl_new`. A head that keeps the topic must not be
/// allowed to hide the stale power citation behind the common prefix.
#[test]
fn heads_prefix_pl_churn_behind_asymmetric_topic_misses() {
    let events = vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": ALICE}),
        ),
        evs(
            "$aj",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl_old",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj"],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$pl_new",
            "m.room.power_levels",
            "",
            ALICE,
            &["$pl_old"],
            &["$create", "$aj", "$pl_old"],
            4,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$topic0",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_new"],
            &["$create", "$aj", "$pl_old"],
            5,
            json!({"topic": "old"}),
        ),
        evs(
            "$topic1",
            "m.room.topic",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$aj", "$pl_new"],
            6,
            json!({"topic": "new"}),
        ),
    ];
    let ctx = ctx_of(events);
    let sigma = map_of(&ctx, &["$create", "$aj", "$pl_new", "$topic0"]);
    let deltas = [delta(&ctx, &["$topic1"]), Delta::new()];
    let r = heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic1"]);
    assert!(
        matches!(
            r,
            CheckpointResolution::Miss(
                CacheMissReason::StalePreCheckpointAuth(_)
                    | CacheMissReason::MainlineBelowCheckpoint(_)
            )
        ),
        "{r:?}"
    );
}

/// Edge 1, membership variant: the checkpoint topic cites Alice's first join,
/// while her current membership is a later rejoin.
#[test]
fn heads_prefix_member_churn_behind_asymmetric_topic_misses() {
    let events = vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": ALICE}),
        ),
        evs(
            "$aj1",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$aj2",
            "m.room.member",
            ALICE,
            ALICE,
            &["$aj1"],
            &["$create", "$aj1"],
            3,
            json!({"membership": "leave"}),
        ),
        evs(
            "$aj3",
            "m.room.member",
            ALICE,
            ALICE,
            &["$aj2"],
            &["$create", "$aj2"],
            4,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj3"],
            &["$create", "$aj3"],
            5,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$topic0",
            "m.room.topic",
            "",
            ALICE,
            &["$pl"],
            &["$create", "$aj1", "$pl"],
            6,
            json!({"topic": "old"}),
        ),
        evs(
            "$topic1",
            "m.room.topic",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$aj3", "$pl"],
            7,
            json!({"topic": "new"}),
        ),
    ];
    let ctx = ctx_of(events);
    let sigma = map_of(&ctx, &["$create", "$aj3", "$pl", "$topic0"]);
    let deltas = [delta(&ctx, &["$topic1"]), Delta::new()];
    let r = heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic1"]);
    assert!(
        matches!(
            r,
            CheckpointResolution::Miss(
                CacheMissReason::StalePreCheckpointAuth(_)
                    | CacheMissReason::MainlineBelowCheckpoint(_)
            )
        ),
        "{r:?}"
    );
}

/// Edge 2: both heads replace the checkpoint power-level event, so
/// `σ(PL) ∈ σ \ U`. A head that cites it must not have that citation treated
/// as common prefix.
#[test]
fn heads_contested_checkpoint_pl_is_not_common_prefix() {
    let events = vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": ALICE}),
        ),
        evs(
            "$aj",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl_sigma",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj"],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$pl1",
            "m.room.power_levels",
            "",
            ALICE,
            &["$pl_sigma"],
            &["$create", "$aj", "$pl_sigma"],
            4,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$pl2",
            "m.room.power_levels",
            "",
            ALICE,
            &["$pl_sigma"],
            &["$create", "$aj"],
            5,
            json!({"users": {"@alice:example.com": 100}}),
        ),
    ];
    let ctx = ctx_of(events);
    let sigma = map_of(&ctx, &["$create", "$aj", "$pl_sigma"]);
    let deltas = [delta(&ctx, &["$pl1"]), delta(&ctx, &["$pl2"])];
    let r = heads_call(&ctx, &sigma, &deltas, &["$pl_sigma"], &["$pl1", "$pl2"]);
    assert!(
        matches!(
            r,
            CheckpointResolution::Miss(CacheMissReason::ContestedCheckpointAuthKey(_))
        ),
        "{r:?}"
    );
}

/// Edge 3: a suffix event may not cite an event in `C_0 ∩ σ`, so no
/// MSC4297 auth path can enter the checkpoint through a contested event.
#[test]
fn heads_suffix_cannot_cite_contested_checkpoint_event() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let mut bad = evs(
        "$topic_bad",
        "m.room.topic",
        "",
        ALICE,
        &["$topic1"],
        &["$create", "$alice_join", "$pl", "$topic0"],
        11,
        json!({"topic": "bad"}),
    );
    bad.auth_events.push("$topic0".to_owned());
    let mut ctx = ctx;
    ctx.insert(bad.event_id.clone(), bad.clone());
    let mut delta1 = delta(&ctx, &["$topic1"]);
    delta1.insert(key_of(&bad), Some(bad.event_id.clone()));
    let r = heads_call(
        &ctx,
        &sigma,
        &[delta1, Delta::new()],
        &["$topic0"],
        &["$topic1", "$topic_bad"],
    );
    assert!(
        matches!(
            r,
            CheckpointResolution::Miss(
                CacheMissReason::AuthCrossesContestedKey(_)
                    | CacheMissReason::StalePreCheckpointAuth(_)
            )
        ),
        "{r:?}"
    );
}

/// A suffix event citing an event that is not in the context is a miss, not a
/// silently different answer.
#[test]
fn heads_missing_cited_auth_misses() {
    let mut events = base_events();
    events.retain(|e| e.event_id != "$bob_join");
    let ctx = ctx_of(events);
    let sigma = sigma_of(&ctx);
    // $bob_join is gone from the context, but σ still maps Bob's key to the ban.
    let deltas = [delta(&ctx, &["$bob_rejoin"]), Delta::new()];
    let r = heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$bob_rejoin"]);
    assert!(matches!(r, CheckpointResolution::Miss(_)), "{r:?}");
}

/// A head whose predecessor is neither suffix nor frontier is not dominated.
#[test]
fn heads_bypassing_predecessor_misses() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [delta(&ctx, &["$topic1"]), Delta::new()];
    // Declare a frontier that does not contain $topic1's predecessor.
    let r = heads_call(&ctx, &sigma, &deltas, &["$pl"], &["$topic1"]);
    assert!(matches!(
        r,
        CheckpointResolution::Miss(CacheMissReason::HeadNotDominated(_))
    ));
}

/// A single head: the suffix topic replaces the checkpoint's. Full and cache agree.
#[test]
fn heads_single_head_update_matches_full() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [delta(&ctx, &["$topic1"])];
    let full = full_of(
        &ctx,
        &[map_of(
            &ctx,
            &[&SHARED[..], &["$bob_ban", "$topic1"]].concat(),
        )],
    );
    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic1"]) {
        CheckpointResolution::Hit(s) => assert_eq!(s, full),
        CheckpointResolution::Miss(r) => panic!("expected hit, got miss {r:?}"),
    }
}

/// Matrix soft-failed events remain in the DAG and participate in resolution
/// like ordinary events. The checkpoint cache must therefore include a
/// soft-failed suffix state event in its candidate set.
#[test]
fn heads_soft_failed_suffix_event_matches_full_resolution() {
    let mut events = base_events();
    let mut soft = evs(
        "$topic_soft",
        "m.room.topic",
        "",
        ALICE,
        &["$topic0"],
        &["$create", "$alice_join", "$pl"],
        15,
        json!({"topic": "soft-failed but retained"}),
    );
    soft.soft_fail = true;
    events.push(soft);
    let ctx = ctx_of(events);
    let sigma = sigma_of(&ctx);
    let deltas = [delta(&ctx, &["$topic_soft"])];
    let full = full_of(
        &ctx,
        &[map_of(
            &ctx,
            &[&SHARED[..], &["$bob_ban", "$topic_soft"]].concat(),
        )],
    );

    assert_eq!(
        full.get(&key_of(&ctx["$topic_soft"])),
        Some(&"$topic_soft".to_owned())
    );
    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic_soft"]) {
        CheckpointResolution::Hit(s) => assert_eq!(s, full),
        CheckpointResolution::Miss(r) => panic!("expected hit, got miss {r:?}"),
    }
}

/// Trap 1: no post-hoc restoration. When every head replaces the checkpoint
/// key with an unauthorized event, full v2.1 drops the key; the cache path must
/// drop it too instead of resurrecting `$topic0`.
#[test]
fn heads_all_replace_with_rejected_events_drops_key() {
    let mut events = base_events();
    let bad1 = evs(
        "$topic_bad1",
        "m.room.topic",
        "",
        BOB,
        &["$topic0"],
        &["$create", "$alice_join", "$pl"],
        60,
        json!({"topic": "bad1"}),
    );
    let bad2 = evs(
        "$topic_bad2",
        "m.room.topic",
        "",
        BOB,
        &["$topic0"],
        &["$create", "$alice_join", "$pl"],
        61,
        json!({"topic": "bad2"}),
    );
    events.push(bad1.clone());
    events.push(bad2.clone());
    let ctx = ctx_of(events);

    let sigma = map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic0"]].concat());
    let delta1 = delta(&ctx, &["$topic_bad1"]);
    let delta2 = delta(&ctx, &["$topic_bad2"]);
    let full = full_of(
        &ctx,
        &[
            map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic_bad1"]].concat()),
            map_of(&ctx, &[&SHARED[..], &["$bob_ban", "$topic_bad2"]].concat()),
        ],
    );

    let resolution = heads_call(
        &ctx,
        &sigma,
        &[delta1, delta2],
        &["$topic0"],
        &["$topic_bad1", "$topic_bad2"],
    );
    match resolution {
        CheckpointResolution::Hit(s) => {
            assert_eq!(s, full);
            assert_eq!(s.get(&key_of(&ctx["$topic0"])), None);
        }
        CheckpointResolution::Miss(r) => panic!("expected hit, got miss {r:?}"),
    }
}

/// Deterministic differential fuzzing for the branch-local cache boundary.
///
/// Each seed selects a small DAG shape: safe concurrent topic edits (including
/// backdated and asymmetric heads), a stale auth edge, a missing auth event, a
/// predecessor bypass, or a contested checkpoint auth key. Only `Hit` results
/// are compared with full resolution; every `Miss` is counted by reason.
#[test]
#[allow(
    clippy::arithmetic_side_effects,
    clippy::items_after_statements,
    clippy::too_many_lines
)]
fn checkpoint_heads_deterministic_differential_fuzz() {
    use std::collections::BTreeMap;

    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut hits = 0;
    const CASES: usize = 600;

    for seed in 0..CASES {
        let mut ctx = dag().ctx;
        let state = map_of(&ctx, &["$create", "$join", "$pl", "$topic0"]);
        let mut deltas = Vec::new();
        let mut suffix = Vec::new();
        let mut full_heads = Vec::new();
        let heads = 2 + (seed % 3);
        let mode = seed % 6;

        for head in 0..heads {
            let id = format!("$fuzz_{seed}_{head}");
            let mut event = evs(
                &id,
                "m.room.topic",
                "",
                ALICE,
                &["$topic0"],
                &["$create", "$join", "$pl"],
                // Deliberately include timestamps before the checkpoint.
                u64::try_from((seed * 17 + head * 31) % 41).unwrap(),
                json!({"topic": format!("value-{seed}-{head}")}),
            );
            if mode == 2 && head == 0 {
                // Existing event, but not the checkpoint-selected member event.
                let old = evs(
                    "$old_join",
                    "m.room.member",
                    ALICE,
                    ALICE,
                    &["$create"],
                    &["$create"],
                    0,
                    json!({"membership": "join"}),
                );
                ctx.insert("$old_join".to_owned(), old);
                event.auth_events.push("$old_join".to_owned());
            } else if mode == 3 && head == 0 {
                event.auth_events.push("$missing_auth".to_owned());
            } else if mode == 4 && head == 0 {
                event.prev_events = vec!["$outside_frontier".to_owned()];
            }
            ctx.insert(id.clone(), event.clone());
            suffix.push(id.clone());
            let mut delta_map = Delta::new();
            delta_map.insert(key_of(&event), Some(id.clone()));
            deltas.push(delta_map);

            let mut full_head = state.clone();
            full_head.insert(key_of(&event), id);
            full_heads.push(full_head);
        }

        if mode == 5 {
            // One head changes the checkpoint membership key while another
            // retains it; the auth checkpoint key must conservatively miss.
            let id = format!("$fuzz_member_{seed}");
            let event = evs(
                &id,
                "m.room.member",
                ALICE,
                ALICE,
                &["$topic0"],
                &["$create", "$join", "$pl"],
                u64::try_from(seed).unwrap(),
                json!({"membership": "join"}),
            );
            ctx.insert(id.clone(), event.clone());
            suffix.push(id.clone());
            let mut delta_map = Delta::new();
            delta_map.insert(key_of(&event), Some(id.clone()));
            for (key, value) in delta_map {
                deltas[0].insert(key, value);
            }
            full_heads[0].insert(key_of(&event), id);
        }

        let result = heads_call(
            &ctx,
            &state,
            &deltas,
            &["$topic0"],
            &suffix.iter().map(String::as_str).collect::<Vec<_>>(),
        );
        match result {
            CheckpointResolution::Hit(cached) => {
                hits += 1;
                let full = full_of(&ctx, &full_heads);
                assert_eq!(
                    cached, full,
                    "cache/full mismatch for seed {seed}, mode {mode}"
                );
                *counts.entry("Hit").or_default() += 1;
            }
            CheckpointResolution::Miss(reason) => {
                let category = match reason {
                    CacheMissReason::MissingAuthEvent(_) => "MissingAuthEvent",
                    CacheMissReason::StalePreCheckpointAuth(_) => "StalePreCheckpointAuth",
                    CacheMissReason::ContestedCheckpointAuthKey(_) => "ContestedCheckpointAuthKey",
                    CacheMissReason::AuthCrossesContestedKey(_) => "AuthCrossesContestedKey",
                    CacheMissReason::AsymmetricCheckpointAuthLeak(_) => {
                        "AsymmetricCheckpointAuthLeak"
                    }
                    CacheMissReason::MainlineBelowCheckpoint(_) => "MainlineBelowCheckpoint",
                    CacheMissReason::HeadNotDominated(_) => "HeadNotDominated",
                    CacheMissReason::NoHeads => "NoHeads",
                };
                *counts.entry(category).or_default() += 1;
            }
        }
    }

    // Modes 0/1 are positive-hit shapes and 2–5 are deliberate misses.
    assert!(hits >= CASES / 3, "unexpectedly low hit rate: {counts:?}");
    assert!(counts.contains_key("MissingAuthEvent"), "{counts:?}");
    assert!(counts.contains_key("StalePreCheckpointAuth"), "{counts:?}");
    assert!(counts.contains_key("HeadNotDominated"), "{counts:?}");
    assert!(
        counts.contains_key("ContestedCheckpointAuthKey"),
        "{counts:?}"
    );
    eprintln!("checkpoint differential fuzz: {counts:?} / {CASES} cases");
}

/// Finding A: a non-power suffix event that reaches a pre-checkpoint power
/// event only through an unconflicted auth event (here `$jr` -> `$pl_old`) does
/// not inherit that position. The mainline lookup follows only the event's own
/// direct `m.room.power_levels` auth edge, so both conflicted topics clamp to
/// `mainline.len()` and the timestamp decides. The checkpoint's mainline floor
/// must preserve exactly that relative order.
#[test]
fn heads_indirect_pl_via_unconflicted_auth_keeps_mainline_order() {
    let ctx = ctx_of(vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": ALICE, "room_version": "10"}),
        ),
        evs(
            "$aj",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl_old",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj"],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$jr",
            "m.room.join_rules",
            "",
            ALICE,
            &["$pl_old"],
            &["$create", "$aj", "$pl_old"],
            4,
            json!({"join_rule": "public"}),
        ),
        evs(
            "$pl_new",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj", "$pl_old"],
            5,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$topic0",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_new"],
            &["$create", "$aj", "$pl_new"],
            6,
            json!({"topic": "base"}),
        ),
        evs(
            "$topic1",
            "m.room.topic",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$aj", "$jr"],
            100,
            json!({"topic": "one"}),
        ),
        evs(
            "$topic2",
            "m.room.topic",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$aj"],
            10,
            json!({"topic": "two"}),
        ),
    ]);
    let sigma = map_of(&ctx, &["$create", "$aj", "$jr", "$pl_new", "$topic0"]);
    let deltas = [delta(&ctx, &["$topic1"]), delta(&ctx, &["$topic2"])];
    let full = full_of(
        &ctx,
        &[
            map_of(&ctx, &["$create", "$aj", "$jr", "$pl_new", "$topic1"]),
            map_of(&ctx, &["$create", "$aj", "$jr", "$pl_new", "$topic2"]),
        ],
    );
    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &["$topic1", "$topic2"]) {
        CheckpointResolution::Hit(state) => assert_eq!(state, full),
        CheckpointResolution::Miss(reason) => panic!("expected hit, got {reason:?}"),
    }
}

/// A power-levels event shared by every head that cites a superseded one would
/// send the bounded mainline walk below `σ`'s floor into `P \ σ`. H2 already
/// rejects any suffix citation of a stale checkpoint event, so this misses
/// before the `U_X` closure or the mainline is reached.
#[test]
fn heads_unconflicted_suffix_pl_citing_stale_pl_misses() {
    let ctx = ctx_of(vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": ALICE, "room_version": "10"}),
        ),
        evs(
            "$aj",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl_old",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj"],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$pl_new",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj", "$pl_old"],
            4,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$topic0",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_new"],
            &["$create", "$aj", "$pl_new"],
            5,
            json!({"topic": "base"}),
        ),
        evs(
            "$pl_suf",
            "m.room.power_levels",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$aj", "$pl_old"],
            6,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$topic1",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_suf"],
            &["$create", "$aj", "$pl_suf"],
            7,
            json!({"topic": "one"}),
        ),
        evs(
            "$topic2",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_suf"],
            &["$create", "$aj", "$pl_suf"],
            8,
            json!({"topic": "two"}),
        ),
    ]);
    let sigma = map_of(&ctx, &["$create", "$aj", "$pl_new", "$topic0"]);
    let deltas = [
        delta(&ctx, &["$pl_suf", "$topic1"]),
        delta(&ctx, &["$pl_suf", "$topic2"]),
    ];
    let r = heads_call(
        &ctx,
        &sigma,
        &deltas,
        &["$topic0"],
        &["$pl_suf", "$topic1", "$topic2"],
    );
    assert!(
        matches!(&r, CheckpointResolution::Miss(CacheMissReason::StalePreCheckpointAuth(id)) if id == "$pl_old"),
        "{r:?}"
    );
}

/// Room v12 events need not cite `m.room.create`, so a pruned context can drop
/// it without any auth edge noticing. That would silently disable the v12
/// creator's infinite power, so the wrapper must miss instead.
#[test]
fn heads_pruned_context_without_create_misses() {
    let mut ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    ctx.remove("$create");
    let r = heads_call(
        &ctx,
        &sigma,
        &[delta(&ctx, &["$topic1"]), Delta::new()],
        &["$topic0"],
        &["$topic1"],
    );
    assert!(
        matches!(&r, CheckpointResolution::Miss(CacheMissReason::MissingAuthEvent(id)) if id == "$create"),
        "{r:?}"
    );
}

/// The checkpoint power-level event is the mainline floor and the H4 target, so
/// a context that pages it out cannot resolve the suffix correctly either.
#[test]
fn heads_pruned_context_without_checkpoint_pl_misses() {
    let mut ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    ctx.remove("$pl");
    let r = heads_call(
        &ctx,
        &sigma,
        &[delta(&ctx, &["$topic1"]), Delta::new()],
        &["$topic0"],
        &["$topic1"],
    );
    assert!(
        matches!(&r, CheckpointResolution::Miss(CacheMissReason::MissingAuthEvent(id)) if id == "$pl"),
        "{r:?}"
    );
}

/// A unanimous suffix PL event is in `U_X`, but it cannot establish the
/// checkpoint mainline floor when its own PL auth edge points behind `σ`.
#[test]
fn heads_unconflicted_suffix_pl_below_checkpoint_misses() {
    let mut events = base_events();
    events.extend([
        evs(
            "$pl_old",
            "m.room.power_levels",
            "",
            ALICE,
            &["$alice_join"],
            &["$create", "$alice_join"],
            2,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$pl_suffix",
            "m.room.power_levels",
            "",
            ALICE,
            &["$topic0"],
            &["$create", "$alice_join", "$pl_old"],
            8,
            json!({"users": {"@alice:example.com": 100}}),
        ),
        evs(
            "$topic1",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_suffix"],
            &["$create", "$alice_join"],
            10,
            json!({"topic": "one"}),
        ),
        evs(
            "$topic2",
            "m.room.topic",
            "",
            ALICE,
            &["$pl_suffix"],
            &["$create", "$alice_join"],
            20,
            json!({"topic": "two"}),
        ),
    ]);
    let ctx = ctx_of(events);
    let sigma = sigma_of(&ctx);
    let deltas = [
        delta(&ctx, &["$pl_suffix", "$topic1"]),
        delta(&ctx, &["$pl_suffix", "$topic2"]),
    ];
    match heads_call(
        &ctx,
        &sigma,
        &deltas,
        &["$topic0"],
        &["$pl_suffix", "$topic1", "$topic2"],
    ) {
        CheckpointResolution::Miss(CacheMissReason::MainlineBelowCheckpoint(id)) => {
            assert_eq!(id, "$pl_old");
        }
        other => panic!("expected MainlineBelowCheckpoint miss, got {other:?}"),
    }
}

/// A head can lose a checkpoint key between `σ` and its head state. That is a
/// real conflict (`None` vs `σ(k)`), not an untouched key, and the cache must
/// resolve it exactly as full v2.1 does.
#[test]
fn heads_dropped_checkpoint_key_matches_full() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [drop_delta(&ctx, "$topic0"), Delta::new()];
    let mut full0 = sigma.clone();
    full0.remove(&key_of(&ctx["$topic0"]));
    let full = full_of(&ctx, &[full0, sigma.clone()]);
    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &[]) {
        CheckpointResolution::Hit(state) => assert_eq!(state, full),
        CheckpointResolution::Miss(reason) => panic!("expected hit, got {reason:?}"),
    }
}

/// When every head dropped the key, the checkpoint value must not reappear.
#[test]
fn heads_all_drop_checkpoint_key_drops_it() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [drop_delta(&ctx, "$topic0"), drop_delta(&ctx, "$topic0")];
    let mut full_head = sigma.clone();
    full_head.remove(&key_of(&ctx["$topic0"]));
    let full = full_of(&ctx, &[full_head.clone(), full_head]);
    match heads_call(&ctx, &sigma, &deltas, &["$topic0"], &[]) {
        CheckpointResolution::Hit(state) => {
            assert_eq!(state, full);
            assert!(!state.contains_key(&key_of(&ctx["$topic0"])));
        }
        CheckpointResolution::Miss(reason) => panic!("expected hit, got {reason:?}"),
    }
}

/// Dropping an auth-typed checkpoint key is contested, so H3 must miss rather
/// than let the checkpoint value decide the key.
#[test]
fn heads_dropped_auth_checkpoint_key_misses() {
    let ctx = ctx_of(base_events());
    let sigma = sigma_of(&ctx);
    let deltas = [drop_delta(&ctx, "$pl"), Delta::new()];
    let r = heads_call(&ctx, &sigma, &deltas, &["$topic0"], &[]);
    assert!(
        matches!(&r, CheckpointResolution::Miss(CacheMissReason::ContestedCheckpointAuthKey(id)) if id == "$pl"),
        "{r:?}"
    );
}

/// Unconflicted suffix state is shared auth prefix too. `$bob_name` is held by
/// both heads, so its auth closure (`$bob_join`) is in every head's chain and
/// is not in the auth difference. A prefix of `σ \ C_0` alone forgets that and
/// re-runs `$bob_join` in pass 2, resurrecting Bob after the kick/unban.
#[test]
#[allow(clippy::too_many_lines)]
fn heads_unconflicted_suffix_auth_closure_is_common_prefix() {
    let ctx = ctx_of(vec![
        evs(
            "$create",
            "m.room.create",
            "",
            ALICE,
            &[],
            &[],
            1,
            json!({"creator": ALICE, "room_version": "10"}),
        ),
        evs(
            "$aj",
            "m.room.member",
            ALICE,
            ALICE,
            &["$create"],
            &["$create"],
            2,
            json!({"membership": "join"}),
        ),
        evs(
            "$pl",
            "m.room.power_levels",
            "",
            ALICE,
            &["$aj"],
            &["$create", "$aj"],
            3,
            json!({"users": {"@alice:example.com": 100, "@bob:example.com": 50}}),
        ),
        evs(
            "$jr",
            "m.room.join_rules",
            "",
            ALICE,
            &["$pl"],
            &["$create", "$aj", "$pl"],
            4,
            json!({"join_rule": "public"}),
        ),
        evs(
            "$bob_join",
            "m.room.member",
            BOB,
            BOB,
            &["$jr"],
            &["$create", "$jr", "$pl"],
            5,
            json!({"membership": "join"}),
        ),
        evs(
            "$bob_name",
            "m.room.name",
            "",
            BOB,
            &["$bob_join"],
            &["$create", "$bob_join", "$pl"],
            6,
            json!({"name": "n"}),
        ),
        evs(
            "$bob_kick",
            "m.room.member",
            BOB,
            ALICE,
            &["$bob_name"],
            &["$create", "$aj", "$bob_join", "$pl"],
            10,
            json!({"membership": "leave"}),
        ),
        evs(
            "$bob_ban",
            "m.room.member",
            BOB,
            ALICE,
            &["$jr"],
            &["$create", "$aj", "$pl"],
            20,
            json!({"membership": "ban"}),
        ),
        evs(
            "$bob_unban",
            "m.room.member",
            BOB,
            ALICE,
            &["$bob_name", "$bob_ban"],
            &["$create", "$aj", "$bob_ban", "$pl"],
            30,
            json!({"membership": "leave"}),
        ),
    ]);
    let sigma = map_of(&ctx, &["$create", "$aj", "$pl", "$jr"]);
    let d0 = delta(&ctx, &["$bob_name", "$bob_kick"]);
    let d1 = delta(&ctx, &["$bob_name", "$bob_unban"]);
    let mut h0 = sigma.clone();
    let mut h1 = sigma.clone();
    for (k, v) in &d0 {
        if let Some(id) = v {
            h0.insert(k.clone(), id.clone());
        }
    }
    for (k, v) in &d1 {
        if let Some(id) = v {
            h1.insert(k.clone(), id.clone());
        }
    }
    let full = full_of(&ctx, &[h0, h1]);
    let r = heads_call(
        &ctx,
        &sigma,
        &[d0, d1],
        &["$jr"],
        &[
            "$bob_join",
            "$bob_name",
            "$bob_kick",
            "$bob_ban",
            "$bob_unban",
        ],
    );
    match r {
        CheckpointResolution::Hit(state) => {
            assert_eq!(state, full, "Hit diverged from full v2.1");
        }
        CheckpointResolution::Miss(reason) => {
            panic!("the U_X closure case should be a cache hit, got {reason:?}");
        }
    }
}
