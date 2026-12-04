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

//! **Spike:** native reference for an MSC4511 depth-only checkpoint window.
//!
//! This is the straight-line relation the Flock circuit must eventually match.
//! It deliberately supports only the ordinary DAG path: `depth`, not
//! `depth_state`, and does not verify each event's own causal-set recurrence.
//! It does verify insertions into the separate proven-event accumulator, using
//! the existing causal Patricia trie as a set.
//!
//! `prove_window` builds fixed event/parent slots with authenticated external
//! parents and accumulator update proofs. `verify_window` is the deterministic
//! native relation intended to match a later circuit. `check_window` remains a
//! small callback-based helper for local depth-rule tests.

use alloc::{
    collections::{BTreeMap, BTreeSet},
    vec::Vec,
};
use core::fmt;

#[cfg(test)]
use crate::basespec::event_types::MAX_SAFE_JSON_INTEGER;
use crate::merkle::{
    self,
    causal::{self, CausalProof, CausalSet},
    Hash, StructuralBundle,
};

#[cfg(test)]
use super::depth;
use super::depth::DepthError;

/// Fixed-shape limits for one checkpoint window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowConfig {
    /// Maximum active event slots.
    pub max_events: usize,
    /// Maximum `prev_events` entries in one event.
    pub max_parents: usize,
}

/// One event slot. Inactive slots must be canonical zero padding.
#[derive(Clone)]
#[cfg(test)]
pub struct EventSlot {
    /// Whether this slot contains an event.
    pub active: bool,
    /// The event root, which is also the accumulator key.
    pub event_root: Hash,
    /// Structural material used to recompute the event root and open `depth`.
    pub bundle: StructuralBundle,
}

#[cfg(test)]
impl EventSlot {
    /// Returns a canonical inactive slot.
    #[must_use]
    pub fn inactive() -> Self {
        Self {
            active: false,
            event_root: [0; 32],
            bundle: StructuralBundle {
                depth: 0,
                depth_state: 0,
                prev_events: Vec::new(),
                prev_state_events: Vec::new(),
                causal_set: merkle::CausalSetCommitment {
                    root: [0; 32],
                    count: 0,
                },
                body_root: [0; 32],
                create_header_proof: None,
            },
        }
    }

    /// Builds an active slot.
    #[must_use]
    pub fn active(event_root: Hash, bundle: StructuralBundle) -> Self {
        Self {
            active: true,
            event_root,
            bundle,
        }
    }
}

/// A padded checkpoint window. Slots are consumed in order.
#[derive(Clone)]
#[cfg(test)]
pub struct Window {
    /// Fixed-shape event slots, including inactive padding.
    pub slots: Vec<EventSlot>,
}

/// Component-level cost counters for the reference run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Cost {
    /// Active events checked.
    pub events: u64,
    /// Parent references resolved.
    pub parent_checks: u64,
    /// BLAKE3 compressions spent authenticating external parent records.
    pub parent_authentication: u64,
    /// BLAKE3 compressions spent recomputing event roots and bundles.
    pub event_reconstruction: u64,
    /// BLAKE3 compressions spent binding the ordered event-root window.
    pub window_commitment: u64,
    /// BLAKE3 compressions spent inserting into the accumulator.
    pub accumulator_update: u64,
    /// Number of inactive fixed-shape slots; zero padding requires no hashes.
    pub padding_slots: u64,
    /// Total BLAKE3 compressions during the run.
    pub total: u64,
}

/// Event-root descriptor supplied to the native proving reference.
#[derive(Clone)]
pub struct WindowDescriptor {
    /// Event root and causal-set accumulator key.
    pub event_root: Hash,
    /// Structural event material committed by `event_root`.
    pub bundle: StructuralBundle,
}

/// A parent slot in a fixed-width event record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParentSlot {
    /// Whether this slot carries a parent.
    pub active: bool,
    /// Parent event root; zero for canonical padding.
    pub event_root: Hash,
}

impl ParentSlot {
    #[allow(dead_code)]
    fn inactive() -> Self {
        Self {
            active: false,
            event_root: [0; 32],
        }
    }
}

/// A fixed-shape event witness and its accumulator update proof.
#[derive(Clone)]
pub struct WindowProofSlot {
    /// Whether this event slot is active.
    pub active: bool,
    /// Present exactly when `active` is true.
    pub descriptor: Option<WindowDescriptor>,
    /// Exactly `max_parents` entries, with active entries first.
    pub parents: Vec<ParentSlot>,
    /// Non-inclusion proof used to insert this root into the running set.
    pub insertion: Option<CausalProof>,
}

/// An out-of-window parent with proof of membership in `S_in`.
#[derive(Clone)]
pub struct ExternalParentRecord {
    /// Event root and accumulator key.
    pub event_root: Hash,
    /// Structural bundle used to authenticate the parent's depth.
    pub bundle: StructuralBundle,
    /// Inclusion proof against the window's input accumulator.
    pub inclusion: CausalProof,
}

/// A fixed-shape optional external-parent record.
#[derive(Clone)]
pub struct ExternalParentSlot {
    /// Whether this slot carries a record.
    pub active: bool,
    /// Present exactly when `active` is true.
    pub record: Option<ExternalParentRecord>,
}

/// Fixed-profile proof material for one checkpoint window.
pub struct WindowProof {
    /// Exactly `max_events` event slots, with active slots first.
    pub events: Vec<WindowProofSlot>,
    /// Exactly `max_events * max_parents` records, padded at the end.
    pub external_parents: Vec<ExternalParentSlot>,
    /// Claimed input accumulator.
    pub input_root: Hash,
    /// Count committed by `input_root`.
    pub input_count: u64,
    /// Claimed output accumulator after the window.
    pub output_root: Hash,
    /// Count committed by `output_root`.
    pub output_count: u64,
    /// Digest of the ordered active event roots and fixed profile.
    pub window_digest: Hash,
}

/// Public result of verifying a checkpoint window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifiedWindow {
    /// `S_out` root.
    pub root: Hash,
    /// `S_out` count.
    pub count: u64,
    /// Component counters from this sequential native verification.
    pub cost: Cost,
}

/// The accumulator after a successful window.
#[cfg(test)]
pub struct CheckedWindow {
    /// `S_out`: the input set plus the window's event roots.
    pub set: CausalSet,
    /// Counters for this run. All zeros when the `checkpoint-cost` feature is
    /// disabled.
    pub cost: Cost,
}

#[cfg(test)]
impl fmt::Debug for CheckedWindow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CheckedWindow")
            .field("count", &self.set.count())
            .field("cost", &self.cost)
            .finish()
    }
}

/// Why a checkpoint window was rejected.
#[derive(Debug, PartialEq, Eq)]
pub enum CheckpointError {
    /// The profile has a zero bound or its derived parent capacity overflowed.
    InvalidProfile,
    /// A proof does not contain exactly the profile's event slots.
    WrongEventSlotCount { actual: usize, expected: usize },
    /// A proof does not contain exactly the profile's external-parent slots.
    WrongExternalSlotCount { actual: usize, expected: usize },
    /// The window has more slots than the profile.
    TooManyEvents { actual: usize, max: usize },
    /// An event has more parents than the profile.
    TooManyParents {
        index: usize,
        actual: usize,
        max: usize,
    },
    /// An inactive slot is not canonical zero padding.
    NonCanonicalPadding { index: usize },
    /// A fixed parent list has invalid active entries or padding.
    InvalidParentPadding { event: usize, parent: usize },
    /// Parent slot roots or lengths differ from the committed parent list.
    ParentSlotMismatch { event: usize },
    /// The structural bundle did not recompute the claimed event root.
    InvalidBundle {
        index: usize,
        error: merkle::MerkleError,
    },
    /// The bundle was structurally valid but rebuilt a different event root.
    InvalidEventRoot { index: usize },
    /// The window contains a create event but no pinned create root was given.
    MissingCreateRoot { index: usize },
    /// A create event did not match the pinned root.
    CreateRootMismatch { index: usize },
    /// The event uses the State-DAG fields this spike deliberately excludes.
    StateDagUnsupported { index: usize },
    /// A parent is neither earlier in the window nor in the input accumulator.
    MissingParent { index: usize, parent: Hash },
    /// The parent is in the input accumulator, but its depth was not supplied.
    MissingParentDepth { index: usize, parent: Hash },
    /// An out-of-window parent has no proof record.
    MissingExternalParent { index: usize, parent: Hash },
    /// An external parent does not authenticate against the input accumulator.
    InvalidExternalParent { parent: Hash },
    /// An external parent record is not used by any window event.
    UnusedExternalParent { parent: Hash },
    /// A parent points at a later active slot.
    ParentNotEarlier { index: usize, parent: Hash },
    /// The event root is already in the input accumulator or was inserted twice.
    DuplicateEvent { index: usize },
    /// The event's non-inclusion proof fails against the running accumulator.
    InvalidInsertion { index: usize },
    /// Computed output root/count differs from the proof's claim.
    OutputMismatch,
    /// The proof's public input root/count differ from the caller's values.
    InputMismatch,
    /// The ordered event roots do not match the public window digest.
    WindowDigestMismatch,
    /// An external create bundle is not the pinned room create event.
    ExternalCreateMismatch { parent: Hash },
    /// The depth recurrence or range checks failed.
    Depth {
        index: usize,
        error: DepthError<Hash>,
    },
}

impl fmt::Display for CheckpointError {
    #[allow(clippy::too_many_lines)]
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidProfile => formatter.write_str("invalid checkpoint window profile"),
            Self::WrongEventSlotCount { actual, expected } => write!(
                formatter,
                "window has {actual} event slots, expected exactly {expected}"
            ),
            Self::WrongExternalSlotCount { actual, expected } => write!(
                formatter,
                "window has {actual} external-parent slots, expected exactly {expected}"
            ),
            Self::TooManyEvents { actual, max } => {
                write!(formatter, "window has {actual} slots, maximum is {max}")
            }
            Self::TooManyParents { index, actual, max } => write!(
                formatter,
                "event {index} has {actual} parents, maximum is {max}"
            ),
            Self::NonCanonicalPadding { index } => {
                write!(
                    formatter,
                    "event slot {index} is inactive but not zero padding"
                )
            }
            Self::InvalidParentPadding { event, parent } => write!(
                formatter,
                "event slot {event} parent slot {parent} is not canonical padding"
            ),
            Self::ParentSlotMismatch { event } => {
                write!(
                    formatter,
                    "event slot {event} parent slots do not match its list"
                )
            }
            Self::InvalidBundle { index, error } => {
                write!(
                    formatter,
                    "event {index} has an invalid structural bundle: {error}"
                )
            }
            Self::InvalidEventRoot { index } => {
                write!(
                    formatter,
                    "event {index} does not match its structural bundle"
                )
            }
            Self::MissingCreateRoot { index } => {
                write!(formatter, "create event {index} has no pinned root")
            }
            Self::CreateRootMismatch { index } => {
                write!(
                    formatter,
                    "create event {index} does not match the pinned root"
                )
            }
            Self::StateDagUnsupported { index } => {
                write!(
                    formatter,
                    "event {index} uses State-DAG fields excluded by this spike"
                )
            }
            Self::MissingParent { index, parent } => {
                write!(formatter, "event {index} has unknown parent {parent:02x?}")
            }
            Self::MissingParentDepth { index, parent } => {
                write!(
                    formatter,
                    "event {index} has no depth for parent {parent:02x?}"
                )
            }
            Self::MissingExternalParent { index, parent } => write!(
                formatter,
                "event {index} has no external witness for parent {parent:02x?}"
            ),
            Self::InvalidExternalParent { parent } => {
                write!(
                    formatter,
                    "external parent {parent:02x?} failed authentication"
                )
            }
            Self::UnusedExternalParent { parent } => {
                write!(formatter, "external parent {parent:02x?} is not referenced")
            }
            Self::ParentNotEarlier { index, parent } => {
                write!(
                    formatter,
                    "event {index} refers to later parent {parent:02x?}"
                )
            }
            Self::DuplicateEvent { index } => {
                write!(formatter, "event {index} is already in the accumulator")
            }
            Self::InvalidInsertion { index } => {
                write!(
                    formatter,
                    "event {index} has an invalid accumulator insertion proof"
                )
            }
            Self::OutputMismatch => {
                formatter.write_str("computed accumulator does not match the claimed output")
            }
            Self::InputMismatch => {
                formatter.write_str("proof input accumulator does not match the public input")
            }
            Self::WindowDigestMismatch => {
                formatter.write_str("proof event window does not match the public digest")
            }
            Self::ExternalCreateMismatch { parent } => {
                write!(
                    formatter,
                    "external create event {parent:02x?} is not pinned"
                )
            }
            Self::Depth { index, error } => {
                write!(formatter, "event {index} failed the depth rule: {error}")
            }
        }
    }
}

impl core::error::Error for CheckpointError {}

/// Checks one depth-only checkpoint window and returns the updated accumulator.
///
/// `external_depth` is the reference stand-in for an authenticated
/// out-of-window parent witness. It is called only after the parent is found in
/// `input`; returning `None` means the witness is incomplete and rejects the
/// window.
///
/// The rules are:
///
/// - the window fits the profile and padding is canonical;
/// - every active event's structural bundle rebuilds its event root;
/// - every non-create event has at least one parent and satisfies
///   `depth == 1 + max(parent depth)`;
/// - create events match the pinned create root and the MSC4511 base case;
/// - every parent is either an earlier active slot or present in `input`;
/// - each event root is inserted exactly once.
///
/// # Errors
///
/// Returns [`CheckpointError`] for any structural, ordering, depth, duplicate,
/// or padding violation. A malformed bundle is an error; a well-formed bundle
/// that rebuilds a different root is [`CheckpointError::InvalidEventRoot`].
#[allow(clippy::too_many_lines)]
#[cfg(test)]
pub fn check_window(
    config: WindowConfig,
    create_event_root: Option<Hash>,
    input: &CausalSet,
    mut external_depth: impl FnMut(&Hash) -> Option<u64>,
    window: &Window,
) -> Result<CheckedWindow, CheckpointError> {
    if window.slots.len() > config.max_events {
        return Err(CheckpointError::TooManyEvents {
            actual: window.slots.len(),
            max: config.max_events,
        });
    }

    let started = merkle::checkpoint_hash_compressions();
    let mut cost = Cost::default();
    let mut set = input.clone();
    let mut earlier: Vec<(Hash, u64)> = Vec::with_capacity(window.slots.len());

    for (index, slot) in window.slots.iter().enumerate() {
        if !slot.active {
            if !is_canonical_inactive(slot) {
                return Err(CheckpointError::NonCanonicalPadding { index });
            }
            continue;
        }

        if slot.bundle.depth_state != 0 || !slot.bundle.prev_state_events.is_empty() {
            return Err(CheckpointError::StateDagUnsupported { index });
        }
        if slot.bundle.prev_events.len() > config.max_parents {
            return Err(CheckpointError::TooManyParents {
                index,
                actual: slot.bundle.prev_events.len(),
                max: config.max_parents,
            });
        }

        let reconstruction_started = merkle::checkpoint_hash_compressions();
        let valid = merkle::verify_structural_bundle(&slot.bundle, slot.event_root, false)
            .map_err(|error| CheckpointError::InvalidBundle { index, error })?;
        cost.event_reconstruction = cost.event_reconstruction.saturating_add(
            merkle::checkpoint_hash_compressions().saturating_sub(reconstruction_started),
        );
        if !valid {
            return Err(CheckpointError::InvalidEventRoot { index });
        }

        if slot.bundle.prev_events.is_empty() {
            let Some(pinned) = create_event_root else {
                return Err(CheckpointError::MissingCreateRoot { index });
            };
            if slot.event_root != pinned {
                return Err(CheckpointError::CreateRootMismatch { index });
            }
        } else if slot.bundle.depth < 2 {
            return Err(CheckpointError::Depth {
                index,
                error: DepthError::InvalidDepth {
                    actual: slot.bundle.depth,
                },
            });
        }

        cost.parent_checks = cost
            .parent_checks
            .saturating_add(u64::try_from(slot.bundle.prev_events.len()).unwrap_or(u64::MAX));

        // Resolve every parent before evaluating the recurrence so a missing or
        // forward reference gets a precise error.
        for parent in &slot.bundle.prev_events {
            if window.slots[index.saturating_add(1)..]
                .iter()
                .any(|later| later.active && later.event_root == *parent)
            {
                return Err(CheckpointError::ParentNotEarlier {
                    index,
                    parent: *parent,
                });
            }
            if earlier.iter().any(|(id, _)| id == parent) {
                continue;
            }
            if !input.contains(parent) {
                return Err(CheckpointError::MissingParent {
                    index,
                    parent: *parent,
                });
            }
            if external_depth(parent).is_none() {
                return Err(CheckpointError::MissingParentDepth {
                    index,
                    parent: *parent,
                });
            }
        }

        let expected = depth::expected_depth(&slot.bundle.prev_events, |parent| {
            earlier
                .iter()
                .find_map(|(id, depth)| (id == parent).then_some(*depth))
                .or_else(|| {
                    if input.contains(parent) {
                        external_depth(parent)
                    } else {
                        None
                    }
                })
        })
        .map_err(|error| CheckpointError::Depth { index, error })?;

        if expected != slot.bundle.depth {
            return Err(CheckpointError::Depth {
                index,
                error: DepthError::Mismatch {
                    expected,
                    actual: slot.bundle.depth,
                },
            });
        }
        if slot.bundle.depth > MAX_SAFE_JSON_INTEGER {
            return Err(CheckpointError::Depth {
                index,
                error: DepthError::InvalidDepth {
                    actual: slot.bundle.depth,
                },
            });
        }

        if set.contains(&slot.event_root) {
            return Err(CheckpointError::DuplicateEvent { index });
        }
        let insertion_started = merkle::checkpoint_hash_compressions();
        set = set.insert(slot.event_root);
        cost.accumulator_update = cost.accumulator_update.saturating_add(
            merkle::checkpoint_hash_compressions().saturating_sub(insertion_started),
        );
        earlier.push((slot.event_root, slot.bundle.depth));
        cost.events = cost.events.saturating_add(1);
    }

    cost.total = merkle::checkpoint_hash_compressions().saturating_sub(started);
    Ok(CheckedWindow { set, cost })
}

/// Builds fixed-shape witness records and accumulator proofs for a window.
///
/// `events` are in topological order. `external_parents` supplies a structural
/// bundle for every parent not found in an earlier event slot. The function
/// creates inclusion proofs against `input`, non-inclusion proofs for each
/// running-set insertion, and canonical zero padding for unused slots.
///
/// # Errors
///
/// Returns [`CheckpointError`] if a profile bound is exceeded, an external
/// parent is missing or absent from `input`, or an event ID occurs in the
/// input set or more than once in the window.
#[allow(clippy::too_many_lines)]
pub fn prove_window(
    config: WindowConfig,
    create_event_root: Hash,
    input: &CausalSet,
    events: &[WindowDescriptor],
    external_parents: &[WindowDescriptor],
) -> Result<WindowProof, CheckpointError> {
    let external_capacity = validate_config(config)?;
    if events.len() > config.max_events {
        return Err(CheckpointError::TooManyEvents {
            actual: events.len(),
            max: config.max_events,
        });
    }

    let mut event_indices = BTreeMap::new();
    for (index, event) in events.iter().enumerate() {
        if event_indices.insert(event.event_root, index).is_some()
            || input.contains(&event.event_root)
        {
            return Err(CheckpointError::DuplicateEvent { index });
        }
        if event.bundle.prev_events.len() > config.max_parents {
            return Err(CheckpointError::TooManyParents {
                index,
                actual: event.bundle.prev_events.len(),
                max: config.max_parents,
            });
        }
    }

    let mut external_by_root = BTreeMap::new();
    for parent in external_parents {
        if external_by_root
            .insert(parent.event_root, parent.clone())
            .is_some()
        {
            return Err(CheckpointError::InvalidExternalParent {
                parent: parent.event_root,
            });
        }
    }

    let mut used_external = BTreeMap::new();
    for (index, event) in events.iter().enumerate() {
        for parent in &event.bundle.prev_events {
            if event_indices
                .get(parent)
                .is_some_and(|parent_index| *parent_index < index)
            {
                continue;
            }
            if event_indices.contains_key(parent) {
                return Err(CheckpointError::ParentNotEarlier {
                    index,
                    parent: *parent,
                });
            }
            let Some(external) = external_by_root.get(parent) else {
                return Err(CheckpointError::MissingExternalParent {
                    index,
                    parent: *parent,
                });
            };
            if !input.contains(parent) {
                return Err(CheckpointError::MissingParent {
                    index,
                    parent: *parent,
                });
            }
            used_external.insert(*parent, external.clone());
        }
    }
    if let Some((root, _)) = external_by_root
        .iter()
        .find(|(root, _)| !used_external.contains_key(*root))
    {
        return Err(CheckpointError::UnusedExternalParent { parent: *root });
    }

    let mut external_records = BTreeMap::new();
    for (root, descriptor) in used_external {
        let inclusion = input.prove(&root);
        if !causal::verify_causal_inclusion(&root, &inclusion, input.root(), input.count())
            .unwrap_or(false)
        {
            return Err(CheckpointError::InvalidExternalParent { parent: root });
        }
        external_records.insert(
            root,
            ExternalParentRecord {
                event_root: root,
                bundle: descriptor.bundle,
                inclusion,
            },
        );
    }

    let mut running = input.clone();
    let mut event_slots = Vec::with_capacity(config.max_events);
    for event in events {
        let mut parents = event
            .bundle
            .prev_events
            .iter()
            .map(|event_root| ParentSlot {
                active: true,
                event_root: *event_root,
            })
            .collect::<Vec<_>>();
        parents.extend(
            core::iter::repeat_with(ParentSlot::inactive)
                .take(config.max_parents.saturating_sub(parents.len())),
        );

        let insertion = running.prove(&event.event_root);
        running.insert_mut(event.event_root);
        event_slots.push(WindowProofSlot {
            active: true,
            descriptor: Some(event.clone()),
            parents,
            insertion: Some(insertion),
        });
    }
    while event_slots.len() < config.max_events {
        event_slots.push(WindowProofSlot {
            active: false,
            descriptor: None,
            parents: core::iter::repeat_with(ParentSlot::inactive)
                .take(config.max_parents)
                .collect(),
            insertion: None,
        });
    }

    let mut external_slots = external_records
        .into_values()
        .map(|record| ExternalParentSlot {
            active: true,
            record: Some(record),
        })
        .collect::<Vec<_>>();
    while external_slots.len() < external_capacity {
        external_slots.push(ExternalParentSlot {
            active: false,
            record: None,
        });
    }

    let mut proof = WindowProof {
        events: event_slots,
        external_parents: external_slots,
        input_root: input.root(),
        input_count: input.count(),
        output_root: running.root(),
        output_count: running.count(),
        window_digest: [0; 32],
    };
    proof.window_digest = compute_window_digest(config, &proof.events);
    verify_window(
        config,
        create_event_root,
        input.root(),
        input.count(),
        proof.window_digest,
        proof.output_root,
        proof.output_count,
        &proof,
    )?;
    Ok(proof)
}

/// Verifies a fixed-shape checkpoint window against its public input set.
///
/// Every external parent is authenticated by a causal-set inclusion proof and
/// a structural bundle. Each event is inserted using a non-inclusion proof
/// against the accumulator produced by earlier slots. `expected_window_digest`
/// and the expected output root/count must come from the checkpoint context,
/// not from the proof object itself.
///
/// # Errors
///
/// Returns [`CheckpointError`] if the fixed shape, parent ordering, structural
/// bundles, depth recurrence, accumulator proofs, or claimed output is invalid.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)]
pub fn verify_window(
    config: WindowConfig,
    create_event_root: Hash,
    input_root: Hash,
    input_count: u64,
    expected_window_digest: Hash,
    expected_output_root: Hash,
    expected_output_count: u64,
    proof: &WindowProof,
) -> Result<VerifiedWindow, CheckpointError> {
    let external_capacity = validate_config(config)?;
    if proof.events.len() != config.max_events {
        return Err(CheckpointError::WrongEventSlotCount {
            actual: proof.events.len(),
            expected: config.max_events,
        });
    }
    if proof.external_parents.len() != external_capacity {
        return Err(CheckpointError::WrongExternalSlotCount {
            actual: proof.external_parents.len(),
            expected: external_capacity,
        });
    }
    if proof.input_root != input_root || proof.input_count != input_count {
        return Err(CheckpointError::InputMismatch);
    }

    let started = merkle::checkpoint_hash_compressions();
    let mut cost = Cost::default();
    let mut external = BTreeMap::new();
    let mut saw_external_padding = false;
    let mut previous_external_root = None;
    for (index, slot) in proof.external_parents.iter().enumerate() {
        if !slot.active {
            saw_external_padding = true;
            if slot.record.is_some() {
                return Err(CheckpointError::InvalidParentPadding {
                    event: config.max_events,
                    parent: index,
                });
            }
            cost.padding_slots = cost.padding_slots.saturating_add(1);
            continue;
        }
        if saw_external_padding {
            return Err(CheckpointError::InvalidExternalParent {
                parent: slot.record.as_ref().map_or([0; 32], |r| r.event_root),
            });
        }
        let Some(record) = &slot.record else {
            return Err(CheckpointError::InvalidExternalParent { parent: [0; 32] });
        };
        if record.bundle.depth_state != 0 || !record.bundle.prev_state_events.is_empty() {
            return Err(CheckpointError::StateDagUnsupported {
                index: config.max_events,
            });
        }
        if external.contains_key(&record.event_root) {
            return Err(CheckpointError::InvalidExternalParent {
                parent: record.event_root,
            });
        }
        if previous_external_root.is_some_and(|previous| previous >= record.event_root) {
            return Err(CheckpointError::InvalidExternalParent {
                parent: record.event_root,
            });
        }
        previous_external_root = Some(record.event_root);
        if record.bundle.prev_events.is_empty() && record.event_root != create_event_root {
            return Err(CheckpointError::ExternalCreateMismatch {
                parent: record.event_root,
            });
        }
        let before = merkle::checkpoint_hash_compressions();
        let structurally_valid =
            merkle::verify_structural_bundle(&record.bundle, record.event_root, false)
                .unwrap_or(false);
        let included = causal::verify_causal_inclusion(
            &record.event_root,
            &record.inclusion,
            input_root,
            input_count,
        )
        .unwrap_or(false);
        cost.parent_authentication = cost
            .parent_authentication
            .saturating_add(merkle::checkpoint_hash_compressions().saturating_sub(before));
        if !structurally_valid || !included {
            return Err(CheckpointError::InvalidExternalParent {
                parent: record.event_root,
            });
        }
        external.insert(record.event_root, record);
    }

    let mut saw_event_padding = false;
    let mut earlier = BTreeMap::new();
    let mut used_external = BTreeSet::new();
    let mut running_root = input_root;
    let mut running_count = input_count;
    for (index, slot) in proof.events.iter().enumerate() {
        if !slot.active {
            saw_event_padding = true;
            if slot.descriptor.is_some()
                || slot.insertion.is_some()
                || slot.parents.len() != config.max_parents
                || slot
                    .parents
                    .iter()
                    .any(|parent| parent.active || parent.event_root != [0; 32])
            {
                return Err(CheckpointError::NonCanonicalPadding { index });
            }
            cost.padding_slots = cost.padding_slots.saturating_add(1);
            cost.padding_slots = cost
                .padding_slots
                .saturating_add(u64::try_from(config.max_parents).unwrap_or(u64::MAX));
            continue;
        }
        if saw_event_padding {
            return Err(CheckpointError::NonCanonicalPadding { index });
        }
        let Some(descriptor) = &slot.descriptor else {
            return Err(CheckpointError::NonCanonicalPadding { index });
        };
        if descriptor.bundle.depth_state != 0 || !descriptor.bundle.prev_state_events.is_empty() {
            return Err(CheckpointError::StateDagUnsupported { index });
        }
        if slot.parents.len() != config.max_parents {
            return Err(CheckpointError::ParentSlotMismatch { event: index });
        }
        let parent_count = descriptor.bundle.prev_events.len();
        if parent_count > config.max_parents {
            return Err(CheckpointError::TooManyParents {
                index,
                actual: parent_count,
                max: config.max_parents,
            });
        }
        for parent_index in 0..config.max_parents {
            let parent_slot = &slot.parents[parent_index];
            if parent_index < parent_count {
                if !parent_slot.active
                    || parent_slot.event_root != descriptor.bundle.prev_events[parent_index]
                {
                    return Err(CheckpointError::ParentSlotMismatch { event: index });
                }
            } else if parent_slot.active || parent_slot.event_root != [0; 32] {
                return Err(CheckpointError::InvalidParentPadding {
                    event: index,
                    parent: parent_index,
                });
            } else {
                cost.padding_slots = cost.padding_slots.saturating_add(1);
            }
        }

        let before = merkle::checkpoint_hash_compressions();
        let structurally_valid =
            merkle::verify_structural_bundle(&descriptor.bundle, descriptor.event_root, false)
                .unwrap_or(false);
        cost.event_reconstruction = cost
            .event_reconstruction
            .saturating_add(merkle::checkpoint_hash_compressions().saturating_sub(before));
        if !structurally_valid {
            return Err(CheckpointError::InvalidEventRoot { index });
        }
        if descriptor.bundle.prev_events.is_empty()
            && (descriptor.event_root != create_event_root || index != 0 || input_count != 0)
        {
            return Err(CheckpointError::CreateRootMismatch { index });
        }

        let mut parent_depths = Vec::with_capacity(parent_count);
        for parent in &descriptor.bundle.prev_events {
            cost.parent_checks = cost.parent_checks.saturating_add(1);
            if earlier.contains_key(parent) {
                parent_depths.push(earlier[parent]);
                continue;
            }
            if proof.events[index.saturating_add(1)..].iter().any(|later| {
                later.active
                    && later
                        .descriptor
                        .as_ref()
                        .is_some_and(|d| d.event_root == *parent)
            }) {
                return Err(CheckpointError::ParentNotEarlier {
                    index,
                    parent: *parent,
                });
            }
            let Some(record) = external.get(parent) else {
                return Err(CheckpointError::MissingExternalParent {
                    index,
                    parent: *parent,
                });
            };
            used_external.insert(*parent);
            parent_depths.push(record.bundle.depth);
        }
        let expected_depth = if parent_depths.is_empty() {
            1
        } else {
            parent_depths
                .iter()
                .copied()
                .max()
                .and_then(|depth| depth.checked_add(1))
                .ok_or(CheckpointError::Depth {
                    index,
                    error: DepthError::Overflow,
                })?
        };
        if descriptor.bundle.depth != expected_depth {
            return Err(CheckpointError::Depth {
                index,
                error: DepthError::Mismatch {
                    expected: expected_depth,
                    actual: descriptor.bundle.depth,
                },
            });
        }

        let Some(insertion) = &slot.insertion else {
            return Err(CheckpointError::InvalidInsertion { index });
        };
        let before = merkle::checkpoint_hash_compressions();
        let (next_root, next_count) = causal::apply_insert(
            &descriptor.event_root,
            insertion,
            running_root,
            running_count,
        )
        .map_err(|_| CheckpointError::InvalidInsertion { index })?;
        cost.accumulator_update = cost
            .accumulator_update
            .saturating_add(merkle::checkpoint_hash_compressions().saturating_sub(before));
        running_root = next_root;
        running_count = next_count;
        earlier.insert(descriptor.event_root, descriptor.bundle.depth);
        cost.events = cost.events.saturating_add(1);
    }

    if let Some(parent) = external.keys().find(|root| !used_external.contains(*root)) {
        return Err(CheckpointError::UnusedExternalParent { parent: *parent });
    }
    if running_root != proof.output_root || running_count != proof.output_count {
        return Err(CheckpointError::OutputMismatch);
    }
    if running_root != expected_output_root || running_count != expected_output_count {
        return Err(CheckpointError::OutputMismatch);
    }
    let before = merkle::checkpoint_hash_compressions();
    let window_digest = compute_window_digest(config, &proof.events);
    cost.window_commitment = merkle::checkpoint_hash_compressions().saturating_sub(before);
    if window_digest != expected_window_digest || proof.window_digest != expected_window_digest {
        return Err(CheckpointError::WindowDigestMismatch);
    }
    cost.total = merkle::checkpoint_hash_compressions().saturating_sub(started);
    Ok(VerifiedWindow {
        root: running_root,
        count: running_count,
        cost,
    })
}

const WINDOW_DST: &[u8] = b"msc4511:checkpoint-window:blake3:v1";

fn compute_window_digest(config: WindowConfig, events: &[WindowProofSlot]) -> Hash {
    let active_slots = events.iter().take_while(|slot| slot.active).count();
    let active_count = u64::try_from(active_slots)
        .unwrap_or(u64::MAX)
        .to_be_bytes();
    let max_events = u64::try_from(config.max_events)
        .unwrap_or(u64::MAX)
        .to_be_bytes();
    let max_parents = u64::try_from(config.max_parents)
        .unwrap_or(u64::MAX)
        .to_be_bytes();
    let mut roots = Vec::with_capacity(active_slots.saturating_mul(core::mem::size_of::<Hash>()));
    for slot in events.iter().take_while(|slot| slot.active) {
        if let Some(descriptor) = &slot.descriptor {
            roots.extend_from_slice(&descriptor.event_root);
        }
    }
    merkle::hash_parts(&[WINDOW_DST, &max_events, &max_parents, &active_count, &roots])
}

fn validate_config(config: WindowConfig) -> Result<usize, CheckpointError> {
    if config.max_events == 0 || config.max_parents == 0 {
        return Err(CheckpointError::InvalidProfile);
    }
    config
        .max_events
        .checked_mul(config.max_parents)
        .ok_or(CheckpointError::InvalidProfile)
}

#[cfg(test)]
fn is_canonical_inactive(slot: &EventSlot) -> bool {
    !slot.active
        && slot.event_root == [0; 32]
        && slot.bundle.depth == 0
        && slot.bundle.depth_state == 0
        && slot.bundle.prev_events.is_empty()
        && slot.bundle.prev_state_events.is_empty()
        && slot.bundle.causal_set.root == [0; 32]
        && slot.bundle.causal_set.count == 0
        && slot.bundle.body_root == [0; 32]
        && slot.bundle.create_header_proof.is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merkle::{
        CausalSetCommitment, CreateHeaderProof, EventRootFromBodyParts, Field, Header,
        PrevEventsHash, StatePredecessorsHash,
    };
    use alloc::string::String;
    use alloc::vec;

    fn bundle(depth: u64, parents: Vec<Hash>, causal_count: u64) -> StructuralBundle {
        StructuralBundle {
            depth,
            depth_state: 0,
            prev_events: parents,
            prev_state_events: Vec::new(),
            causal_set: CausalSetCommitment {
                root: [0x55; 32],
                count: causal_count,
            },
            body_root: [0xAA; 32],
            create_header_proof: None,
        }
    }

    fn event_root(bundle: &StructuralBundle) -> Hash {
        merkle::event_root_from_body_root(&EventRootFromBodyParts {
            depth: bundle.depth,
            depth_state: bundle.depth_state,
            prev_events_hash: PrevEventsHash(
                merkle::event_id_list_hash("prev_events", &bundle.prev_events).unwrap(),
            ),
            state_predecessors_hash: StatePredecessorsHash(
                merkle::event_id_list_hash("prev_state_events", &bundle.prev_state_events).unwrap(),
            ),
            causal_set: bundle.causal_set,
            body_root: bundle.body_root,
        })
    }

    fn create_descriptor() -> WindowDescriptor {
        let header = Header {
            room_id: "!room:example.org".into(),
            sender_localpart: "alice".into(),
            sender_domain: "example.org".into(),
            event_type: "m.room.create".into(),
            state_key: Some(String::new()),
            redacts: None,
            origin_server_ts: 1,
        };
        let header_root = merkle::header_root(&header).unwrap().0;
        let fields = [
            Field::new("origin_server_ts", crate::json::Value::from(1_i64)),
            Field::new("redacts", crate::json::Value::Null),
            Field::new("room_id", crate::json::Value::from("!room:example.org")),
            Field::new("sender_domain", crate::json::Value::from("example.org")),
            Field::new("sender_localpart", crate::json::Value::from("alice")),
            Field::new("state_key", crate::json::Value::from("")),
            Field::new("type", crate::json::Value::from("m.room.create")),
        ];
        let (event_type, _) = merkle::leaf_path(&fields, "type").unwrap();
        let (state_key, _) = merkle::leaf_path(&fields, "state_key").unwrap();
        let auth_events_hash =
            merkle::component_hash("auth_events", &crate::json::json!([])).unwrap();
        let content_hash = merkle::content_hash(
            merkle::redacted_content_hash(&crate::json::json!({})).unwrap(),
            merkle::redactable_content_hash(&crate::json::json!({})).unwrap(),
        )
        .0;
        let other_signed_fields_hash =
            merkle::component_hash("other_signed_fields", &crate::json::json!({})).unwrap();
        let body_root = merkle::body_root(
            auth_events_hash,
            header_root,
            content_hash,
            other_signed_fields_hash,
        );
        let bundle = StructuralBundle {
            depth: 1,
            depth_state: 0,
            prev_events: Vec::new(),
            prev_state_events: Vec::new(),
            causal_set: CausalSetCommitment {
                root: CausalSet::empty().root(),
                count: 0,
            },
            body_root,
            create_header_proof: Some(CreateHeaderProof {
                event_type,
                state_key,
                auth_events_hash,
                event_header_root: header_root,
                content_hash,
                other_signed_fields_hash,
            }),
        };
        WindowDescriptor {
            event_root: event_root(&bundle),
            bundle,
        }
    }

    fn config(max_events: usize) -> WindowConfig {
        WindowConfig {
            max_events,
            max_parents: 2,
        }
    }

    #[test]
    fn prove_and_verify_authenticate_external_parent_and_accumulator_update() {
        let external_bundle = bundle(2, vec![[0x10; 32]], 1);
        let external = WindowDescriptor {
            event_root: event_root(&external_bundle),
            bundle: external_bundle,
        };
        let input = CausalSet::empty().insert(external.event_root);
        let child_bundle = bundle(3, vec![external.event_root], 2);
        let child = WindowDescriptor {
            event_root: event_root(&child_bundle),
            bundle: child_bundle,
        };
        let pinned_create = [0x99; 32];
        let config = config(2);

        let proof = prove_window(
            config,
            pinned_create,
            &input,
            core::slice::from_ref(&child),
            core::slice::from_ref(&external),
        )
        .expect("build proof");
        let verified = verify_window(
            config,
            pinned_create,
            input.root(),
            input.count(),
            proof.window_digest,
            proof.output_root,
            proof.output_count,
            &proof,
        )
        .expect("verify proof");

        assert_eq!(verified.root, proof.output_root);
        assert_eq!(verified.count, input.count() + 1);
        assert_eq!(verified.cost.events, 1);
        assert_eq!(verified.cost.parent_checks, 1);
        assert!(verified.cost.parent_authentication > 0);
        assert_eq!(
            verified.cost.total,
            verified.cost.event_reconstruction
                + verified.cost.parent_authentication
                + verified.cost.accumulator_update
                + verified.cost.window_commitment
        );
        assert_eq!(
            verify_window(
                config,
                pinned_create,
                input.root(),
                input.count(),
                proof.window_digest,
                [0xFF; 32],
                proof.output_count,
                &proof,
            ),
            Err(CheckpointError::OutputMismatch)
        );
        let expected_window_digest = proof.window_digest;
        let expected_output_root = proof.output_root;
        let expected_output_count = proof.output_count;
        let mut wrong_window = proof;
        wrong_window.window_digest[0] ^= 1;
        assert_eq!(
            verify_window(
                config,
                pinned_create,
                input.root(),
                input.count(),
                expected_window_digest,
                expected_output_root,
                expected_output_count,
                &wrong_window,
            ),
            Err(CheckpointError::WindowDigestMismatch)
        );
    }

    #[test]
    fn prove_and_verify_accept_pinned_create_base_case() {
        let create = create_descriptor();
        let config = config(1);
        let proof = prove_window(
            config,
            create.event_root,
            &CausalSet::empty(),
            core::slice::from_ref(&create),
            &[],
        )
        .expect("build genesis window");
        let verified = verify_window(
            config,
            create.event_root,
            CausalSet::empty().root(),
            0,
            proof.window_digest,
            proof.output_root,
            proof.output_count,
            &proof,
        )
        .expect("verify genesis window");
        assert_eq!(verified.count, 1);
        assert_eq!(verified.root, proof.output_root);
    }

    #[test]
    fn prove_window_rejects_duplicate_and_forward_event_ids() {
        let external_bundle = bundle(2, vec![[0x19; 32]], 1);
        let external = WindowDescriptor {
            event_root: event_root(&external_bundle),
            bundle: external_bundle,
        };
        let input = CausalSet::empty().insert(external.event_root);
        let child_bundle = bundle(3, vec![external.event_root], 2);
        let child = WindowDescriptor {
            event_root: event_root(&child_bundle),
            bundle: child_bundle,
        };
        let config = config(2);

        assert!(matches!(
            prove_window(
                config,
                [0x99; 32],
                &input,
                &[child.clone(), child.clone()],
                core::slice::from_ref(&external),
            ),
            Err(CheckpointError::DuplicateEvent { index: 1 })
        ));

        let parent_bundle = bundle(4, vec![child.event_root], 3);
        let later_parent = WindowDescriptor {
            event_root: event_root(&parent_bundle),
            bundle: parent_bundle,
        };
        let earlier_child_bundle = bundle(5, vec![later_parent.event_root], 4);
        let earlier_child = WindowDescriptor {
            event_root: event_root(&earlier_child_bundle),
            bundle: earlier_child_bundle,
        };
        assert!(matches!(
            prove_window(
                config,
                [0x99; 32],
                &input,
                &[earlier_child, later_parent],
                core::slice::from_ref(&external),
            ),
            Err(CheckpointError::ParentNotEarlier { index: 0, .. })
        ));
    }

    #[test]
    fn rejects_non_canonical_fixed_shape_and_bad_inclusion_proof() {
        let external_bundle = bundle(2, vec![[0x10; 32]], 1);
        let external = WindowDescriptor {
            event_root: event_root(&external_bundle),
            bundle: external_bundle,
        };
        let input = CausalSet::empty().insert(external.event_root);
        let child_bundle = bundle(3, vec![external.event_root], 2);
        let child = WindowDescriptor {
            event_root: event_root(&child_bundle),
            bundle: child_bundle,
        };
        let config = config(2);
        let mut proof = prove_window(
            config,
            [0x99; 32],
            &input,
            core::slice::from_ref(&child),
            core::slice::from_ref(&external),
        )
        .expect("build proof");
        proof.events[1].active = true;
        assert_eq!(
            verify_window(
                config,
                [0x99; 32],
                input.root(),
                input.count(),
                proof.window_digest,
                proof.output_root,
                proof.output_count,
                &proof
            ),
            Err(CheckpointError::NonCanonicalPadding { index: 1 })
        );

        proof.events[1] = WindowProofSlot {
            active: false,
            descriptor: None,
            parents: core::iter::repeat_with(ParentSlot::inactive)
                .take(config.max_parents)
                .collect(),
            insertion: None,
        };
        proof.external_parents[0]
            .record
            .as_mut()
            .unwrap()
            .inclusion
            .terminal = causal::ProofTerminal::Empty;
        assert!(matches!(
            verify_window(
                config,
                [0x99; 32],
                input.root(),
                input.count(),
                proof.window_digest,
                proof.output_root,
                proof.output_count,
                &proof
            ),
            Err(CheckpointError::InvalidExternalParent { .. })
        ));
    }

    #[test]
    fn rejects_depth_recurrence_mismatch() {
        let external_bundle = bundle(2, vec![[0x20; 32]], 1);
        let external = WindowDescriptor {
            event_root: event_root(&external_bundle),
            bundle: external_bundle,
        };
        let input = CausalSet::empty().insert(external.event_root);
        let child_bundle = bundle(4, vec![external.event_root], 3);
        let child = WindowDescriptor {
            event_root: event_root(&child_bundle),
            bundle: child_bundle,
        };

        assert!(matches!(
            prove_window(
                config(1),
                [0x99; 32],
                &input,
                core::slice::from_ref(&child),
                core::slice::from_ref(&external),
            ),
            Err(CheckpointError::Depth {
                index: 0,
                error: DepthError::Mismatch {
                    expected: 3,
                    actual: 4
                }
            })
        ));
    }

    fn window(entries: Vec<(Hash, StructuralBundle)>, padding: usize) -> Window {
        let mut slots: Vec<EventSlot> = entries
            .into_iter()
            .map(|(root, bundle)| EventSlot::active(root, bundle))
            .collect();
        slots.extend(core::iter::repeat_with(EventSlot::inactive).take(padding));
        Window { slots }
    }

    #[test]
    fn accepts_ordered_window_and_updates_the_accumulator() {
        let parent = [0x11; 32];
        let input = CausalSet::empty().insert(parent);

        let first_bundle = bundle(2, vec![parent], 1);
        let first_root = event_root(&first_bundle);
        let second_bundle = bundle(3, vec![first_root], 2);
        let second_root = event_root(&second_bundle);

        let result = check_window(
            config(2),
            None,
            &input,
            |id| (*id == parent).then_some(1),
            &window(
                vec![(first_root, first_bundle), (second_root, second_bundle)],
                0,
            ),
        )
        .expect("ordered window");

        assert_eq!(result.set.count(), 3);
        assert!(result.set.contains(&parent));
        assert!(result.set.contains(&first_root));
        assert!(result.set.contains(&second_root));
        assert_eq!(result.cost.events, 2);
        assert_eq!(result.cost.parent_checks, 2);
    }

    #[test]
    fn rejects_forward_parent_references() {
        let later_bundle = bundle(2, vec![[0x77; 32]], 1);
        let later_root = event_root(&later_bundle);
        let first_bundle = bundle(2, vec![later_root], 1);
        let first_root = event_root(&first_bundle);

        let error = check_window(
            config(2),
            None,
            &CausalSet::empty(),
            |_| Some(1),
            &window(
                vec![(first_root, first_bundle), (later_root, later_bundle)],
                0,
            ),
        )
        .expect_err("forward reference");

        assert!(matches!(
            error,
            CheckpointError::ParentNotEarlier { index: 0, .. }
        ));
    }

    #[test]
    fn rejects_missing_and_duplicate_parents() {
        let parent = [0x21; 32];
        let duplicate_bundle = bundle(2, vec![parent], 1);
        let duplicate_root = event_root(&duplicate_bundle);

        let error = check_window(
            config(1),
            None,
            &CausalSet::empty(),
            |_| Some(1),
            &window(vec![(duplicate_root, duplicate_bundle.clone())], 0),
        )
        .expect_err("missing parent");
        assert!(matches!(
            error,
            CheckpointError::MissingParent { index: 0, .. }
        ));

        let input = CausalSet::empty().insert(parent).insert(duplicate_root);
        let error = check_window(
            config(1),
            None,
            &input,
            |_| Some(1),
            &window(vec![(duplicate_root, duplicate_bundle)], 0),
        )
        .expect_err("duplicate event");
        assert!(matches!(
            error,
            CheckpointError::DuplicateEvent { index: 0 }
        ));
    }

    #[test]
    fn rejects_non_canonical_padding() {
        let mut window = window(Vec::new(), 1);
        window.slots[0].bundle.depth = 1;

        let error = check_window(config(1), None, &CausalSet::empty(), |_| Some(1), &window)
            .expect_err("padding");
        assert_eq!(error, CheckpointError::NonCanonicalPadding { index: 0 });
    }

    #[test]
    fn rejects_too_many_parents() {
        let parent = [0x31; 32];
        let bundle = bundle(2, vec![parent, [0x32; 32], [0x33; 32]], 1);
        let root = event_root(&bundle);
        let error = check_window(
            config(1),
            None,
            &CausalSet::empty().insert(parent),
            |_| Some(1),
            &window(vec![(root, bundle)], 0),
        )
        .expect_err("too many parents");
        assert!(matches!(
            error,
            CheckpointError::TooManyParents {
                index: 0,
                actual: 3,
                max: 2
            }
        ));
    }

    #[cfg(feature = "checkpoint-cost")]
    #[test]
    fn reports_hash_compressions() {
        let parent = [0x41; 32];
        let bundle = bundle(2, vec![parent], 1);
        let root = event_root(&bundle);
        let result = check_window(
            config(1),
            None,
            &CausalSet::empty().insert(parent),
            |_| Some(1),
            &window(vec![(root, bundle)], 0),
        )
        .expect("window");

        assert!(result.cost.event_reconstruction > 0);
        assert!(result.cost.accumulator_update > 0);
        assert_eq!(
            result.cost.total,
            result.cost.event_reconstruction + result.cost.accumulator_update
        );
    }
}
