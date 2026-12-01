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
//! - [`StateCommitment`] names each commitment's wire profile explicitly:
//!   [`MTHN_BLAKE3_V1_PROFILE`] for `state_digest` and
//!   [`MSC4500_LTHASH16_BLAKE3_V1_PROFILE`] for `state_lthash`.
//!
//! It is intentionally not wired into room creation or federation yet. The
//! tests pin the wire semantics before the room-version code depends on them.

pub mod creators;
pub mod epoch;
pub mod lineage;
pub mod proof;
pub mod sorting;

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use crate::basespec::event_types::EventType;
use crate::hamt::{insert, remove, HamtMutateError, HamtNode, NodeResolver, StructuralHash};
use crate::incremental::LtHash;
use crate::state::hamt_root::StateHamtKey;

/// Wire profile for the BLAKE3-keyed `MTHN\x01` CHAMP Merkle root used by
/// `state_digest`. This does not describe `state_lthash`, which is a separate
/// `LtHash16` lattice digest.
pub const MTHN_BLAKE3_V1_PROFILE: &str = "mthn-blake3:v1";

/// Wire profile for `state_lthash`: MSC4500's primary `lthash16-blake3-v1`
/// accumulator.
///
/// This names the MSC4500 algorithm identifier, not its internal
/// `msc4500:lthash16:blake3:v1` domain-separation tag.
pub const MSC4500_LTHASH16_BLAKE3_V1_PROFILE: &str = "lthash16-blake3-v1";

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
    /// Wire profile for `state_lthash`, naming the MSC4500 primary
    /// accumulator algorithm.
    pub state_lthash_profile: &'static str,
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
    /// The `S_pre` root still contains `(m.room.create, "")`.
    CreateAlreadyPresent,
    /// The HAMT mutation resolver failed.
    ResolverFailed,
    /// The HAMT was malformed or exceeded its routing depth.
    InvalidTree(&'static str),
}

/// A predecessor root after the excluded state entries were removed.
#[derive(Debug, Clone)]
pub struct RemovedState {
    /// The resulting `S_pre` CHAMP root.
    pub root: Arc<HamtNode<StateHamtKey, String>>,
    /// The `S_pre` lattice after subtraction.
    pub lattice: LtHash,
    /// Public routing key of the root.
    pub structural_key: Vec<u8>,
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

/// Removes the present excluded entries from a pinned predecessor root.
///
/// Every removal uses the persistent CHAMP path and its canonical single-entry
/// collapse. An absent key is a no-op; a present key with a different event id
/// aborts the whole operation.
///
/// # Errors
/// Returns [`CommitmentError`] when an excluded key is duplicated or
/// mismatched, the resolver fails, or the tree is malformed.
pub fn remove_excluded_state<F, E>(
    root: &Arc<HamtNode<StateHamtKey, String>>,
    structural_key: &[u8],
    mut lattice: LtHash,
    excluded: &[StateEntry<'_>],
    resolver: &mut F,
) -> Result<RemovedState, CommitmentError>
where
    F: NodeResolver<StateHamtKey, String, E>,
{
    let mut current = Arc::clone(root);
    let mut seen: Vec<(&str, &str)> = Vec::with_capacity(excluded.len());

    for entry in excluded {
        let dedup = (entry.event_type, entry.state_key);
        if seen.contains(&dedup) {
            return Err(CommitmentError::DuplicateExcludedKey);
        }
        seen.push(dedup);

        let key = (
            EventType::from(entry.event_type),
            entry.state_key.to_string(),
        );
        let (next, old) = remove(&current, structural_key, &key, resolver)
            .map_err(|error| map_hamt_error(&error))?;

        match old {
            Some(found) if found == entry.event_id => {
                current = next;
                lattice.sub_seed(&state_seed(*entry));
            }
            Some(_) => return Err(CommitmentError::ExcludedEntryMismatch),
            None => current = next,
        }
    }

    Ok(RemovedState {
        root: current,
        lattice,
        structural_key: structural_key.to_vec(),
    })
}

/// Builds a wire commitment from a root that already had its excluded entries
/// removed with [`remove_excluded_state`].
///
/// # Errors
/// Returns [`CommitmentError`] when the digest key is empty, server-local, or
/// does not match the checkpoint's structural key.
pub fn commitment_from_checkpoint(
    predecessor_room_id: &str,
    checkpoint_event_id: &str,
    checkpoint: &RemovedState,
    digest_key: StateDigestKey,
) -> Result<PredecessorCommitment, CommitmentError> {
    let key = match digest_key {
        StateDigestKey::Public(key) if key.is_empty() => {
            return Err(CommitmentError::EmptyDigestKey);
        }
        StateDigestKey::Public(key) => key,
        StateDigestKey::ServerLocal => return Err(CommitmentError::ServerLocalDigestKey),
    };
    if key.as_bytes() != checkpoint.structural_key.as_slice() {
        return Err(CommitmentError::DigestKeyDoesNotMatchRoot);
    }

    Ok(PredecessorCommitment {
        room_id: predecessor_room_id.to_string(),
        checkpoint_event_id: checkpoint_event_id.to_string(),
        commitment: StateCommitment {
            state_lthash: checkpoint.lattice.digest(),
            state_lthash_profile: MSC4500_LTHASH16_BLAKE3_V1_PROFILE,
            state_digest: checkpoint.root.structural_hash,
            state_digest_key: key,
            state_digest_profile: MTHN_BLAKE3_V1_PROFILE,
        },
    })
}

/// Adds the successor's `(m.room.create, "")` entry to a removed `S_pre` root.
///
/// The caller must pass a root where `(m.room.create, "")` is absent, usually
/// the output of [`remove_excluded_state`] for the excluded create entry. This
/// keeps the lattice update equal to `S_pre ∪ {(create, "") -> id}`; an
/// unstripped root returns [`CommitmentError::CreateAlreadyPresent`] instead
/// of silently double-counting the old create seed.
///
/// # Errors
/// Returns [`CommitmentError::CreateAlreadyPresent`] when the root still has a
/// create entry, [`CommitmentError::ResolverFailed`] when the resolver fails,
/// or [`CommitmentError::InvalidTree`] for a malformed tree.
pub fn insert_successor_create<F, E>(
    pre: &RemovedState,
    create_event_id: &str,
    resolver: &mut F,
) -> Result<RemovedState, CommitmentError>
where
    F: NodeResolver<StateHamtKey, String, E>,
{
    let entry = StateEntry::new("m.room.create", "", create_event_id);
    let key = (
        EventType::from(entry.event_type),
        entry.state_key.to_string(),
    );
    let (root, old) = insert(
        &pre.root,
        &pre.structural_key,
        key,
        create_event_id.to_string(),
        resolver,
    )
    .map_err(|error| map_hamt_error(&error))?;
    if old.is_some() {
        return Err(CommitmentError::CreateAlreadyPresent);
    }
    let mut lattice = pre.lattice;
    lattice.add_seed(&state_seed(entry));

    Ok(RemovedState {
        root,
        lattice,
        structural_key: pre.structural_key.clone(),
    })
}

fn map_hamt_error<E>(error: &HamtMutateError<E>) -> CommitmentError {
    match error {
        HamtMutateError::Resolve(_) => CommitmentError::ResolverFailed,
        HamtMutateError::CorruptNode(reason) => CommitmentError::InvalidTree(reason),
        HamtMutateError::MaxDepthExceeded { .. } => {
            CommitmentError::InvalidTree("max depth exceeded")
        }
    }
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
    use crate::hamt::{build_hamt_root_handle, HamtNode, NodeRef};
    use alloc::{format, vec};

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

    fn state_key(entry: StateEntry<'_>) -> StateHamtKey {
        (
            EventType::from(entry.event_type),
            entry.state_key.to_string(),
        )
    }

    fn build_root(
        prefix: &[u8],
        entries: &[StateEntry<'_>],
    ) -> (Arc<HamtNode<StateHamtKey, String>>, LtHash) {
        let lattice = stream(entries).lattice;
        let (_, root) = build_hamt_root_handle(
            prefix,
            &lattice,
            entries
                .iter()
                .map(|entry| (state_key(*entry), entry.event_id.to_string())),
        );
        (root, lattice)
    }

    fn no_resolver(_: &StructuralHash) -> Result<Arc<HamtNode<StateHamtKey, String>>, ()> {
        panic!("freshly built roots must not need a resolver")
    }

    fn routing_slot(route: &StructuralHash, depth: usize) -> usize {
        let bit_offset = depth.saturating_mul(crate::hamt::HAMT_BRANCH_BITS);
        let byte_index = bit_offset / 8;
        let shift = bit_offset % 8;
        let low = u16::from(route[byte_index]);
        let high = route
            .get(byte_index.saturating_add(1))
            .copied()
            .map_or(0, u16::from);
        (usize::from((low | (high << 8)) >> shift)) & 0x1f
    }

    fn shared_root_slot_keys(prefix: &[u8]) -> (String, String) {
        let mut seen: Vec<Option<String>> = vec![None; 32];
        for index in 0..10_000 {
            let state_key = format!("@user{index}:example.org");
            let key = (EventType::from("m.room.member"), state_key.clone());
            let slot = routing_slot(&crate::hamt::key_path_hash(prefix, &key), 0);
            if let Some(previous) = seen[slot].replace(state_key) {
                return (previous, seen[slot].clone().expect("just inserted"));
            }
        }
        panic!("no shared root slot found");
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
    fn remove_excluded_state_matches_fresh_pre_state() {
        let prefix = b"!v12:example.org";
        let full = [CREATE, TOMBSTONE, UPGRADE, ALICE, BOB];
        let (root, lattice) = build_root(prefix, &full);
        let removed = remove_excluded_state(
            &root,
            prefix,
            lattice,
            &[CREATE, TOMBSTONE, UPGRADE],
            &mut no_resolver,
        )
        .expect("present entries remove cleanly");
        let (fresh_root, fresh_lattice) = build_root(prefix, &[ALICE, BOB]);

        assert_eq!(removed.root.structural_hash, fresh_root.structural_hash);
        assert_eq!(removed.lattice.digest(), fresh_lattice.digest());
    }

    #[test]
    fn remove_excluded_state_skips_absent_entries() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[ALICE, BOB]);
        let removed = remove_excluded_state(
            &root,
            prefix,
            lattice,
            &[CREATE, TOMBSTONE, UPGRADE],
            &mut no_resolver,
        )
        .expect("absent entries are a no-op");

        assert_eq!(removed.root.structural_hash, root.structural_hash);
        assert_eq!(removed.lattice.digest(), lattice.digest());
    }

    #[test]
    fn successor_create_root_matches_fresh_post_create_state() {
        let prefix = b"!v12:example.org";
        let new_create = StateEntry::new("m.room.create", "", "$create-new:example.org");
        let (pre_root, pre_lattice) = build_root(prefix, &[ALICE, BOB]);
        let pre = RemovedState {
            root: pre_root,
            lattice: pre_lattice,
            structural_key: prefix.to_vec(),
        };
        let post = insert_successor_create(&pre, new_create.event_id, &mut no_resolver)
            .expect("post-create insert must not need a resolver");
        let (fresh_root, fresh_lattice) = build_root(prefix, &[new_create, ALICE, BOB]);

        assert_eq!(post.root.structural_hash, fresh_root.structural_hash);
        assert_eq!(post.lattice.digest(), fresh_lattice.digest());
    }

    #[test]
    fn successor_create_rejects_an_unstripped_root() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[CREATE, ALICE]);
        let pre = RemovedState {
            root,
            lattice,
            structural_key: prefix.to_vec(),
        };
        let error = insert_successor_create(&pre, "$create-new:example.org", &mut no_resolver)
            .expect_err("an unstripped root still contains the create entry");
        assert_eq!(error, CommitmentError::CreateAlreadyPresent);
    }

    #[test]
    fn remove_excluded_state_resolves_nonresident_children() {
        let prefix = b"!v12:example.org";
        let (key_a, key_b) = shared_root_slot_keys(prefix);
        let entry_a = StateEntry::new("m.room.member", &key_a, "$a:example.org");
        let entry_b = StateEntry::new("m.room.member", &key_b, "$b:example.org");
        let (root, lattice) = build_root(prefix, &[entry_a, entry_b]);
        assert_eq!(root.nodemap.count_ones(), 1);

        let NodeRef::Resolved(child) = &root.children[0] else {
            panic!("shared root slot must create a resolved child");
        };
        let child = Arc::clone(child);
        let lazy_root = Arc::new(HamtNode {
            datamap: root.datamap,
            nodemap: root.nodemap,
            leaves: root.leaves.clone(),
            children: vec![NodeRef::Lazy(child.structural_hash)],
            structural_hash: root.structural_hash,
        });

        let mut failing =
            |_: &StructuralHash| -> Result<Arc<HamtNode<StateHamtKey, String>>, ()> { Err(()) };
        let error = remove_excluded_state(&lazy_root, prefix, lattice, &[entry_a], &mut failing)
            .expect_err("resolver failure must surface");
        assert_eq!(error, CommitmentError::ResolverFailed);

        let mut resolving =
            |_: &StructuralHash| -> Result<Arc<HamtNode<StateHamtKey, String>>, ()> {
                Ok(Arc::clone(&child))
            };
        let removed =
            remove_excluded_state(&lazy_root, prefix, lattice, &[entry_a], &mut resolving)
                .expect("resolver-backed removal");
        let (fresh_root, fresh_lattice) = build_root(prefix, &[entry_b]);

        assert_eq!(removed.root.structural_hash, fresh_root.structural_hash);
        assert_eq!(removed.lattice.digest(), fresh_lattice.digest());
    }

    #[test]
    fn remove_excluded_state_rejects_mismatched_event_id() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[CREATE, ALICE]);
        let error = remove_excluded_state(
            &root,
            prefix,
            lattice,
            &[StateEntry::new(
                "m.room.create",
                "",
                "$different:example.org",
            )],
            &mut no_resolver,
        )
        .expect_err("a present key with a different event id must abort");
        assert_eq!(error, CommitmentError::ExcludedEntryMismatch);
    }

    #[test]
    fn remove_excluded_state_rejects_duplicate_keys() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[CREATE, ALICE]);
        let error =
            remove_excluded_state(&root, prefix, lattice, &[CREATE, CREATE], &mut no_resolver)
                .expect_err("duplicate keys must not remove twice");
        assert_eq!(error, CommitmentError::DuplicateExcludedKey);
    }

    #[test]
    fn commitment_carries_explicit_digest_key() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[CREATE, TOMBSTONE, UPGRADE, ALICE, BOB]);
        let removed = remove_excluded_state(
            &root,
            prefix,
            lattice,
            &[CREATE, TOMBSTONE, UPGRADE],
            &mut no_resolver,
        )
        .expect("present entries remove cleanly");
        let (fresh_root, fresh_lattice) = build_root(prefix, &[ALICE, BOB]);
        let commitment = commitment_from_checkpoint(
            "!epoch1:example.org",
            "$checkpoint:example.org",
            &removed,
            StateDigestKey::Public("!v12:example.org".to_string()),
        )
        .expect("public keyed root must be publishable");

        assert_eq!(commitment.room_id, "!epoch1:example.org");
        assert_eq!(commitment.checkpoint_event_id, "$checkpoint:example.org");
        assert_eq!(commitment.commitment.state_digest_key, "!v12:example.org");
        assert_eq!(
            commitment.commitment.state_digest_profile,
            MTHN_BLAKE3_V1_PROFILE
        );
        assert_eq!(
            commitment.commitment.state_digest,
            fresh_root.structural_hash
        );
        assert_eq!(commitment.commitment.state_lthash, fresh_lattice.digest());
    }

    #[test]
    fn server_local_digest_key_cannot_be_published() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[ALICE]);
        let removed =
            remove_excluded_state(&root, prefix, lattice, &[], &mut no_resolver).expect("no-op");

        assert_eq!(
            commitment_from_checkpoint(
                "!epoch1:example.org",
                "$checkpoint:example.org",
                &removed,
                StateDigestKey::ServerLocal,
            ),
            Err(CommitmentError::ServerLocalDigestKey)
        );
    }

    #[test]
    fn digest_key_must_match_root_prefix() {
        let prefix = b"!v12:example.org";
        let (root, lattice) = build_root(prefix, &[ALICE]);
        let removed =
            remove_excluded_state(&root, prefix, lattice, &[], &mut no_resolver).expect("no-op");

        assert_eq!(
            commitment_from_checkpoint(
                "!epoch1:example.org",
                "$checkpoint:example.org",
                &removed,
                StateDigestKey::Public("!other:example.org".to_string()),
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
                MTHN_BLAKE3_V1_PROFILE,
            ),
            Ok(())
        );
        assert_eq!(
            validate_successor_digest_key(
                "!v12:example.org",
                None,
                "!chosen:example.org",
                MTHN_BLAKE3_V1_PROFILE,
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
                state_lthash_profile: MSC4500_LTHASH16_BLAKE3_V1_PROFILE,
                state_digest: [2; 32],
                state_digest_key: "!v12:example.org".to_string(),
                state_digest_profile: MTHN_BLAKE3_V1_PROFILE,
            },
        };

        assert_eq!(
            validate_successor_digest_key(
                "!epoch1:example.org",
                Some(&previous),
                "!v12:example.org",
                MTHN_BLAKE3_V1_PROFILE,
            ),
            Ok(())
        );
        assert_eq!(
            validate_successor_digest_key(
                "!epoch1:example.org",
                Some(&previous),
                "!chosen:example.org",
                MTHN_BLAKE3_V1_PROFILE,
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
                state_lthash_profile: MSC4500_LTHASH16_BLAKE3_V1_PROFILE,
                state_digest: [2; 32],
                state_digest_key: "!v12:example.org".to_string(),
                state_digest_profile: MTHN_BLAKE3_V1_PROFILE,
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
