//! Differential fuzzer for `resolve_from_checkpoint_heads`.
//!
//! Property: whenever the cache returns `Hit(s)`, `s` equals full v2.1
//! resolution of the per-head full states `σ ⊕ Δ_i`. `Miss` is always allowed.
//! The run also reports the hit rate and the breakdown of miss reasons, which
//! decides whether the cache is worth shipping (a cache that never hits is
//! vacuously sound).
//!
//! Deterministic (xorshift, fixed seeds). Set `CHECKPOINT_FUZZ_N` to run more.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::assigning_clones,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::explicit_iter_loop,
    clippy::format_push_string,
    clippy::too_many_lines
)]

use crate::test_lib::make_event;
use rezzy::basespec::event_types::EventType;
use rezzy::*;
use std::collections::BTreeMap;

const ALICE: &str = "@alice:example.com";
const BOB: &str = "@bob:example.com";
const CAROL: &str = "@carol:example.com";

type Map = rezzy::PersistentOrdMap<(EventType, String), String>;
type Delta = rezzy::PersistentOrdMap<(EventType, String), Option<String>>;
type Ctx = rezzy::HashMap<String, LeanEvent>;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn chance(&mut self, pct: u64) -> bool {
        self.next() % 100 < pct
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

fn key_of(e: &LeanEvent) -> (EventType, String) {
    (
        EventType::from(e.event_type.as_str()),
        e.state_key.clone().unwrap_or_default(),
    )
}

#[allow(clippy::too_many_arguments)]
fn mk(
    id: &str,
    ty: &str,
    key: &str,
    sender: &str,
    prev: &[String],
    auth: &[String],
    ts: u64,
    content: rezzy::JsonValue,
) -> LeanEvent {
    let mut e = make_event(id, ty, Some(key), sender, content);
    e.origin_server_ts = ts;
    e.power_level = if sender == ALICE { 100 } else { 0 };
    e.prev_events = prev.to_vec();
    e.auth_events = auth.to_vec();
    e
}

fn s(x: &str) -> String {
    x.to_owned()
}

struct Case {
    ctx: Ctx,
    sigma: Map,
    frontier: Vec<String>,
    suffix: Vec<String>,
    deltas: Vec<Delta>,
    member_chain: bool,
}

fn gen(seed: u64) -> Case {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut evs: Vec<LeanEvent> = Vec::new();
    let bob_pl = if r.chance(30) { 50 } else { 0 };
    let invite_only = r.chance(40);

    // ---- prefix P (linear) ----
    evs.push(mk(
        "$create",
        "m.room.create",
        "",
        ALICE,
        &[],
        &[],
        1,
        json!({"creator": "@alice:example.com", "room_version": "10"}),
    ));
    evs.push(mk(
        "$aj",
        "m.room.member",
        ALICE,
        ALICE,
        &[s("$create")],
        &[s("$create")],
        2,
        json!({"membership": "join"}),
    ));
    let users = if bob_pl > 0 {
        json!({"@alice:example.com": 100, "@bob:example.com": bob_pl})
    } else {
        json!({"@alice:example.com": 100})
    };
    // Prefix churn: an older power-levels event that the checkpoint replaced.
    // Checkpoint events may still cite it (stale auth behind σ).
    let pl_old = r.chance(40);
    if pl_old {
        evs.push(mk(
            "$pl_old",
            "m.room.power_levels",
            "",
            ALICE,
            &[s("$aj")],
            &[s("$create"), s("$aj")],
            3,
            json!({"users": {"@alice:example.com": 100}}),
        ));
    }
    let pl_prev = if pl_old { "$pl_old" } else { "$aj" };
    evs.push(mk(
        "$pl",
        "m.room.power_levels",
        "",
        ALICE,
        &[s(pl_prev)],
        &[s("$create"), s("$aj")],
        3,
        json!({"users": users}),
    ));
    let jr0 = if invite_only { "invite" } else { "public" };
    evs.push(mk(
        "$jr",
        "m.room.join_rules",
        "",
        ALICE,
        &[s("$pl")],
        &[s("$create"), s("$aj"), s("$pl")],
        4,
        json!({"join_rule": jr0}),
    ));
    let mut sigma_ids = vec![s("$create"), s("$aj"), s("$pl"), s("$jr")];
    let mut last = s("$jr");
    let mut ts = 5;
    let mut bob_ev = None;
    if invite_only {
        evs.push(mk(
            "$bob_inv",
            "m.room.member",
            BOB,
            ALICE,
            &[last.clone()],
            &[s("$create"), s("$aj"), s("$pl"), s("$jr")],
            ts,
            json!({"membership": "invite"}),
        ));
        last = s("$bob_inv");
        ts += 1;
    }
    // Bob's checkpoint-time membership: join / ban / leave / none.
    match r.below(4) {
        0 | 1 => {
            let auth = if invite_only {
                vec![s("$create"), s("$jr"), s("$pl"), s("$bob_inv")]
            } else {
                vec![s("$create"), s("$jr"), s("$pl")]
            };
            evs.push(mk(
                "$bob_join",
                "m.room.member",
                BOB,
                BOB,
                &[last.clone()],
                &auth,
                ts,
                json!({"membership": "join"}),
            ));
            last = s("$bob_join");
            ts += 1;
            bob_ev = Some(s("$bob_join"));
            if r.chance(50) {
                evs.push(mk(
                    "$bob_ban",
                    "m.room.member",
                    BOB,
                    ALICE,
                    &[last.clone()],
                    &[s("$create"), s("$aj"), s("$pl"), s("$bob_join")],
                    ts,
                    json!({"membership": "ban"}),
                ));
                last = s("$bob_ban");
                bob_ev = Some(s("$bob_ban"));
            }
        }
        2 => {
            evs.push(mk(
                "$bob_join",
                "m.room.member",
                BOB,
                BOB,
                &[last.clone()],
                &[s("$create"), s("$jr"), s("$pl")],
                ts,
                json!({"membership": "join"}),
            ));
            evs.push(mk(
                "$bob_leave",
                "m.room.member",
                BOB,
                BOB,
                &[s("$bob_join")],
                &[s("$create"), s("$pl"), s("$bob_join")],
                ts + 1,
                json!({"membership": "leave"}),
            ));
            last = s("$bob_leave");
            bob_ev = Some(s("$bob_leave"));
        }
        _ => {}
    }
    if let Some(b) = &bob_ev {
        sigma_ids.push(b.clone());
    }
    if invite_only && bob_ev.is_none() {
        sigma_ids.push(s("$bob_inv"));
    }
    let pl_auth = vec![s("$create"), s("$aj"), s("$pl")];
    // Checkpoint events citing the superseded power-levels event.
    let stale_pl_auth = vec![s("$create"), s("$aj"), s("$pl_old")];
    let topic_auth = if pl_old && r.chance(50) {
        &stale_pl_auth
    } else {
        &pl_auth
    };
    evs.push(mk(
        "$topic0",
        "m.room.topic",
        "",
        ALICE,
        &[last.clone()],
        topic_auth,
        50,
        json!({"topic": "t0"}),
    ));
    sigma_ids.push(s("$topic0"));
    let mut frontier = vec![s("$topic0")];
    if r.chance(50) {
        evs.push(mk(
            "$name0",
            "m.room.name",
            "",
            ALICE,
            &[s("$topic0")],
            if pl_old && r.chance(50) {
                &stale_pl_auth
            } else {
                &pl_auth
            },
            51,
            json!({"name": "n0"}),
        ));
        sigma_ids.push(s("$name0"));
        frontier = vec![s("$name0")];
    }
    let prefix_ids: Vec<String> = evs.iter().map(|e| e.event_id.clone()).collect();

    // ---- suffix X (branching) ----
    // Force a multi-step member chain in some public rooms. `$x1` (the name
    // event) is shared by both eventual heads while the membership key
    // diverges, exercising the auth closure of unconflicted suffix state.
    let member_chain = !invite_only && bob_ev.is_none() && r.chance(20);
    let n = if member_chain {
        5 + r.below(2)
    } else {
        1 + r.below(6)
    };
    let mut suffix: Vec<String> = Vec::new();
    let mut suffix_pl: Vec<String> = Vec::new();
    let mut suffix_members: Vec<String> = Vec::new();
    let mut last_bob_member: Option<String> = None;
    for i in 0..n {
        let id = format!("$x{i}");
        // prev: nonempty random subset of frontier ∪ earlier suffix events.
        let mut pool: Vec<String> = frontier.clone();
        pool.extend(suffix.iter().cloned());
        let mut prev: Vec<String> = Vec::new();
        if member_chain && i < 5 {
            prev = match i {
                0 | 3 => frontier.clone(),
                1 => vec![s("$x0")],
                2 => vec![s("$x1")],
                _ => vec![s("$x1"), s("$x3")],
            };
        } else {
            for p in &pool {
                if r.chance(35) {
                    prev.push(p.clone());
                }
            }
            if prev.is_empty() {
                prev.push(r.pick(&pool).clone());
            }
            // Rarely cite a prefix event that is not on the frontier (bypass).
            if r.chance(4) {
                prev.push(r.pick(&prefix_ids).clone());
            }
        }
        let ets = 1 + r.below(100) as u64; // may be backdated before the cut
        let kind = if member_chain && i < 5 {
            [3, 2, 4, 4, 4][i]
        } else {
            r.below(8)
        };
        // Fresh-ish auth, with random staleness / omission.
        let mut auth = vec![s("$create")];
        let mut pl_ref = s("$pl");
        if !suffix_pl.is_empty() && r.chance(60) {
            pl_ref = r.pick(&suffix_pl).clone();
        }
        auth.push(pl_ref);
        let random_sender = if r.chance(70) { ALICE } else { BOB };
        let sender = if member_chain && i < 2 {
            BOB
        } else if member_chain && i < 5 {
            ALICE
        } else {
            random_sender
        };
        let sender_join = if sender == ALICE {
            s("$aj")
        } else if let Some(b) = &bob_ev {
            if r.chance(50) {
                b.clone()
            } else {
                s("$bob_join")
            }
        } else {
            s("$bob_join")
        };
        if r.chance(85) {
            auth.push(sender_join);
        }
        if r.chance(60) {
            auth.push(s("$jr"));
        }
        // Cite a suffix membership transition, not only a prefix join. An
        // unconflicted suffix state event whose closure runs through such a
        // member is shared by every head even though the member key itself may
        // be conflicted; it must stay out of the auth difference.
        if !suffix_members.is_empty() && r.chance(30) {
            auth.push(r.pick(&suffix_members).clone());
        }
        // Chain Bob's transitions (join -> kick/ban -> unban): each cites the
        // previous one, as a real client would, so the shared auth closure runs
        // through a multi-step member history.
        if (kind == 3 || kind == 4) && r.chance(60) {
            if let Some(prev_m) = &last_bob_member {
                auth.push(prev_m.clone());
            }
        }
        if member_chain && i < 5 {
            auth = match i {
                0 => vec![s("$create"), s("$jr"), s("$pl")],
                1 => vec![s("$create"), s("$x0"), s("$pl")],
                2 => vec![s("$create"), s("$aj"), s("$x0"), s("$pl")],
                3 => vec![s("$create"), s("$aj"), s("$pl")],
                _ => vec![s("$create"), s("$aj"), s("$x3"), s("$pl")],
            };
        }
        // Drop a cited event now and then.
        if !member_chain && r.chance(10) {
            let k = r.below(auth.len());
            auth.remove(k);
        }
        // Only keep citations that exist in the context (built below); stale
        // ones that exist are the interesting ones. `$bob_join` may not exist.
        let e = match kind {
            0 | 1 => mk(
                &id,
                "m.room.topic",
                "",
                sender,
                &prev,
                &auth,
                ets,
                json!({"topic": format!("x{i}")}),
            ),
            2 => mk(
                &id,
                "m.room.name",
                "",
                sender,
                &prev,
                &auth,
                ets,
                json!({"name": format!("x{i}")}),
            ),
            3 => {
                let m = if member_chain && i == 0 {
                    "join"
                } else {
                    *r.pick(&["join", "leave"])
                };
                suffix_members.push(id.clone());
                last_bob_member = Some(id.clone());
                mk(
                    &id,
                    "m.room.member",
                    BOB,
                    BOB,
                    &prev,
                    &auth,
                    ets,
                    json!({"membership": m}),
                )
            }
            4 => {
                let m = if member_chain && i == 3 {
                    "ban"
                } else if member_chain && (i == 2 || i == 4) {
                    "leave"
                } else {
                    *r.pick(&["ban", "leave", "invite"])
                };
                suffix_members.push(id.clone());
                last_bob_member = Some(id.clone());
                mk(
                    &id,
                    "m.room.member",
                    BOB,
                    ALICE,
                    &prev,
                    &auth,
                    ets,
                    json!({"membership": m}),
                )
            }
            5 => {
                suffix_members.push(id.clone());
                mk(
                    &id,
                    "m.room.member",
                    CAROL,
                    CAROL,
                    &prev,
                    &auth,
                    ets,
                    json!({"membership": "join"}),
                )
            }
            6 => {
                let bp = *r.pick(&[0i64, 50, 100]);
                suffix_pl.push(id.clone());
                mk(
                    &id,
                    "m.room.power_levels",
                    "",
                    sender,
                    &prev,
                    &auth,
                    ets,
                    json!({"users": {"@alice:example.com": 100, "@bob:example.com": bp}}),
                )
            }
            _ => {
                let jr = *r.pick(&["public", "invite"]);
                mk(
                    &id,
                    "m.room.join_rules",
                    "",
                    sender,
                    &prev,
                    &auth,
                    ets,
                    json!({"join_rule": jr}),
                )
            }
        };
        suffix.push(id);
        evs.push(e);
    }

    // Drop citations of events that don't exist (e.g. $bob_join when Bob never joined)
    // for most cases; keep a few so the missing-auth miss path is exercised.
    let exists: std::collections::BTreeSet<String> =
        evs.iter().map(|e| e.event_id.clone()).collect();
    let suffix_set: std::collections::BTreeSet<String> = suffix.iter().cloned().collect();
    for e in &mut evs {
        // The prefix is assumed complete (the cache never walks it); only
        // suffix events may carry dangling citations.
        if !suffix_set.contains(&e.event_id) || r.chance(95) {
            e.auth_events.retain(|a| exists.contains(a));
        }
    }
    let ctx: Ctx = evs.into_iter().map(|e| (e.event_id.clone(), e)).collect();

    // ---- σ and per-head deltas ----
    let mut sigma = Map::new();
    for id in &sigma_ids {
        sigma.insert(key_of(&ctx[id]), id.clone());
    }
    let in_suffix: std::collections::BTreeSet<&String> = suffix.iter().collect();
    let mut has_child = std::collections::BTreeSet::new();
    for id in &suffix {
        for p in &ctx[id].prev_events {
            has_child.insert(p.clone());
        }
    }
    let leaves: Vec<&String> = suffix.iter().filter(|i| !has_child.contains(*i)).collect();
    // Occasionally make every head drop the same auth checkpoint key, which
    // exercises the unanimous-drop path against full resolution.
    let auth_droppable: Vec<String> = sigma_ids
        .iter()
        .filter(|id| {
            matches!(
                ctx[*id].event_type.as_str(),
                "m.room.member" | "m.room.power_levels" | "m.room.join_rules"
            )
        })
        .cloned()
        .collect();
    let all_drop_key: Option<(EventType, String)> = if !auth_droppable.is_empty() && r.chance(10) {
        let victim = r.pick(&auth_droppable).clone();
        Some(key_of(&ctx[&victim]))
    } else {
        None
    };
    let mut deltas: Vec<Delta> = Vec::new();
    for leaf in &leaves {
        // Ancestors-or-self within the suffix, applied in index (topological) order.
        let mut anc = std::collections::BTreeSet::new();
        let mut stack = vec![(*leaf).clone()];
        while let Some(x) = stack.pop() {
            if !in_suffix.contains(&x) || !anc.insert(x.clone()) {
                continue;
            }
            stack.extend(ctx[&x].prev_events.iter().cloned());
        }
        let mut d = Delta::new();
        for id in &suffix {
            if anc.contains(id) {
                d.insert(key_of(&ctx[id]), Some(id.clone()));
            }
        }
        // A head can also lose a checkpoint key in an intermediate suffix
        // merge. `None` represents the drop and the full path applies the same
        // removal. Auth keys are droppable too: a drop on one head makes the key
        // contested (H3), and a drop on every head must still not resurrect
        // `σ(k)` through a stale citation.
        let droppable: Vec<String> = sigma_ids
            .iter()
            .filter(|id| {
                matches!(
                    ctx[*id].event_type.as_str(),
                    "m.room.topic"
                        | "m.room.name"
                        | "m.room.member"
                        | "m.room.power_levels"
                        | "m.room.join_rules"
                )
            })
            .cloned()
            .collect();
        if !droppable.is_empty() && r.chance(20) {
            let victim = r.pick(&droppable).clone();
            let key = key_of(&ctx[&victim]);
            if !d.contains_key(&key) {
                d.insert(key, None);
            }
        }
        if let Some(key) = &all_drop_key {
            if !d.contains_key(key) {
                d.insert(key.clone(), None);
            }
        }
        deltas.push(d);
    }
    // Sometimes a head that did not move at all (still the frontier).
    if r.chance(30) {
        let mut empty = Delta::new();
        if let Some(key) = &all_drop_key {
            empty.insert(key.clone(), None);
        }
        deltas.push(empty);
    }
    Case {
        ctx,
        sigma,
        frontier,
        suffix,
        deltas,
        member_chain,
    }
}

fn full_of(c: &Case) -> Map {
    let heads: Vec<Map> = c
        .deltas
        .iter()
        .map(|d| {
            let mut m = c.sigma.clone();
            for (k, v) in d.iter() {
                match v {
                    Some(id) => {
                        m.insert(k.clone(), id.clone());
                    }
                    None => {
                        m.remove(k);
                    }
                }
            }
            m
        })
        .collect();
    rezzy::with_rules!(StateResVersion::V2_1, rules =>
        rezzy::resolve_state_maps_with(rules, &heads, &c.ctx, StateResVersion::V2_1))
}

/// Full resolution, or a sentinel map when the generated context makes it
/// panic (a missing prefix event). Used only for comparing hits.
fn full_or_marker(c: &Case) -> Map {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| full_of(c))).unwrap_or_else(|_| {
        let mut m = Map::new();
        m.insert(
            (EventType::from("PANIC"), String::new()),
            "full-panicked".into(),
        );
        m
    })
}

/// The same case with only the checkpoint state and the suffix retained: no
/// pre-checkpoint event outside `σ` is available to the cache.
fn pruned_ctx(c: &Case) -> Ctx {
    let mut out = Ctx::default();
    for id in c.sigma.values().chain(c.suffix.iter()) {
        if let Some(e) = c.ctx.get(id) {
            out.insert(id.clone(), e.clone());
        }
    }
    out
}

#[test]
fn checkpoint_heads_hits_equal_full_resolution() {
    let n: u64 = std::env::var("CHECKPOINT_FUZZ_N")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5000);
    let (mut hits, mut misses) = (0u64, 0u64);
    let mut pruned_hits = 0u64;
    let mut member_chain_cases = 0u64;
    let mut reasons: BTreeMap<String, u64> = BTreeMap::new();
    let mut bad: Vec<String> = Vec::new();
    for seed in 1..=n {
        let c = gen(seed);
        member_chain_cases += u64::from(c.member_chain);
        let res = rezzy::resolve_from_checkpoint_heads(
            &c.sigma,
            &c.deltas,
            &c.frontier,
            &c.suffix,
            &c.ctx,
            StateResVersion::V2_1,
        );
        // The same lookup against a bundle with every pre-checkpoint event
        // outside the checkpoint state removed. A hit must still match full
        // resolution over the complete prefix.
        let pruned = pruned_ctx(&c);
        let pruned_res = rezzy::resolve_from_checkpoint_heads(
            &c.sigma,
            &c.deltas,
            &c.frontier,
            &c.suffix,
            &pruned,
            StateResVersion::V2_1,
        );
        if let CheckpointResolution::Hit(got) = &pruned_res {
            pruned_hits += 1;
            let want = full_or_marker(&c);
            if *got != want {
                bad.push(format!(
                    "seed {seed}: pruned-context hit != full\n  got  {got:?}\n  want {want:?}"
                ));
            }
        }
        match res {
            CheckpointResolution::Hit(got) => {
                hits += 1;
                let want = full_or_marker(&c);
                if got != want && bad.len() < 5 {
                    let mut dump =
                        format!("seed {seed}: hit != full\n  got  {got:?}\n  want {want:?}\n");
                    for id in c.suffix.iter() {
                        let e = &c.ctx[id];
                        dump += &format!(
                            "  {id} {} {:?} by {} ts {} prev {:?} auth {:?} {}\n",
                            e.event_type,
                            e.state_key,
                            e.sender,
                            e.origin_server_ts,
                            e.prev_events,
                            e.auth_events,
                            e.content
                        );
                    }
                    dump += &format!("  sigma {:?}\n  deltas {:?}\n", c.sigma, c.deltas);
                    bad.push(dump);
                }
                if got != want {
                    *reasons.entry("DIVERGENT_HIT".into()).or_default() += 1;
                }
            }
            CheckpointResolution::Miss(m) => {
                misses += 1;
                let name = format!("{m:?}");
                let name = name.split('(').next().unwrap_or("?").to_owned();
                *reasons.entry(name).or_default() += 1;
            }
        }
    }
    eprintln!(
        "checkpoint fuzz: n={n} hits={hits} ({:.1}%) pruned_hits={pruned_hits} misses={misses} member_chains={member_chain_cases}",
        100.0 * hits as f64 / n as f64
    );
    for (k, v) in &reasons {
        eprintln!("  {k}: {v}");
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert!(hits > 0, "cache never hit: soundness is vacuous");
    assert!(pruned_hits > 0, "pruned-context cache never hit");
    assert!(
        member_chain_cases > 0,
        "member-chain branch was not generated"
    );
}
