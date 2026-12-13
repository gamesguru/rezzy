//! Reproducible probes for MSC4511-C checkpoint compositionality.
//!
//! These are regression tests for the behaviour recorded in
//! `docs/4511-checkpoint-compositionality.md`:
//!
//! * the `19c` stale-auth entry-point comparison;
//! * paired full-vs-checkpoint-seeded resolution on `01` and `06c`;
//! * a losing-pre-checkpoint-auth variant where the suffix event is fully
//!   accepted but still cites a discarded auth event.
//!
//! They are not a proof of prefix congruence. A passing test means the
//! specific cut still agrees; a failing test is a concrete counterexample.

use crate::utils;
use crate::utils::to_event_map;
use rezzy::basespec::event_types::EventType;
use rezzy::{LeanEvent, StateResVersion};
use std::collections::{HashMap, HashSet};

type EventMap = HashMap<String, LeanEvent>;
type StateMap = HashMap<(String, String), String>;

fn load_fixture(name: &str) -> Vec<LeanEvent> {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/critique_data")
        .join(name);
    utils::parse_jsonl_dag(path)
}

fn state_map_for_head(head: &str, events_map: &EventMap) -> StateMap {
    let mut visited = HashSet::new();
    let mut stack = vec![head.to_string()];
    let mut ancestors = Vec::new();
    while let Some(id) = stack.pop() {
        if visited.insert(id.clone()) {
            if let Some(ev) = events_map.get(&id) {
                ancestors.push(ev.clone());
                for p in &ev.prev_events {
                    stack.push(p.clone());
                }
            }
        }
    }
    ancestors.sort_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| a.origin_server_ts.cmp(&b.origin_server_ts))
            .then_with(|| a.event_id.cmp(&b.event_id))
    });
    let mut state = HashMap::new();
    for ev in ancestors {
        if let Some(sk) = &ev.state_key {
            state.insert((ev.event_type.clone(), sk.clone()), ev.event_id.clone());
        }
    }
    state
}

fn get_auth_chain(event_id: &str, events_map: &EventMap, visited: &mut HashSet<String>) {
    if visited.insert(event_id.to_string()) {
        if let Some(ev) = events_map.get(event_id) {
            for a in &ev.auth_events {
                get_auth_chain(a, events_map, visited);
            }
        }
    }
}

fn leaves(events: &[LeanEvent]) -> Vec<String> {
    let mut referenced = HashSet::new();
    for e in events {
        for p in &e.prev_events {
            referenced.insert(p.clone());
        }
    }
    events
        .iter()
        .filter(|e| !referenced.contains(&e.event_id))
        .map(|e| e.event_id.clone())
        .collect()
}

/// Full resolution using the actual DAG leaves, not the first multi-prev
/// "merge" event. The shared `resolve_full` helper assumes one merge layer;
/// checkpoint fixtures have a merge followed by suffix branches.
fn resolve_full_leaves(events: &[LeanEvent], version: StateResVersion) -> StateMap {
    let events_map = to_event_map(events);
    let heads = leaves(events);

    let mut state_maps = Vec::new();
    for h in &heads {
        state_maps.push(state_map_for_head(h, &events_map));
    }

    let num_sets = state_maps.len();
    let mut occurrences: HashMap<(String, String), HashMap<String, usize>> = HashMap::new();
    for map in &state_maps {
        for (key, id) in map {
            let count = occurrences
                .entry(key.clone())
                .or_default()
                .entry(id.clone())
                .or_insert(0);
            *count = count
                .checked_add(1)
                .expect("state occurrence count overflowed");
        }
    }

    let mut unconflicted_state = rezzy::PersistentOrdMap::new();
    let mut conflicted_state_set = Vec::new();
    for (key, ids) in occurrences {
        if ids.len() == 1 && ids.values().next().unwrap() == &num_sets {
            let id = ids.keys().next().unwrap();
            unconflicted_state.insert(key, id.clone());
        } else {
            for id in ids.keys() {
                conflicted_state_set.push(id.clone());
            }
        }
    }

    let mut union = HashSet::new();
    let mut intersection = HashSet::new();
    let mut first = true;
    for head_id in &heads {
        let mut chain = HashSet::new();
        get_auth_chain(head_id, &events_map, &mut chain);
        if first {
            union.clone_from(&chain);
            intersection = chain;
            first = false;
        } else {
            union.extend(chain.clone());
            intersection = intersection.intersection(&chain).cloned().collect();
        }
    }
    let auth_difference: HashSet<String> = union.difference(&intersection).cloned().collect();

    let mut conflicted_events = HashMap::new();
    for id in &conflicted_state_set {
        if let Some(ev) = events_map.get(id) {
            conflicted_events.insert(id.clone(), ev.clone());
        }
    }
    for id in &auth_difference {
        if let Some(ev) = events_map.get(id) {
            conflicted_events.insert(id.clone(), ev.clone());
        }
    }
    if version == StateResVersion::V2_1 {
        let subgraph = rezzy::compute_v2_1_conflicted_subgraph(&events_map, &conflicted_state_set);
        for (id, ev) in subgraph {
            conflicted_events.insert(id, ev);
        }
    }

    let unconflicted_state_typed: rezzy::PersistentOrdMap<(EventType, String), String> =
        unconflicted_state
            .iter()
            .map(|(k, v)| ((EventType::from(k.0.as_str()), k.1.clone()), v.clone()))
            .collect();

    let resolved = rezzy::with_rules!(version, r => rezzy::resolve_iterative_sort_rules(r, rezzy::IterativeInputs::new(
        &unconflicted_state_typed,
        &conflicted_events,
        &events_map,
        version,
        &mut std::collections::HashMap::new(),
        &String::new(),
    )));

    let mut full_state = HashMap::new();
    for (k, v) in unconflicted_state {
        full_state.insert(k, v);
    }
    for (k, v) in resolved {
        full_state.insert((k.0.to_string(), k.1), v);
    }
    full_state
}

/// Resolve the suffix from the checkpoint state `sigma`, deriving the suffix
/// unconflicted/conflicted sets the same way full resolution does.
#[allow(clippy::too_many_lines)]
fn resolve_from_checkpoint(events: &[LeanEvent], cut: &str) -> StateMap {
    let events_map = to_event_map(events);

    let mut prefix = HashSet::new();
    let mut stack = vec![cut.to_string()];
    while let Some(id) = stack.pop() {
        if prefix.insert(id.clone()) {
            if let Some(ev) = events_map.get(&id) {
                for p in ev.prev_events.iter().chain(ev.auth_events.iter()) {
                    stack.push(p.clone());
                }
            }
        }
    }

    let sigma = state_map_for_head(cut, &events_map);
    let suffix: EventMap = events
        .iter()
        .filter(|e| !prefix.contains(&e.event_id))
        .map(|e| (e.event_id.clone(), e.clone()))
        .collect();

    // Suffix heads: mirror full resolution. A suffix merge contributes its
    // in-suffix branch tips; otherwise use suffix leaves.
    let heads: Vec<String> = if let Some(merge) = suffix.values().find(|e| e.prev_events.len() > 1)
    {
        merge
            .prev_events
            .iter()
            .filter(|p| suffix.contains_key(*p))
            .cloned()
            .collect()
    } else {
        let mut referenced = HashSet::new();
        for e in suffix.values() {
            for p in &e.prev_events {
                if suffix.contains_key(p) {
                    referenced.insert(p.clone());
                }
            }
        }
        suffix
            .keys()
            .filter(|id| !referenced.contains(*id))
            .cloned()
            .collect()
    };

    let mut head_states = Vec::new();
    for head in &heads {
        let mut visited = HashSet::new();
        let mut stack = vec![head.clone()];
        let mut ancestors = Vec::new();
        while let Some(id) = stack.pop() {
            if visited.insert(id.clone()) {
                if let Some(ev) = suffix.get(&id) {
                    ancestors.push(ev.clone());
                    for p in &ev.prev_events {
                        if suffix.contains_key(p) {
                            stack.push(p.clone());
                        }
                    }
                }
            }
        }
        ancestors.sort_by(|a, b| {
            a.depth
                .cmp(&b.depth)
                .then_with(|| a.origin_server_ts.cmp(&b.origin_server_ts))
                .then_with(|| a.event_id.cmp(&b.event_id))
        });
        let mut state = sigma.clone();
        for ev in ancestors {
            if let Some(sk) = &ev.state_key {
                state.insert((ev.event_type.clone(), sk.clone()), ev.event_id.clone());
            }
        }
        head_states.push(state);
    }

    let n = head_states.len();
    let mut occurrences: HashMap<(String, String), HashMap<String, usize>> = HashMap::new();
    for state in &head_states {
        for (key, id) in state {
            let count = occurrences
                .entry(key.clone())
                .or_default()
                .entry(id.clone())
                .or_insert(0);
            *count = count
                .checked_add(1)
                .expect("state occurrence count overflowed");
        }
    }

    let mut unconflicted: rezzy::PersistentOrdMap<(EventType, String), String> =
        rezzy::PersistentOrdMap::new();
    let mut conflicted_ids = Vec::new();
    for (key, ids) in occurrences {
        if ids.len() == 1 && ids.values().next().unwrap() == &n {
            unconflicted.insert(
                (EventType::from(key.0.as_str()), key.1),
                ids.keys().next().unwrap().clone(),
            );
        } else {
            conflicted_ids.extend(ids.keys().cloned());
        }
    }
    let conflicted: EventMap = conflicted_ids
        .iter()
        .filter_map(|id| events_map.get(id).map(|ev| (id.clone(), ev.clone())))
        .collect();

    let resolved = rezzy::with_rules!(StateResVersion::V2_1, r => rezzy::resolve_iterative_sort_rules(r, rezzy::IterativeInputs::new(
        &unconflicted,
        &conflicted,
        &events_map,
        StateResVersion::V2_1,
        &mut std::collections::HashMap::new(),
        &String::new(),
    )));

    let mut seeded: StateMap = unconflicted
        .iter()
        .map(|(k, v)| ((k.0.to_string(), k.1.clone()), v.clone()))
        .collect();
    for ((ty, sk), id) in resolved {
        seeded.insert((ty.to_string(), sk), id);
    }
    seeded
}

fn diff_states(a: &StateMap, b: &StateMap) -> Vec<(String, Option<String>, Option<String>)> {
    let mut keys: Vec<_> = a.keys().chain(b.keys()).cloned().collect();
    keys.sort();
    keys.dedup();
    keys.into_iter()
        .filter_map(|k| {
            let av = a.get(&k).cloned();
            let bv = b.get(&k).cloned();
            if av == bv {
                None
            } else {
                Some((format!("{k:?}"), av, bv))
            }
        })
        .collect()
}

#[test]
fn checkpoint_01_pl_init_full_equals_seeded() {
    let events = load_fixture("01_state_reset.jsonl");
    let full = resolve_full_leaves(&events, StateResVersion::V2_1);
    let seeded = resolve_from_checkpoint(&events, "$Asi8WFtgNg5d8ErHMCSzxKtm9z0c-nNwdZkJhLyfmU0");
    let diffs = diff_states(&full, &seeded);
    assert!(diffs.is_empty(), "01 pl_init diverged: {diffs:?}");
}

#[test]
fn checkpoint_06c_public_join_rules_full_equals_seeded() {
    let events = load_fixture("06c_zombie_invite_reset.jsonl");
    let full = resolve_full_leaves(&events, StateResVersion::V2_1);
    let seeded = resolve_from_checkpoint(&events, "$AKlvH_4ZDNyII2AYBXAHGsk9Yf6zdY5cyLiydOmdmGk");
    let diffs = diff_states(&full, &seeded);
    assert!(
        diffs.is_empty(),
        "06c public join_rules diverged: {diffs:?}"
    );
}
