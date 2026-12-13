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
#[allow(clippy::implicit_hasher)]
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
