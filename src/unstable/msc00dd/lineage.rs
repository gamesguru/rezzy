//! **Unstable:** verified construction of [`LineageEpoch`] inputs.
//!
//! Enable with `unstable-msc00dd`. The resolver must never trust a
//! caller-supplied `committed` map. This builder derives it from a
//! [`RemovedState`] only after checking that the root matches the predecessor
//! commitment's digest, lattice, key, and profile.

use alloc::string::{String, ToString};

use crate::basespec::event_types::{EventType, M_ROOM_CREATE, M_ROOM_TOMBSTONE};
use crate::hamt::{HamtVisitError, NodeResolver};
use crate::resolve::sorting::LineageEpoch;
use crate::unstable::msc00dd::epoch::M_ROOM_UPGRADE;
use crate::unstable::msc00dd::{
    LtHashStream, PredecessorCommitment, RemovedState, StateEntry,
    MSC4500_LTHASH16_BLAKE3_V1_PROFILE, MTHN_BLAKE3_V1_PROFILE,
};
use crate::FastMap;

/// Why a verified lineage epoch could not be built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineageBuildError {
    /// The commitment names a different `state_digest` profile.
    DigestProfileMismatch,
    /// The commitment names a different `state_lthash` profile.
    LthashProfileMismatch,
    /// The commitment's Merkle root does not match the supplied root.
    DigestMismatch,
    /// The commitment's `LtHash` does not match the supplied lattice.
    LthashMismatch,
    /// The commitment's digest key does not match the root's routing key.
    DigestKeyMismatch,
    /// A lazy HAMT child could not be resolved.
    ResolverFailed,
    /// The root or a child was malformed.
    InvalidTree(&'static str),
    /// `S_pre` contains an entry excluded by the protocol.
    ExcludedEntryPresent,
}

/// A verified successor view that owns the committed map.
///
/// [`Self::epoch`] borrows this value, so keep it alive for the duration of
/// resolution.
#[derive(Debug, Clone)]
pub struct VerifiedLineage {
    current_room_id: String,
    floor_event_id: String,
    committed: FastMap<(EventType, String), String>,
}

impl VerifiedLineage {
    /// Builds a verified lineage view from a stripped `S_pre` root.
    ///
    /// The floor is the committed `m.room.power_levels` entry when one exists,
    /// otherwise `successor_create_event_id` (the new `$create_new`).
    ///
    /// # Errors
    /// Returns [`LineageBuildError`] when the commitment does not match the
    /// supplied root or the tree cannot be walked.
    pub fn from_removed_state<E, F>(
        current_room_id: impl Into<String>,
        successor_create_event_id: &str,
        checkpoint: &RemovedState,
        commitment: &PredecessorCommitment,
        resolver: &mut F,
    ) -> Result<Self, LineageBuildError>
    where
        F: NodeResolver<crate::state::hamt_root::StateHamtKey, String, E>,
    {
        if commitment.commitment.state_digest_profile != MTHN_BLAKE3_V1_PROFILE {
            return Err(LineageBuildError::DigestProfileMismatch);
        }
        if commitment.commitment.state_lthash_profile != MSC4500_LTHASH16_BLAKE3_V1_PROFILE {
            return Err(LineageBuildError::LthashProfileMismatch);
        }
        if commitment.commitment.state_digest != checkpoint.root.structural_hash {
            return Err(LineageBuildError::DigestMismatch);
        }
        if commitment.commitment.state_lthash != checkpoint.lattice.digest() {
            return Err(LineageBuildError::LthashMismatch);
        }
        if commitment.commitment.state_digest_key.as_bytes() != checkpoint.structural_key.as_slice()
        {
            return Err(LineageBuildError::DigestKeyMismatch);
        }

        let mut committed = FastMap::default();
        let mut stream = LtHashStream::new();
        let mut excluded_entry_present = false;
        checkpoint
            .root
            .visit_entries(resolver, &mut |key, value| {
                let event_type = key.0.as_str();
                let state_key = key.1.as_str();
                if state_key.is_empty()
                    && matches!(
                        event_type,
                        M_ROOM_CREATE | M_ROOM_TOMBSTONE | M_ROOM_UPGRADE
                    )
                {
                    excluded_entry_present = true;
                }
                stream.insert(StateEntry::new(event_type, state_key, value));
                committed.insert(key.clone(), value.clone());
                Ok::<(), ()>(())
            })
            .map_err(|error| map_visit_error(&error))?;
        if excluded_entry_present {
            return Err(LineageBuildError::ExcludedEntryPresent);
        }
        if !stream.matches(&commitment.commitment.state_lthash) {
            return Err(LineageBuildError::LthashMismatch);
        }

        let floor_event_id = committed
            .get(&(EventType::RoomPowerLevels, String::new()))
            .cloned()
            .unwrap_or_else(|| successor_create_event_id.to_string());

        Ok(Self {
            current_room_id: current_room_id.into(),
            floor_event_id,
            committed,
        })
    }

    /// Borrows this verified view as resolver input.
    #[must_use]
    pub fn epoch(&self) -> LineageEpoch<'_, String> {
        LineageEpoch {
            current_room_id: &self.current_room_id,
            floor_event_id: Some(&self.floor_event_id),
            committed: &self.committed,
        }
    }

    /// Returns the committed `S_pre` map.
    #[must_use]
    pub fn committed(&self) -> &FastMap<(EventType, String), String> {
        &self.committed
    }

    /// Returns the derived mainline floor.
    #[must_use]
    pub fn floor_event_id(&self) -> &str {
        &self.floor_event_id
    }
}

fn map_visit_error<E>(error: &HamtVisitError<E, ()>) -> LineageBuildError {
    match error {
        HamtVisitError::Resolve(_) => LineageBuildError::ResolverFailed,
        HamtVisitError::CorruptNode(reason) => LineageBuildError::InvalidTree(reason),
        HamtVisitError::MaxDepthExceeded { .. } => {
            LineageBuildError::InvalidTree("max depth exceeded")
        }
        HamtVisitError::Visitor(()) => LineageBuildError::InvalidTree("visitor rejected entry"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hamt::{build_hamt_root_handle, HamtNode, StructuralHash};
    use crate::state::hamt_root::StateHamtKey;
    use crate::unstable::msc00dd::{commitment_from_checkpoint, StateDigestKey, StateEntry};
    use alloc::sync::Arc;

    const PREFIX: &[u8] = b"!v12:example.org";
    const PL: StateEntry<'static> =
        StateEntry::new("m.room.power_levels", "", "$pl-old:example.org");
    const ALICE: StateEntry<'static> =
        StateEntry::new("m.room.member", "@alice:example.org", "$alice:example.org");

    fn no_resolver(_: &StructuralHash) -> Result<Arc<HamtNode<StateHamtKey, String>>, ()> {
        panic!("fresh roots do not need a resolver")
    }

    fn checkpoint(entries: &[StateEntry<'_>]) -> (RemovedState, PredecessorCommitment) {
        let lattice = {
            let mut stream = crate::unstable::msc00dd::LtHashStream::new();
            for entry in entries {
                stream.insert(*entry);
            }
            stream.lattice
        };
        let (_, root) = build_hamt_root_handle(
            PREFIX,
            &lattice,
            entries.iter().map(|entry| {
                (
                    (
                        EventType::from(entry.event_type),
                        entry.state_key.to_string(),
                    ),
                    entry.event_id.to_string(),
                )
            }),
        );
        let removed = RemovedState {
            root,
            lattice,
            structural_key: PREFIX.to_vec(),
        };
        let commitment = commitment_from_checkpoint(
            "!v12:example.org",
            "$checkpoint:example.org",
            &removed,
            StateDigestKey::Public("!v12:example.org".to_string()),
        )
        .expect("public commitment");
        (removed, commitment)
    }

    #[test]
    fn builds_verified_view_from_removed_state() {
        let (removed, commitment) = checkpoint(&[PL, ALICE]);
        let verified = VerifiedLineage::from_removed_state(
            "!epoch1:example.org",
            "$create-new:example.org",
            &removed,
            &commitment,
            &mut no_resolver,
        )
        .expect("verified checkpoint");

        assert_eq!(verified.floor_event_id(), PL.event_id);
        assert!(verified.epoch().is_committed_state_entry(
            EventType::RoomMember,
            "@alice:example.org",
            &ALICE.event_id.to_string(),
        ));
    }

    #[test]
    fn uses_successor_create_when_no_power_levels_exist() {
        let (removed, commitment) = checkpoint(&[ALICE]);
        let verified = VerifiedLineage::from_removed_state(
            "!epoch1:example.org",
            "$create-new:example.org",
            &removed,
            &commitment,
            &mut no_resolver,
        )
        .expect("verified checkpoint");

        assert_eq!(verified.floor_event_id(), "$create-new:example.org");
    }

    #[test]
    fn rejects_mismatched_commitments() {
        let (removed, mut commitment) = checkpoint(&[ALICE]);
        commitment.commitment.state_digest = [9; 32];
        let error = VerifiedLineage::from_removed_state(
            "!epoch1:example.org",
            "$create-new:example.org",
            &removed,
            &commitment,
            &mut no_resolver,
        )
        .expect_err("mismatched digest must be rejected");
        assert_eq!(error, LineageBuildError::DigestMismatch);
    }

    #[test]
    fn rejects_unknown_state_lthash_profile() {
        let (removed, mut commitment) = checkpoint(&[ALICE]);
        commitment.commitment.state_lthash_profile = "lthash16-shake256:v0";
        let error = VerifiedLineage::from_removed_state(
            "!epoch1:example.org",
            "$create-new:example.org",
            &removed,
            &commitment,
            &mut no_resolver,
        )
        .expect_err("an unknown accumulator profile must fail closed");
        assert_eq!(error, LineageBuildError::LthashProfileMismatch);
    }

    #[test]
    fn rejects_lattice_that_does_not_match_walked_entries() {
        let (mut removed, mut commitment) = checkpoint(&[ALICE]);
        // Keep the commitment self-consistent with the supplied lattice, but
        // make both disagree with the entries actually stored in the root.
        let (other, other_commitment) = checkpoint(&[PL]);
        removed.lattice = other.lattice;
        commitment.commitment.state_lthash = other_commitment.commitment.state_lthash;

        let error = VerifiedLineage::from_removed_state(
            "!epoch1:example.org",
            "$create-new:example.org",
            &removed,
            &commitment,
            &mut no_resolver,
        )
        .expect_err("a stale lattice must not pass verification");
        assert_eq!(error, LineageBuildError::LthashMismatch);
    }

    #[test]
    fn rejects_unstripped_excluded_state() {
        let excluded = [
            StateEntry::new("m.room.create", "", "$create-old:example.org"),
            StateEntry::new("m.room.tombstone", "", "$tombstone-old:example.org"),
            StateEntry::new("m.room.upgrade", "", "$upgrade-old:example.org"),
        ];
        for entry in excluded {
            let (removed, commitment) = checkpoint(&[entry, ALICE]);
            let error = VerifiedLineage::from_removed_state(
                "!epoch1:example.org",
                "$create-new:example.org",
                &removed,
                &commitment,
                &mut no_resolver,
            )
            .expect_err("S_pre must exclude the room-wide control entries");
            assert_eq!(error, LineageBuildError::ExcludedEntryPresent);
        }
    }
}
