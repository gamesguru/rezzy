//! Shared MSC4511C causal-set cases: proofs to verify, proofs to refuse, unions.
//!
//! `tools/msc4511-vectors/proof_cases.py` in the proposal writes the fixture.
//! `gomatrixcrypto` runs the same file.

use crate::test_conformance::{hex, text, unhex, unhex64};
use rezzy::unstable::msc4511::merkle::causal::{
    verify_multiproof_for_keys, verify_multiproof_for_keys_v1, verify_multiproof_queries_v1,
    verify_multiproof_v1, verify_proof_v1, CausalMultiproof, CausalProof, CausalQueryKind,
    CausalSet, CausalSetError, MultiproofNode, MultiproofQuery,
};
use rezzy::unstable::msc4511::merkle::Hash;
use rezzy::JsonValue as Value;

fn fixture() -> Value {
    let data = Value::parse(include_str!("../vectors/msc4511-c-proofs-v1.json")).unwrap();
    assert_eq!(text(&data, "format"), "msc4511-c-proofs-v1");
    data
}

fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    let list = value.get(field).and_then(Value::as_array).expect(field);
    assert!(!list.is_empty() || field == "leaves" || field == "parts");
    list
}

fn hash(value: &Value, field: &str) -> Hash {
    unhex64(text(value, field))
}

fn number(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_u64).expect(field)
}

fn set_of(leaves: &[Value]) -> CausalSet {
    leaves.iter().fold(CausalSet::empty_v1(), |set, leaf| {
        set.insert_with_depth(hash(leaf, "key"), number(leaf, "depth"))
            .unwrap()
    })
}

fn queries(case: &Value) -> Vec<MultiproofQuery> {
    list(case, "queries")
        .iter()
        .map(|query| MultiproofQuery {
            key: hash(query, "key"),
            kind: if query.get("present").and_then(Value::as_bool).unwrap() {
                CausalQueryKind::Inclusion
            } else {
                CausalQueryKind::NonInclusion
            },
        })
        .collect()
}

/// What a verifier that asked for these queries says of a proof.
fn outcome(proof: &[u8], queries: &[MultiproofQuery], root: Hash, count: u64) -> String {
    CausalMultiproof::decode_v1(proof)
        .and_then(|proof| verify_multiproof_queries_v1(&proof, queries, root, count))
        .map_or_else(|error| format!("{error:?}"), |ok| ok.to_string())
}

fn has_leaf(node: &MultiproofNode) -> bool {
    match node {
        MultiproofNode::Leaf { .. } => true,
        MultiproofNode::InternalBranch { left, right, .. } => has_leaf(left) || has_leaf(right),
        _ => false,
    }
}

#[test]
fn shared_valid_proofs() {
    let data = fixture();
    for case in list(&data, "valid") {
        let name = text(case, "name");
        let stored = data
            .get("sets")
            .and_then(|sets| sets.get(text(case, "set")))
            .unwrap();
        let set = set_of(list(stored, "leaves"));
        let (root, count) = (set.root(), set.count());
        assert_eq!(hex(&root), text(stored, "root"), "{name}");
        assert_eq!(count, number(stored, "count"), "{name}");

        let (raw, queries) = (unhex(text(case, "proof")), queries(case));
        let keys: Vec<Hash> = queries.iter().map(|query| query.key).collect();
        assert_eq!(outcome(&raw, &queries, root, count), "true", "{name}");
        let proof = CausalMultiproof::decode_v1(&raw).unwrap();
        assert_eq!(
            verify_multiproof_for_keys_v1(&proof, &keys, root, count),
            Ok(true),
            "{name}"
        );
        assert_eq!(proof.encode_v1().unwrap(), raw, "{name}");
        for built in [set.multiproof(&queries), set.multiproof_for_keys(&keys)] {
            assert_eq!(built.unwrap().encode_v1().unwrap(), raw, "{name}");
        }

        // Leaves are what tells the layouts apart. Without one, the bytes and
        // the hashes above them are the same in both.
        if has_leaf(&proof.root) {
            let old = CausalMultiproof::decode(&raw)
                .and_then(|old| verify_multiproof_for_keys(&old, &keys, root, count));
            assert_ne!(old, Ok(true), "{name}");
        }

        if let [MultiproofQuery { key, kind }] = queries[..] {
            let built = set.prove(&key).encode_v1(&key, kind).unwrap();
            assert_eq!(built, raw, "{name}");
            let single = CausalProof::decode_v1(&raw, &key, kind).unwrap();
            assert_eq!(
                verify_proof_v1(&key, kind, &single, root, count),
                Ok(true),
                "{name}"
            );
        }
    }
}

#[test]
fn shared_refused_proofs() {
    let data = fixture();
    for case in list(&data, "refused") {
        let name = text(case, "name");
        let (raw, queries) = (unhex(text(case, "proof")), queries(case));
        let (root, count) = (hash(case, "root"), number(case, "count"));
        assert_eq!(
            outcome(&raw, &queries, root, count),
            text(case, "outcome"),
            "{name}"
        );
        if let Ok(proof) = CausalMultiproof::decode_v1(&raw) {
            if text(case, "outcome") == "false" {
                assert_eq!(
                    verify_multiproof_v1(&proof, root, count),
                    Ok(false),
                    "{name}"
                );
            }
        }
        if let [MultiproofQuery { key, kind }] = queries[..] {
            if let Ok(single) = CausalProof::decode_v1(&raw, &key, kind) {
                assert_ne!(
                    verify_proof_v1(&key, kind, &single, root, count),
                    Ok(true),
                    "{name}"
                );
            }
        }
    }
}

#[test]
fn shared_unions() {
    let data = fixture();
    for case in list(&data, "unions") {
        let name = text(case, "name");
        let mut parts: Vec<CausalSet> = list(case, "parts")
            .iter()
            .map(|part| set_of(part.as_array().unwrap()))
            .collect();
        for _ in 0..2 {
            parts.reverse();
            let pairwise = parts
                .iter()
                .try_fold(CausalSet::empty_v1(), |all, part| all.union_v1(part));
            for union in [CausalSet::union_all_v1(&parts), pairwise] {
                if let Some(error) = case.get("error").and_then(Value::as_str) {
                    assert_eq!(error, "ConflictingDepth");
                    assert_eq!(
                        union.err(),
                        Some(CausalSetError::ConflictingDepth),
                        "{name}"
                    );
                } else {
                    let union = union.unwrap();
                    assert_eq!(hex(&union.root()), text(case, "root"), "{name}");
                    assert_eq!(union.count(), number(case, "count"), "{name}");
                }
            }
        }
    }
}
