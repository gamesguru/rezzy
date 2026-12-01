//! **Unstable:** standalone `MTHN\x01` state inclusion-proof verifier.
//!
//! Enable with `unstable-msc00dd`. This verifies one
//! `(event_type, state_key) -> event_id` lookup against a wire
//! `(state_digest, state_digest_key)` using only the node frames along the
//! routing path. It does not need the rest of the trie.

use alloc::string::{String, ToString};

use crate::basespec::event_types::EventType;
use crate::hamt::{
    key_path_hash, PersistedInternalNode, StructuralHash, HAMT_BRANCH_BITS, HAMT_MAX_DEPTH,
};
use crate::state::hamt_root::StateHamtKey;

/// Why a state inclusion proof was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProofError {
    /// The proof contains more nodes than the routing depth allows.
    TooManyNodes,
    /// The proof ended before reaching a leaf or an empty slot.
    Truncated,
    /// The proof continued after a terminal leaf or empty slot.
    TrailingNodes,
    /// The terminal node is not a valid collision bucket for its depth.
    InvalidTerminalShape,
    /// A node frame was malformed or failed structural-hash verification.
    Invalid(&'static str),
}

/// Verifies a single state lookup against a wire state commitment.
///
/// `proof_nodes` must start with the root node and follow the child hash at
/// each routing level. It returns `Some(event_id)` for inclusion and `None` for
/// a proven non-inclusion.
///
/// # Errors
/// Returns [`ProofError`] when the proof is malformed, truncated, too long, or
/// a node does not hash to the expected digest.
pub fn verify_state_proof(
    structural_key: &[u8],
    state_digest: StructuralHash,
    event_type: &str,
    state_key: &str,
    proof_nodes: &[&[u8]],
) -> Result<Option<String>, ProofError> {
    if proof_nodes.len() > HAMT_MAX_DEPTH {
        return Err(ProofError::TooManyNodes);
    }
    if proof_nodes.is_empty() {
        return Err(ProofError::Truncated);
    }

    let key: StateHamtKey = (EventType::from(event_type), state_key.to_string());
    let route = key_path_hash(structural_key, &key);
    let mut expected = state_digest;

    for (depth, bytes) in proof_nodes.iter().enumerate() {
        let persisted = PersistedInternalNode::<StateHamtKey, String>::decode_v1_unverified(bytes)
            .map_err(ProofError::Invalid)?;
        let node = persisted
            .into_hamt_node_verified(structural_key, expected)
            .map_err(ProofError::Invalid)?;

        // `mthn-blake3:v1` has no collision nodes. A single-leaf node below the
        // root must have been collapsed into its parent.
        if node.is_collision() || (depth > 0 && node.leaves.len() == 1 && node.children.is_empty())
        {
            return Err(ProofError::InvalidTerminalShape);
        }

        let slot = slot_at(&route, depth);
        if depth.saturating_add(1) == HAMT_MAX_DEPTH && (node.datamap | node.nodemap) & !0b11 != 0 {
            return Err(ProofError::InvalidTerminalShape);
        }
        let bit = 1_u32 << slot;

        if node.nodemap & bit != 0 {
            if depth.saturating_add(1) == HAMT_MAX_DEPTH {
                return Err(ProofError::InvalidTerminalShape);
            }
            let child_index = bitmap_index(node.nodemap, slot);
            expected = node.children[child_index].structural_hash();
            continue;
        }

        // Terminal path: an inlined leaf at `slot` or an empty slot.
        if depth.saturating_add(1) != proof_nodes.len() {
            return Err(ProofError::TrailingNodes);
        }

        if node.datamap & bit != 0 {
            let leaf_index = bitmap_index(node.datamap, slot);
            let (leaf_key, value) = &node.leaves[leaf_index];
            if leaf_key == &key {
                return Ok(Some(value.clone()));
            }
            // Defense in depth: a different inlined key must legitimately
            // route to this slot, not be stuffed into the wrong bitmap slot.
            let leaf_route = key_path_hash(structural_key, leaf_key);
            if slot_at(&leaf_route, depth) != slot {
                return Err(ProofError::Invalid("inlined leaf routed to wrong slot"));
            }
            return Ok(None);
        }

        return Ok(None);
    }

    Err(ProofError::Truncated)
}

fn bitmap_index(bitmap: u32, slot: usize) -> usize {
    (bitmap & ((1_u32 << slot).wrapping_sub(1))).count_ones() as usize
}

fn slot_at(route: &StructuralHash, depth: usize) -> usize {
    let bit_offset = depth.saturating_mul(HAMT_BRANCH_BITS);
    let byte_index = bit_offset / 8;
    let shift = bit_offset % 8;
    let low = u16::from(route[byte_index]);
    let high = route
        .get(byte_index.saturating_add(1))
        .copied()
        .map_or(0, u16::from);
    (usize::from((low | (high << 8)) >> shift)) & 0x1f
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hamt::{build_hamt_root_handle, HamtNode, NodeRef};
    use crate::incremental::LtHash;
    use alloc::vec;
    use alloc::vec::Vec;

    fn key(event_type: &str, state_key: &str) -> StateHamtKey {
        (EventType::from(event_type), state_key.to_string())
    }

    fn entries() -> Vec<(StateHamtKey, String)> {
        vec![
            (key("m.room.create", ""), "$create:example.org".to_string()),
            (
                key("m.room.member", "@alice:example.org"),
                "$alice:example.org".to_string(),
            ),
            (
                key("m.room.member", "@bob:example.org"),
                "$bob:example.org".to_string(),
            ),
            (key("m.room.topic", ""), "$topic:example.org".to_string()),
        ]
    }

    fn proof_nodes(
        root: &HamtNode<StateHamtKey, String>,
        structural_key: &[u8],
        query: &StateHamtKey,
    ) -> Vec<Vec<u8>> {
        let route = key_path_hash(structural_key, query);
        let mut nodes = Vec::new();
        let mut current = root;

        loop {
            nodes.push(PersistedInternalNode::from(current).encode_v1());
            let depth = nodes.len().saturating_sub(1);
            if depth == HAMT_MAX_DEPTH {
                break;
            }
            let slot = slot_at(&route, depth);
            let bit = 1_u32 << slot;
            if current.nodemap & bit == 0 {
                break;
            }
            let child_index = bitmap_index(current.nodemap, slot);
            let NodeRef::Resolved(child) = &current.children[child_index] else {
                panic!("freshly built proof path must be materialized");
            };
            current = child.as_ref();
        }

        nodes
    }

    #[test]
    fn verifies_inclusion_and_non_inclusion() {
        let structural_key = b"!room:example.org";
        let (_, root) = build_hamt_root_handle(structural_key, &LtHash::ZERO, entries());
        let digest = root.structural_hash;

        let alice = key("m.room.member", "@alice:example.org");
        let alice_proof = proof_nodes(root.as_ref(), structural_key, &alice);
        let alice_refs: Vec<&[u8]> = alice_proof.iter().map(Vec::as_slice).collect();
        assert_eq!(
            verify_state_proof(
                structural_key,
                digest,
                "m.room.member",
                "@alice:example.org",
                &alice_refs,
            ),
            Ok(Some("$alice:example.org".to_string()))
        );

        let carol = key("m.room.member", "@carol:example.org");
        let carol_proof = proof_nodes(root.as_ref(), structural_key, &carol);
        let carol_refs: Vec<&[u8]> = carol_proof.iter().map(Vec::as_slice).collect();
        assert_eq!(
            verify_state_proof(
                structural_key,
                digest,
                "m.room.member",
                "@carol:example.org",
                &carol_refs,
            ),
            Ok(None)
        );
    }

    #[test]
    fn rejects_a_wrong_state_digest() {
        let structural_key = b"!room:example.org";
        let (_, root) = build_hamt_root_handle(structural_key, &LtHash::ZERO, entries());
        let alice = key("m.room.member", "@alice:example.org");
        let proof = proof_nodes(root.as_ref(), structural_key, &alice);
        let proof_refs: Vec<&[u8]> = proof.iter().map(Vec::as_slice).collect();

        assert!(matches!(
            verify_state_proof(
                structural_key,
                [0; 32],
                "m.room.member",
                "@alice:example.org",
                &proof_refs,
            ),
            Err(ProofError::Invalid(_))
        ));
    }

    #[test]
    fn rejects_trailing_nodes_after_an_included_leaf() {
        let structural_key = b"!room:example.org";
        let (_, root) = build_hamt_root_handle(structural_key, &LtHash::ZERO, entries());
        let alice = key("m.room.member", "@alice:example.org");
        let mut proof = proof_nodes(root.as_ref(), structural_key, &alice);
        proof.push(vec![0_u8; 4]);
        let proof_refs: Vec<&[u8]> = proof.iter().map(Vec::as_slice).collect();

        assert_eq!(
            verify_state_proof(
                structural_key,
                root.structural_hash,
                "m.room.member",
                "@alice:example.org",
                &proof_refs,
            ),
            Err(ProofError::TrailingNodes)
        );
    }

    #[test]
    fn rejects_more_nodes_than_the_routing_depth() {
        let nodes = vec![&[][..]; HAMT_MAX_DEPTH.saturating_add(1)];

        assert_eq!(
            verify_state_proof(
                b"!room:example.org",
                [0; 32],
                "m.room.member",
                "@alice:example.org",
                &nodes,
            ),
            Err(ProofError::TooManyNodes)
        );
    }

    #[test]
    fn rejects_a_truncated_proof() {
        let structural_key = b"!room:example.org";
        let (_, root) = build_hamt_root_handle(structural_key, &LtHash::ZERO, entries());
        let alice = key("m.room.member", "@alice:example.org");
        let mut proof = proof_nodes(root.as_ref(), structural_key, &alice);
        proof.pop();
        let proof_refs: Vec<&[u8]> = proof.iter().map(Vec::as_slice).collect();

        assert_eq!(
            verify_state_proof(
                structural_key,
                root.structural_hash,
                "m.room.member",
                "@alice:example.org",
                &proof_refs,
            ),
            Err(ProofError::Truncated)
        );
    }
}
