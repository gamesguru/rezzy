//! **Unstable:** prototype wire commitment for MSC00DD lineage-scoped upgrades.
//!
//! Enable with the `unstable-msc00dd` feature. This is experimental scaffolding,
//! not a wire-ready room version, and nothing outside the tests consumes it yet.
//!
//! This module fixes the two pieces that are independent of the room-version
//! plumbing:
//!
//! - [`PredecessorCommitment`] carries an explicit `state_digest_key`, so a
//!   validator never has to infer the CHAMP routing key by walking ancestor
//!   create events.
//! - [`LtHashStream`] verifies unordered state chunks in constant memory,
//!   which is the checkpoint/streaming side of `state_lthash`.
//!
//! It is intentionally not wired into room creation or federation yet. The
//! tests pin the wire semantics before the room-version code depends on them.

pub mod proof;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::hamt::StructuralHash;
use crate::incremental::LtHash;
use crate::state::hamt_root::StateHamtRoot;

/// Wire profile for an `MSC00DC` `MTHN\x01` Merkle root.
pub const MSC00DC_V1_PROFILE: &str = "msc00dc:v1";

/// How the wire CHAMP root is keyed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateDigestKey {
    /// Public `structural_key`, usually the carryover-anchor room id.
    Public(String),
    /// Server-local key derived with a secret. Such a root cannot be published.
    ServerLocal,
}

/// One `(event_type, state_key) -> event_id` state entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateEntry<'a> {
    /// State event type, for example `m.room.member`.
    pub event_type: &'a str,
    /// State key; the empty string for room-wide state.
    pub state_key: &'a str,
    /// Event ID of the winning state event.
    pub event_id: &'a str,
}

impl<'a> StateEntry<'a> {
    /// Builds a state entry.
    #[must_use]
    pub const fn new(event_type: &'a str, state_key: &'a str, event_id: &'a str) -> Self {
        Self {
            event_type,
            state_key,
            event_id,
        }
    }
}

/// A wire state commitment for the predecessor checkpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateCommitment {
    /// `BLAKE3` digest of the `LtHash16` lattice for `S_pre`.
    pub state_lthash: [u8; 32],
    /// Canonical Merkle/CHAMP root for `S_pre`.
    pub state_digest: StructuralHash,
    /// Public `structural_key` used to build `state_digest`.
    pub state_digest_key: String,
    /// Wire profile for `state_digest`.
    pub state_digest_profile: &'static str,
}

/// The predecessor pointer carried in the successor's `m.room.create`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PredecessorCommitment {
    /// Immediate predecessor room id.
    pub room_id: String,
    /// Event id of the predecessor checkpoint.
    pub checkpoint_event_id: String,
    /// Commitment to the predecessor's `S_pre`.
    pub commitment: StateCommitment,
}

/// Why a wire commitment cannot be built or validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitmentError {
    /// A public digest key was empty.
    EmptyDigestKey,
    /// The local root is keyed with a server secret and cannot be published.
    ServerLocalDigestKey,
    /// The supplied digest key does not match the root's routing prefix.
    DigestKeyDoesNotMatchRoot,
    /// An excluded key is present, but points at a different event id.
    ExcludedEntryMismatch,
    /// The same excluded `(type, state_key)` appeared more than once.
    DuplicateExcludedKey,
    /// The successor's digest key is not the one the predecessor pinned.
    DigestKeyNotPinned,
}

fn state_seed(entry: StateEntry<'_>) -> LtHash {
    let event_id: &dyn core::fmt::Display = &entry.event_id;
    LtHash::seed(entry.event_type, entry.state_key, event_id)
}

/// Subtracts excluded entries from a cached root lattice, checking each entry.
///
/// The caller supplies a lookup over the predecessor's resolved state. An
/// excluded key is subtracted only when the root really contains that exact
/// `(type, state_key) -> event_id` tuple. A present key with a different event
/// id is a hard error, because blind subtraction corrupts the homomorphic sum.
///
/// # Errors
/// Returns [`CommitmentError::DuplicateExcludedKey`] when the same
/// `(type, state_key)` appears more than once, or
/// [`CommitmentError::ExcludedEntryMismatch`] when the key exists but the event
/// id differs.
pub fn checkpoint_lthash_checked(
    root_lattice: LtHash,
    excluded: &[StateEntry<'_>],
    mut lookup: impl FnMut(&str, &str) -> Option<String>,
) -> Result<LtHash, CommitmentError> {
    let mut lattice = root_lattice;
    let mut seen: Vec<(&str, &str)> = Vec::with_capacity(excluded.len());
    for entry in excluded {
        let key = (entry.event_type, entry.state_key);
        if seen.contains(&key) {
            return Err(CommitmentError::DuplicateExcludedKey);
        }
        seen.push(key);

        match lookup(entry.event_type, entry.state_key) {
            Some(found) if found == entry.event_id => {
                lattice.sub_seed(&state_seed(*entry));
            }
            Some(_) => return Err(CommitmentError::ExcludedEntryMismatch),
            None => {}
        }
    }
    Ok(lattice)
}

/// Builds a wire commitment from a full predecessor root and a pre-state digest.
///
/// `pre_state_digest` is the canonical CHAMP root for `S_pre`: the caller must
/// remove the present excluded entries from the pinned root with CHAMP's
/// canonical collapse before calling this. This prototype does not rebuild the
/// tree; it only derives the lattice and carries the digest.
///
/// # Errors
/// Returns [`CommitmentError`] when the digest key is empty, server-local, does
/// not match the root's structural prefix, or an excluded entry is mismatched.
pub fn commitment_from_root(
    predecessor_room_id: &str,
    checkpoint_event_id: &str,
    root: &StateHamtRoot,
    pre_state_digest: StructuralHash,
    digest_key: StateDigestKey,
    excluded: &[StateEntry<'_>],
    lookup: impl FnMut(&str, &str) -> Option<String>,
) -> Result<PredecessorCommitment, CommitmentError> {
    let key = match digest_key {
        StateDigestKey::Public(key) if key.is_empty() => {
            return Err(CommitmentError::EmptyDigestKey);
        }
        StateDigestKey::Public(key) => key,
        StateDigestKey::ServerLocal => return Err(CommitmentError::ServerLocalDigestKey),
    };
    if key.as_bytes() != root.prefix.as_slice() {
        return Err(CommitmentError::DigestKeyDoesNotMatchRoot);
    }

    Ok(PredecessorCommitment {
        room_id: predecessor_room_id.to_string(),
        checkpoint_event_id: checkpoint_event_id.to_string(),
        commitment: StateCommitment {
            state_lthash: checkpoint_lthash_checked(root.lattice, excluded, lookup)?.digest(),
            state_digest: pre_state_digest,
            state_digest_key: key,
            state_digest_profile: MSC00DC_V1_PROFILE,
        },
    })
}

/// Validates that a successor keeps the predecessor's digest key.
///
/// - A non-lineage predecessor has no pinned key, so the successor MUST use the
///   predecessor room id as its key.
/// - A lineage predecessor with the same profile pins its key exactly.
/// - A profile change is the only case that may re-key, and it re-keys to the
///   predecessor room id.
///
/// # Errors
/// Returns [`CommitmentError::EmptyDigestKey`] for an empty successor key, or
/// [`CommitmentError::DigestKeyNotPinned`] when the key does not follow the
/// rule above.
pub fn validate_successor_digest_key(
    predecessor_room_id: &str,
    predecessor: Option<&PredecessorCommitment>,
    successor_digest_key: &str,
    successor_digest_profile: &str,
) -> Result<(), CommitmentError> {
    if successor_digest_key.is_empty() {
        return Err(CommitmentError::EmptyDigestKey);
    }

    let matches = match predecessor {
        Some(previous) if successor_digest_profile == previous.commitment.state_digest_profile => {
            successor_digest_key == previous.commitment.state_digest_key
        }
        None | Some(_) => successor_digest_key == predecessor_room_id,
    };

    if matches {
        Ok(())
    } else {
        Err(CommitmentError::DigestKeyNotPinned)
    }
}

/// Constant-memory verifier for unordered state chunks.
///
/// A joining server can add entries in any order, including out of order across
/// batches, before it has enough information to build a canonical CHAMP root.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LtHashStream {
    lattice: LtHash,
}

impl Default for LtHashStream {
    fn default() -> Self {
        Self::new()
    }
}

impl LtHashStream {
    /// Starts an empty accumulator.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            lattice: LtHash::ZERO,
        }
    }

    /// Adds one state entry.
    pub fn insert(&mut self, entry: StateEntry<'_>) {
        self.lattice.add_seed(&state_seed(entry));
    }

    /// Removes one state entry previously inserted.
    pub fn remove(&mut self, entry: StateEntry<'_>) {
        self.lattice.sub_seed(&state_seed(entry));
    }

    /// Collapses the accumulator to its 32-byte wire digest.
    #[must_use]
    pub fn digest(&self) -> [u8; 32] {
        self.lattice.digest()
    }

    /// Returns whether the stream matches an expected wire digest.
    #[must_use]
    pub fn matches(&self, expected: &[u8; 32]) -> bool {
        self.digest() == *expected
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hamt::state_group_id_from_lthash;

    const CREATE: StateEntry<'static> = StateEntry::new("m.room.create", "", "$create:example.org");
    const TOMBSTONE: StateEntry<'static> =
        StateEntry::new("m.room.tombstone", "", "$tombstone:example.org");
    const UPGRADE: StateEntry<'static> =
        StateEntry::new("m.room.upgrade", "", "$upgrade:example.org");
    const ALICE: StateEntry<'static> =
        StateEntry::new("m.room.member", "@alice:example.org", "$alice:example.org");
    const BOB: StateEntry<'static> =
        StateEntry::new("m.room.member", "@bob:example.org", "$bob:example.org");

    fn stream(entries: &[StateEntry<'_>]) -> LtHashStream {
        let mut stream = LtHashStream::new();
        for entry in entries {
            stream.insert(*entry);
        }
        stream
    }

    fn lookup<'a>(entries: &'a [StateEntry<'a>]) -> impl FnMut(&str, &str) -> Option<String> + 'a {
        move |event_type, state_key| {
            entries
                .iter()
                .find(|entry| entry.event_type == event_type && entry.state_key == state_key)
                .map(|entry| entry.event_id.to_string())
        }
    }

    fn root(prefix: &[u8], lattice: &LtHash) -> StateHamtRoot {
        StateHamtRoot {
            prefix: prefix.to_vec(),
            room_id: "!epoch1:example.org".to_string(),
            root_hash: [7; 32],
            state_group_id: state_group_id_from_lthash(lattice),
            lattice: *lattice,
        }
    }

    #[test]
    fn checkpoint_lthash_matches_rebuilt_pre_state() {
        let full = stream(&[CREATE, TOMBSTONE, UPGRADE, ALICE, BOB]);
        let pre = checkpoint_lthash_checked(
            full.lattice,
            &[CREATE, TOMBSTONE, UPGRADE],
            lookup(&[CREATE, TOMBSTONE, UPGRADE, ALICE, BOB]),
        )
        .expect("present entries subtract cleanly");
        let rebuilt = stream(&[ALICE, BOB]);

        assert_eq!(pre.digest(), rebuilt.digest());
    }

    #[test]
    fn checkpoint_lthash_skips_absent_entries() {
        let full = stream(&[ALICE, BOB]);
        let pre = checkpoint_lthash_checked(
            full.lattice,
            &[CREATE, TOMBSTONE, UPGRADE],
            lookup(&[ALICE, BOB]),
        )
        .expect("absent entries are a no-op");
        let rebuilt = stream(&[ALICE, BOB]);

        assert_eq!(pre.digest(), rebuilt.digest());
    }

    #[test]
    fn checkpoint_lthash_rejects_mismatched_event_id() {
        let full = stream(&[CREATE, ALICE]);
        let error = checkpoint_lthash_checked(
            full.lattice,
            &[StateEntry::new(
                "m.room.create",
                "",
                "$different:example.org",
            )],
            lookup(&[CREATE, ALICE]),
        )
        .expect_err("a present key with a different event id must not subtract");
        assert_eq!(error, CommitmentError::ExcludedEntryMismatch);
    }

    #[test]
    fn checkpoint_lthash_rejects_duplicate_excluded_keys() {
        let full = stream(&[CREATE, ALICE]);
        let error =
            checkpoint_lthash_checked(full.lattice, &[CREATE, CREATE], lookup(&[CREATE, ALICE]))
                .expect_err("duplicate keys must not subtract twice");
        assert_eq!(error, CommitmentError::DuplicateExcludedKey);
    }

    #[test]
    fn streaming_lthash_is_order_independent() {
        let forward = stream(&[CREATE, ALICE, BOB, TOMBSTONE, UPGRADE]);
        let reverse = stream(&[UPGRADE, TOMBSTONE, BOB, ALICE, CREATE]);

        assert_eq!(forward.digest(), reverse.digest());
    }

    #[test]
    fn streaming_rejects_a_flipped_chunk() {
        let expected = stream(&[ALICE, BOB]).digest();
        let mut tampered = stream(&[ALICE]);
        tampered.insert(StateEntry::new(
            "m.room.member",
            "@bob:example.org",
            "$not-bob:example.org",
        ));

        assert!(!tampered.matches(&expected));
    }

    #[test]
    fn commitment_carries_explicit_digest_key() {
        let prefix = b"!v12:example.org";
        let full = stream(&[CREATE, TOMBSTONE, UPGRADE, ALICE, BOB]);
        let root = root(prefix, &full.lattice);
        let commitment = commitment_from_root(
            "!epoch1:example.org",
            "$checkpoint:example.org",
            &root,
            [8; 32],
            StateDigestKey::Public("!v12:example.org".to_string()),
            &[CREATE, TOMBSTONE, UPGRADE],
            lookup(&[CREATE, TOMBSTONE, UPGRADE, ALICE, BOB]),
        )
        .expect("public keyed root must be publishable");

        assert_eq!(commitment.room_id, "!epoch1:example.org");
        assert_eq!(commitment.checkpoint_event_id, "$checkpoint:example.org");
        assert_eq!(commitment.commitment.state_digest_key, "!v12:example.org");
        assert_eq!(
            commitment.commitment.state_digest_profile,
            MSC00DC_V1_PROFILE
        );
        assert_eq!(commitment.commitment.state_digest, [8; 32]);
        assert_eq!(
            commitment.commitment.state_lthash,
            stream(&[ALICE, BOB]).digest()
        );
    }

    #[test]
    fn server_local_digest_key_cannot_be_published() {
        let full = stream(&[ALICE]);
        let root = root(b"!v12:example.org", &full.lattice);

        assert_eq!(
            commitment_from_root(
                "!epoch1:example.org",
                "$checkpoint:example.org",
                &root,
                [8; 32],
                StateDigestKey::ServerLocal,
                &[],
                lookup(&[]),
            ),
            Err(CommitmentError::ServerLocalDigestKey)
        );
    }

    #[test]
    fn digest_key_must_match_root_prefix() {
        let full = stream(&[ALICE]);
        let root = root(b"!v12:example.org", &full.lattice);

        assert_eq!(
            commitment_from_root(
                "!epoch1:example.org",
                "$checkpoint:example.org",
                &root,
                [8; 32],
                StateDigestKey::Public("!other:example.org".to_string()),
                &[],
                lookup(&[]),
            ),
            Err(CommitmentError::DigestKeyDoesNotMatchRoot)
        );
    }

    #[test]
    fn non_lineage_predecessor_must_use_its_room_id() {
        assert_eq!(
            validate_successor_digest_key(
                "!v12:example.org",
                None,
                "!v12:example.org",
                MSC00DC_V1_PROFILE,
            ),
            Ok(())
        );
        assert_eq!(
            validate_successor_digest_key(
                "!v12:example.org",
                None,
                "!chosen:example.org",
                MSC00DC_V1_PROFILE,
            ),
            Err(CommitmentError::DigestKeyNotPinned)
        );
    }

    #[test]
    fn lineage_predecessor_pins_the_same_key() {
        let previous = PredecessorCommitment {
            room_id: "!epoch1:example.org".to_string(),
            checkpoint_event_id: "$checkpoint:example.org".to_string(),
            commitment: StateCommitment {
                state_lthash: [1; 32],
                state_digest: [2; 32],
                state_digest_key: "!v12:example.org".to_string(),
                state_digest_profile: MSC00DC_V1_PROFILE,
            },
        };

        assert_eq!(
            validate_successor_digest_key(
                "!epoch1:example.org",
                Some(&previous),
                "!v12:example.org",
                MSC00DC_V1_PROFILE,
            ),
            Ok(())
        );
        assert_eq!(
            validate_successor_digest_key(
                "!epoch1:example.org",
                Some(&previous),
                "!chosen:example.org",
                MSC00DC_V1_PROFILE,
            ),
            Err(CommitmentError::DigestKeyNotPinned)
        );
    }

    #[test]
    fn profile_change_may_rekey_to_the_predecessor() {
        let previous = PredecessorCommitment {
            room_id: "!epoch1:example.org".to_string(),
            checkpoint_event_id: "$checkpoint:example.org".to_string(),
            commitment: StateCommitment {
                state_lthash: [1; 32],
                state_digest: [2; 32],
                state_digest_key: "!v12:example.org".to_string(),
                state_digest_profile: MSC00DC_V1_PROFILE,
            },
        };

        assert_eq!(
            validate_successor_digest_key(
                "!epoch1:example.org",
                Some(&previous),
                "!epoch1:example.org",
                "msc00dc:v2",
            ),
            Ok(())
        );
    }
}
