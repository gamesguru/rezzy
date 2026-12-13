// Copyright 2026 Shane Jaroch
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Checkpoint / partial-join seeding for the iterative resolver.
//!
//! [`resolve_iterative_sort_rules`](super::iterative::resolve_iterative_sort_rules)
//! expects `unconflicted_state` and `conflicted_events` to be key-disjoint:
//! the final merge gives unconflicted values precedence, so a stale checkpoint
//! value left in `unconflicted_state` for a key that the suffix also updates
//! silently shadows the suffix winner.
//!
//! [`resolve_from_checkpoint_rules`] derives the seed from the trusted
//! checkpoint snapshot: every `(type, state_key)` touched by a supplied suffix
//! event is removed from the unconflicted base and left to the suffix events
//! to decide. If every suffix candidate for a contested key is rejected, the
//! checkpoint's value is restored, because the checkpoint remains the
//! authoritative state behind the cut.
//!
//! # Known limitation: not equivalent to full resolution
//!
//! This helper takes a flat set of suffix events, so it cannot tell which
//! heads changed a contested key and which kept the checkpoint value. It
//! therefore (1) never offers the checkpoint value as a competing candidate,
//! so a backdated suffix event can beat it, and (2) removes contested keys,
//! including `m.room.member` and `m.room.power_levels`, from the base during
//! iterative auth, so a suffix event can be auth-checked as if the checkpoint's
//! ban or power levels did not exist. See
//! `tests/unit/test_partial_join_contract.rs`
//! (`checkpoint_wrapper_diverges_*`). Do not use it where the suffix may touch
//! auth keys decided at the checkpoint until it takes per-head deltas.

use crate::basespec::event_types::EventType;
use crate::basespec::rezzy_types::{EventContent, EventId, LeanEvent, StateKey, StateResVersion};
use crate::basespec::rules::{Rules, Stable};
use crate::resolve::iterative::{resolve_iterative_sort_rules, IterativeInputs};
use crate::state::SharedState;
use crate::{FastSet, HashMap};
use alloc::vec::Vec;
use core::borrow::Borrow;
use core::hash::BuildHasher;

/// Pruned base, the keys the suffix contests, and the checkpoint values to
/// restore if no suffix candidate wins them.
type CheckpointSeed<Id, K> = (
    SharedState<Id, K>,
    FastSet<(EventType, K)>,
    Vec<((EventType, K), Id)>,
);

/// Removes every `(type, state_key)` touched by `suffix_events` from the
/// checkpoint base, so the base stays disjoint from the suffix conflict set.
///
/// Returns the pruned base together with the contested keys and the checkpoint
/// values that should be restored if no suffix candidate wins them.
fn seed_from_checkpoint<Id, C, K, S>(
    checkpoint_state: &SharedState<Id, K>,
    suffix_events: &HashMap<Id, LeanEvent<Id, C, K>, S>,
) -> CheckpointSeed<Id, K>
where
    Id: Clone,
    C: Clone,
    K: StateKey + Clone + Ord,
    S: BuildHasher,
{
    let mut contested: FastSet<(EventType, K)> = FastSet::default();
    for event in suffix_events.values() {
        if let Some(state_key) = event.state_key.as_ref() {
            contested.insert((
                EventType::from(event.event_type.as_str()),
                state_key.clone(),
            ));
        }
    }

    let mut base = SharedState::new();
    let mut checkpoint_values = Vec::new();
    for (key, id) in checkpoint_state {
        if contested.contains(key) {
            checkpoint_values.push((key.clone(), id.clone()));
        } else {
            base.insert(key.clone(), id.clone());
        }
    }

    (base, contested, checkpoint_values)
}

/// Resolves a suffix from a trusted checkpoint snapshot.
///
/// `checkpoint_state` is the resolved state at the cut. `suffix_events` are the
/// events after the cut that compete for state; their auth chain must be
/// present in `auth_context`. Keys touched by `suffix_events` are taken out of
/// the unconflicted base and resolved from the suffix alone.
///
/// This is the checkpoint counterpart of
/// [`resolve_iterative_sort_rules`]; it keeps the resolver's key-disjointness
/// contract instead of asking callers to hand-split snapshot keys.
#[must_use]
#[allow(clippy::implicit_hasher)]
#[deprecated(
    note = "diverges from full resolution on auth keys and asymmetric heads; use resolve_from_checkpoint_heads"
)]
pub fn resolve_from_checkpoint_rules<
    R: Rules,
    Id: EventId,
    C: EventContent + Clone,
    K: StateKey + Clone + Ord,
    S1: BuildHasher,
    S2: BuildHasher,
    Spl: BuildHasher,
>(
    rules: R,
    checkpoint_state: &SharedState<Id, K>,
    suffix_events: &HashMap<Id, LeanEvent<Id, C, K>, S1>,
    auth_context: &HashMap<Id, LeanEvent<Id, C, K>, S2>,
    version: StateResVersion,
    pl_cache: &mut HashMap<Id, i64, Spl>,
    empty_key: &K,
) -> SharedState<Id, K>
where
    for<'q> (EventType, K): Borrow<dyn crate::auth::StateKeyDyn + 'q>,
{
    let (unconflicted, contested, checkpoint_values) =
        seed_from_checkpoint(checkpoint_state, suffix_events);

    let mut resolved = resolve_iterative_sort_rules(
        rules,
        IterativeInputs::new(
            &unconflicted,
            suffix_events,
            auth_context,
            version,
            pl_cache,
            empty_key,
        ),
    );

    // The checkpoint is authoritative behind the cut. If every suffix
    // candidate for a contested key was rejected, fall back to its checkpoint
    // value rather than dropping the key from the resolved state.
    for (key, id) in checkpoint_values {
        if contested.contains(&key) && !resolved.contains_key(&key) {
            resolved.insert(key, id);
        }
    }

    resolved
}

/// [`resolve_from_checkpoint_rules`] with the stable rule set.
#[must_use]
#[allow(clippy::implicit_hasher, deprecated)]
#[deprecated(
    note = "diverges from full resolution on auth keys and asymmetric heads; use resolve_from_checkpoint_heads"
)]
pub fn resolve_from_checkpoint<
    Id: EventId,
    C: EventContent + Clone,
    K: StateKey + Clone + Ord,
    S1: BuildHasher,
    S2: BuildHasher,
    Spl: BuildHasher,
>(
    checkpoint_state: &SharedState<Id, K>,
    suffix_events: &HashMap<Id, LeanEvent<Id, C, K>, S1>,
    auth_context: &HashMap<Id, LeanEvent<Id, C, K>, S2>,
    version: StateResVersion,
    pl_cache: &mut HashMap<Id, i64, Spl>,
    empty_key: &K,
) -> SharedState<Id, K>
where
    for<'q> (EventType, K): Borrow<dyn crate::auth::StateKeyDyn + 'q>,
{
    #[allow(deprecated)]
    resolve_from_checkpoint_rules(
        Stable,
        checkpoint_state,
        suffix_events,
        auth_context,
        version,
        pl_cache,
        empty_key,
    )
}

// ---------------------------------------------------------------------------
// Branch-local cache with a runtime hit condition
// ---------------------------------------------------------------------------

/// Why a checkpoint-seeded resolution declined to answer. A miss is always
/// safe: the caller falls back to full-history resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheMissReason<Id> {
    /// A cited or required event is not in the supplied context.
    MissingAuthEvent(Id),
    /// An event cites history that is neither in the suffix nor the
    /// checkpoint state (a superseded or bypassing pre-checkpoint event).
    StalePreCheckpointAuth(Id),
    /// An auth-typed checkpoint event is itself contested by the suffix.
    ContestedCheckpointAuthKey(Id),
    /// An auth edge leaves the suffix and lands on a checkpoint event whose
    /// key is contested.
    AuthCrossesContestedKey(Id),
    /// A checkpoint event kept by some head cites an event outside the
    /// unconflicted checkpoint state.
    AsymmetricCheckpointAuthLeak(Id),
    /// A non-power conflicted event orders by a power-levels event below the
    /// checkpoint.
    MainlineBelowCheckpoint(Id),
    /// A suffix event has a predecessor outside the suffix and the checkpoint
    /// frontier, or a head delta names an event outside the suffix.
    HeadNotDominated(Id),
    /// No heads were supplied.
    NoHeads,
}

/// Outcome of [`resolve_from_checkpoint_heads_rules`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckpointResolution<Id> {
    /// The hit condition held; the state equals full-history resolution.
    Hit(SharedState<Id>),
    /// The hit condition failed; resolve from full history instead.
    Miss(CacheMissReason<Id>),
}

const AUTH_TYPES: [&str; 5] = [
    "m.room.create",
    "m.room.member",
    "m.room.power_levels",
    "m.room.join_rules",
    "m.room.third_party_invite",
];
const POWER_LEVELS: &str = "m.room.power_levels";

fn key_of<Id, C>(event: &LeanEvent<Id, C>) -> (EventType, alloc::string::String) {
    (
        EventType::from(event.event_type.as_str()),
        event.state_key.clone().unwrap_or_default(),
    )
}

/// Resolves the heads `checkpoint_state ⊕ head_deltas[i]` using only the
/// checkpoint and the suffix, or reports why that is not safe.
///
/// This is a cache, not a new semantics: full-history resolution remains the
/// specification. It partitions state exactly as full resolution does (a key is
/// unconflicted only if every head agrees; a head that did not touch a key
/// keeps the checkpoint value, which then competes with the others), runs the
/// same resolver, and supplies the auth difference computed over the suffix
/// alone. That is exact only when the hit checks below pass, because then no
/// event behind the checkpoint can enter the auth difference, the conflicted
/// subgraph or mainline ordering:
///
/// * **H1** every suffix event's predecessors are in the suffix or the
///   checkpoint `frontier`, and every `Some` delta value is a suffix event
///   (a `None` delta marks a key the head dropped);
/// * **H2** walking `auth_events` from each head's conflicted events, every
///   edge leaving the suffix lands on a checkpoint event that is unconflicted
///   (so its whole auth cone cancels out of the difference); a checkpoint
///   event kept by some head must cite only unconflicted checkpoint events;
/// * **H3** no auth-typed checkpoint event is itself contested;
/// * **H4** every non-power conflicted event orders by a power-levels event in
///   the suffix or the checkpoint's own.
///
/// Each `head_deltas[i]` maps keys to `Option<Id>`: an absent map entry means
/// the head retained the checkpoint value, `Some(Some(id))` means it selected
/// a suffix event, and `Some(None)` means the key was dropped by an
/// intermediate suffix merge. Thus a dropped checkpoint key participates as
/// `None` when the per-head state maps are partitioned, rather than being
/// silently restored from `σ`.
///
/// `event_context` must contain the checkpoint state events, the suffix events,
/// and every event those suffix events cite. It does not need the auth closure
/// of unconflicted checkpoint events: the auth difference treats the checkpoint
/// state as a shared prefix (`auth_difference_until_common`) and the mainline
/// walk stops at the checkpoint's resolved power-level event. `suffix_ids`
/// names the suffix.
///
/// The hit conditions are sufficient, not necessary: a miss does not mean the
/// answers would differ. The conditions are checked by the deterministic
/// differential fuzzer in `tests/unit/test_checkpoint_fuzz.rs`, not proved; see
/// `docs/4511-checkpoint-compositionality.md`.
#[must_use]
#[allow(clippy::implicit_hasher, clippy::too_many_lines)]
pub fn resolve_from_checkpoint_heads_rules<R: Rules, C: EventContent + Clone, S: BuildHasher>(
    rules: R,
    checkpoint_state: &SharedState<alloc::string::String>,
    head_deltas: &[SharedState<Option<alloc::string::String>>],
    frontier: &[alloc::string::String],
    suffix_ids: &[alloc::string::String],
    event_context: &HashMap<alloc::string::String, LeanEvent<alloc::string::String, C>, S>,
    version: StateResVersion,
) -> CheckpointResolution<alloc::string::String> {
    type Id = alloc::string::String;
    use CacheMissReason as M;
    let miss = |r| CheckpointResolution::Miss(r);
    if head_deltas.is_empty() {
        return miss(M::NoHeads);
    }
    let suffix: FastSet<&Id> = suffix_ids.iter().collect();
    let frontier: FastSet<&Id> = frontier.iter().collect();

    // H1: causal domination.
    for id in suffix_ids {
        let Some(event) = event_context.get(id) else {
            return miss(M::MissingAuthEvent(id.clone()));
        };
        for prev in &event.prev_events {
            if !suffix.contains(prev) && !frontier.contains(prev) {
                return miss(M::HeadNotDominated(prev.clone()));
            }
        }
        // Fail closed on dangling citations even in unconflicted suffix
        // events, which the chain walk below would never reach.
        for a in &event.auth_events {
            if !event_context.contains_key(a) {
                return miss(M::MissingAuthEvent(a.clone()));
            }
        }
    }
    for delta in head_deltas {
        for id in delta.values().flatten() {
            if !suffix.contains(id) {
                return miss(M::HeadNotDominated(id.clone()));
            }
        }
    }

    // Room v12 events need not cite `m.room.create` in `auth_events`, so a
    // pruned context can omit it while every other check still passes. Full
    // resolution would then lose the v12 creator's infinite power. Require the
    // checkpoint's create and power-level events to be present up front.
    if let Some(create) = checkpoint_state.get(&(
        EventType::from("m.room.create"),
        alloc::string::String::new(),
    )) {
        if !event_context.contains_key(create) {
            return miss(M::MissingAuthEvent(create.clone()));
        }
    }
    if let Some(pl) =
        checkpoint_state.get(&(EventType::from(POWER_LEVELS), alloc::string::String::new()))
    {
        if !event_context.contains_key(pl) {
            return miss(M::MissingAuthEvent(pl.clone()));
        }
    }

    // Partition exactly like full resolution: a key is conflicted unless every
    // head holds the same value (an untouched head holds the checkpoint's).
    let head_value = |i: usize, key: &(EventType, Id)| match head_deltas[i].get(key) {
        Some(Some(id)) => Some(id.clone()),
        Some(None) => None,
        None => checkpoint_state.get(key).cloned(),
    };
    let mut touched: FastSet<(EventType, Id)> = FastSet::default();
    for delta in head_deltas {
        for key in delta.keys() {
            touched.insert(key.clone());
        }
    }
    let mut conflicted_keys: FastSet<(EventType, Id)> = FastSet::default();
    let mut conflicted_ids: FastSet<Id> = FastSet::default();
    for key in &touched {
        let first = head_value(0, key);
        if (1..head_deltas.len()).any(|i| head_value(i, key) != first) {
            conflicted_keys.insert(key.clone());
            for i in 0..head_deltas.len() {
                if let Some(id) = head_value(i, key) {
                    conflicted_ids.insert(id);
                }
            }
        }
    }

    // A cited event is acceptable only if it is a suffix event, or a
    // checkpoint event whose key no head contests.
    let in_unconflicted = |id: &Id| -> Result<bool, CacheMissReason<Id>> {
        let event = event_context
            .get(id)
            .ok_or_else(|| M::MissingAuthEvent(id.clone()))?;
        let key = key_of(event);
        // Superseded by a suffix event, even if every head agrees on the
        // replacement (so the key is unconflicted): σ's value is stale.
        if checkpoint_state.get(&key) != Some(id)
            || (touched.contains(&key) && !conflicted_keys.contains(&key))
        {
            return Err(M::StalePreCheckpointAuth(id.clone()));
        }
        Ok(!conflicted_keys.contains(&key))
    };

    // H3: the checkpoint may not decide a conflicted auth key. Check this
    // before the auth-edge walk so the reason is deterministic regardless of
    // which head is inspected first.
    for key in &conflicted_keys {
        if AUTH_TYPES.contains(&key.0.as_str()) {
            if let Some(id) = checkpoint_state.get(key) {
                return miss(M::ContestedCheckpointAuthKey(id.clone()));
            }
        }
    }

    let mut checked: FastSet<Id> = FastSet::default();
    let mut power_checks: Vec<&LeanEvent<Id, C>> = Vec::new();
    for i in 0..head_deltas.len() {
        let mut stack: Vec<Id> = Vec::new();
        let seeds: Vec<Id> = conflicted_keys
            .iter()
            .filter_map(|key| head_value(i, key))
            .collect();
        for seed in &seeds {
            let event = event_context
                .get(seed)
                .ok_or_else(|| M::MissingAuthEvent(seed.clone()));
            let event = match event {
                Ok(e) => e,
                Err(r) => return miss(r),
            };
            if suffix.contains(seed) {
                if checked.insert(seed.clone()) {
                    power_checks.push(event);
                }
                stack.extend(event.auth_events.iter().cloned());
            } else {
                // A checkpoint event kept by this head while another head
                // contests the key.
                if AUTH_TYPES.contains(&event.event_type.as_str()) {
                    return miss(M::ContestedCheckpointAuthKey(seed.clone()));
                }
                if checked.insert(seed.clone()) {
                    power_checks.push(event);
                }
                for a in &event.auth_events {
                    match in_unconflicted(a) {
                        Ok(true) => {}
                        Ok(false) => return miss(M::AsymmetricCheckpointAuthLeak(a.clone())),
                        Err(r) => return miss(r),
                    }
                }
            }
        }
        while let Some(id) = stack.pop() {
            if suffix.contains(&id) {
                if checked.insert(id.clone()) {
                    let event = &event_context[&id];
                    power_checks.push(event);
                    stack.extend(event.auth_events.iter().cloned());
                }
            } else {
                match in_unconflicted(&id) {
                    Ok(true) => {}
                    Ok(false) => return miss(M::AuthCrossesContestedKey(id)),
                    Err(r) => return miss(r),
                }
            }
        }
    }

    // H4: non-power conflicted events must not order below the checkpoint.
    let sigma_pl = checkpoint_state
        .get(&(EventType::from(POWER_LEVELS), alloc::string::String::new()))
        .cloned();
    for event in power_checks {
        if event.event_type == POWER_LEVELS {
            continue;
        }
        for a in &event.auth_events {
            let Some(cited) = event_context.get(a) else {
                return miss(M::MissingAuthEvent(a.clone()));
            };
            if cited.event_type == POWER_LEVELS
                && !suffix.contains(a)
                && sigma_pl.as_ref() != Some(a)
            {
                return miss(M::MainlineBelowCheckpoint(a.clone()));
            }
        }
    }

    let heads: Vec<SharedState<Id>> = head_deltas
        .iter()
        .map(|delta| {
            let mut state = checkpoint_state.clone();
            for (key, value) in delta {
                match value {
                    Some(id) => {
                        state.insert(key.clone(), id.clone());
                    }
                    None => {
                        state.remove(key);
                    }
                }
            }
            state
        })
        .collect();

    // The auth difference is walked over the suffix and any contested
    // checkpoint events that survive on a head. Only the unconflicted
    // checkpoint state `U = σ \ C_0` is a shared prefix, so the routine never
    // fetches or traverses its auth closure (which may not even be in
    // `event_context`). A contested checkpoint event is still walked, which is
    // why H2 inspects its direct auth edges.
    let mut common_prefix: FastSet<Id> = FastSet::default();
    for (key, id) in checkpoint_state {
        if !touched.contains(key) {
            common_prefix.insert(id.clone());
        }
    }
    // Unconflicted suffix state `U_X` is held by every head, so its auth
    // closure inside the suffix is shared too. Every edge leaving the suffix
    // must land on a current, unconflicted checkpoint event.
    let mut stack: Vec<Id> = Vec::new();
    for key in &touched {
        if conflicted_keys.contains(key) {
            continue;
        }
        if let Some(id) = head_value(0, key) {
            stack.push(id);
        }
    }
    while let Some(id) = stack.pop() {
        if !suffix.contains(&id) {
            // A head that unanimously deleted a key never reaches here; a
            // checkpoint value on an unconflicted key is `U_σ` itself.
            continue;
        }
        if !common_prefix.insert(id.clone()) {
            continue;
        }
        let Some(event) = event_context.get(&id) else {
            return miss(M::MissingAuthEvent(id));
        };
        for a in &event.auth_events {
            if suffix.contains(a) {
                stack.push(a.clone());
            } else {
                // A superseded checkpoint event cited from unconflicted state
                // is in every head's chain, so it is common too; an event on
                // a conflicted key is not.
                let Some(cited) = event_context.get(a) else {
                    return miss(M::MissingAuthEvent(a.clone()));
                };
                // A unanimous suffix power-level event may itself point
                // behind the checkpoint. It is in the shared auth closure,
                // but it cannot establish the mainline floor: the cached
                // mainline walk would continue through this edge into P \ σ.
                if cited.event_type == POWER_LEVELS && sigma_pl.as_ref() != Some(a) {
                    return miss(M::MainlineBelowCheckpoint(a.clone()));
                }
                if conflicted_keys.contains(&key_of(cited)) {
                    return miss(M::AuthCrossesContestedKey(a.clone()));
                }
                common_prefix.insert(a.clone());
            }
        }
    }
    let conflicted_vec: Vec<Id> = conflicted_ids.iter().cloned().collect();
    let auth_diff = match crate::resolve::multi::auth_difference_until_common(
        &common_prefix,
        &heads,
        &conflicted_vec,
        |id, with_auth| {
            event_context.get(id).map(|ev| {
                let auth = if with_auth {
                    ev.auth_events.clone()
                } else {
                    Vec::new()
                };
                (ev.depth, auth)
            })
        },
    ) {
        Ok(diff) => diff,
        Err(id) => return miss(M::MissingAuthEvent(id)),
    };

    let mut subgraph_scope: FastSet<Id> = suffix_ids.iter().cloned().collect();
    subgraph_scope.extend(conflicted_ids.iter().cloned());

    CheckpointResolution::Hit(crate::resolve::multi::resolve_with_scope(
        rules,
        &heads,
        event_context,
        version,
        None,
        None,
        Some(&auth_diff),
        sigma_pl.as_ref(),
        Some(&subgraph_scope),
    ))
}

/// [`resolve_from_checkpoint_heads_rules`] with the stable rule set.
#[must_use]
#[allow(clippy::implicit_hasher)]
pub fn resolve_from_checkpoint_heads<C: EventContent + Clone, S: BuildHasher>(
    checkpoint_state: &SharedState<alloc::string::String>,
    head_deltas: &[SharedState<Option<alloc::string::String>>],
    frontier: &[alloc::string::String],
    suffix_ids: &[alloc::string::String],
    event_context: &HashMap<alloc::string::String, LeanEvent<alloc::string::String, C>, S>,
    version: StateResVersion,
) -> CheckpointResolution<alloc::string::String> {
    resolve_from_checkpoint_heads_rules(
        Stable,
        checkpoint_state,
        head_deltas,
        frontier,
        suffix_ids,
        event_context,
        version,
    )
}
