//! Shared MSC4511C conformance vectors generated from the proposal's Appendix A.
#![allow(clippy::arithmetic_side_effects)] // small numbers in test helpers

use rezzy::unstable::msc4511::merkle::{self, causal};
use rezzy::{json, JsonValue as Value};
use std::fmt::Write as _;

fn fixture() -> Value {
    let path = format!(
        "{}/tests/vectors/msc4511-c-conformance-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(path).expect("read shared conformance fixture");
    Value::parse(&text).expect("parse shared conformance fixture")
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        write!(out, "{byte:02x}").expect("write hex");
    }
    out
}

pub(crate) fn unhex64(text: &str) -> merkle::Hash {
    assert_eq!(text.len(), 64, "hash hex length");
    let mut out = [0_u8; 32];
    for (byte, pair) in out.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        let pair = std::str::from_utf8(pair).expect("hex chunk");
        *byte = u8::from_str_radix(pair, 16).expect("hex byte");
    }
    out
}

pub(crate) fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string field {field}"))
}

fn header_from_event(event: &Value) -> merkle::Header {
    let sender = text(event, "sender");
    let (localpart, domain) = sender
        .strip_prefix('@')
        .and_then(|rest| rest.split_once(':'))
        .expect("sender is a Matrix ID");
    merkle::Header {
        room_id: event
            .get("room_id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        sender_localpart: localpart.to_owned(),
        sender_domain: domain.to_owned(),
        event_type: text(event, "type").to_owned(),
        state_key: event
            .get("state_key")
            .and_then(Value::as_str)
            .map(str::to_owned),
        redacts: None,
        origin_server_ts: event
            .get("origin_server_ts")
            .and_then(Value::as_i64)
            .expect("origin_server_ts"),
    }
}

#[test]
fn content_partition_vectors() {
    let data = fixture();
    let cases = data
        .get("content_partition")
        .and_then(Value::as_object)
        .expect("content_partition");
    assert_eq!(cases.len(), 7);
    let mut hashes = std::collections::HashSet::new();
    for (name, case) in cases {
        let content = case.get("content").expect("content");
        let (redacted, redactable) = rezzy::split_redaction_content(content, "m.room.member", "12");
        assert_eq!(
            &redacted,
            case.get("redacted_content").unwrap(),
            "{name} redacted"
        );
        assert_eq!(
            &redactable,
            case.get("redactable_content").unwrap(),
            "{name} redactable"
        );
        let redacted_hash = merkle::redacted_content_hash(&redacted).unwrap();
        let redactable_hash = merkle::redactable_content_hash(&redactable).unwrap();
        let combined = merkle::content_hash(redacted_hash, redactable_hash).0;
        assert_eq!(hex(&combined), text(case, "content_hash_hex"), "{name}");
        hashes.insert(combined);
    }
    assert_eq!(hashes.len(), 7);
}

#[test]
fn redacted_event_vectors() {
    let data = fixture();
    let re = data.get("redacted_event").expect("redacted_event");
    let event = re.get("event").expect("event");
    let before = re.get("before").expect("before");
    let after = re.get("after").expect("after");
    assert_eq!(text(before, "event_id"), text(re, "expected_event_id"));
    assert_eq!(text(re, "redacted_event_id"), text(re, "expected_event_id"));
    assert_ne!(text(re, "altered_event_id"), text(re, "expected_event_id"));

    let header = header_from_event(event);
    let header_root = merkle::header_root(&header).unwrap().0;
    assert_eq!(hex(&header_root), text(before, "event_header_root"));
    let (redacted, redactable) =
        rezzy::split_redaction_content(event.get("content").unwrap(), "m.room.member", "12");
    assert_eq!(&redacted, re.get("redacted_content").unwrap());
    assert_eq!(
        &redactable,
        re.get("redactable_content_before_redaction").unwrap()
    );
    let redacted_hash = merkle::redacted_content_hash(&redacted).unwrap();
    let redactable_hash = merkle::redactable_content_hash(&redactable).unwrap();
    let content_hash = merkle::content_hash(redacted_hash, redactable_hash);
    assert_eq!(hex(&content_hash.0), text(before, "content_hash"));

    let causal_set = merkle::parse_causal_set_commitment(event.get("causal_set").unwrap()).unwrap();
    assert_eq!(
        hex(&merkle::causal_hash(causal_set)),
        text(before, "causal")
    );
    let prev = merkle::component_hash("prev_events", event.get("prev_events").unwrap()).unwrap();
    let auth = merkle::component_hash("auth_events", event.get("auth_events").unwrap()).unwrap();
    let other = merkle::component_hash(
        "other_signed_fields",
        re.get("other_signed_fields").unwrap(),
    )
    .unwrap();
    assert_eq!(hex(&other), text(before, "other_signed_fields_hash"));
    let root = merkle::event_root_v1(&merkle::EventRootV1Parts {
        depth: 7,
        prev_events_hash: merkle::PrevEventsHash(prev),
        auth_events_hash: merkle::AuthEventsHash(auth),
        causal_set,
        event_header_root: merkle::EventHeaderRoot(header_root),
        content_hash,
        other_signed_fields_hash: merkle::OtherSignedFieldsHash(other),
    });
    assert_eq!(hex(&root), text(before, "event_root"));
    assert_eq!(merkle::event_id(root), text(re, "expected_event_id"));
    assert_eq!(text(after, "event_root"), text(before, "event_root"));
}

#[test]
fn create_event_vectors() {
    let data = fixture();
    let ce = data.get("create_event").expect("create_event");
    let create_event = ce.get("event").expect("create event");
    let create_header = header_from_event(create_event);
    let create_header_root = merkle::root(&[
        merkle::Field::new("origin_server_ts", json!(create_header.origin_server_ts)),
        merkle::Field::new("redacts", Value::Null),
        merkle::Field::new("room_id", Value::Null),
        merkle::Field::new("sender_domain", json!(create_header.sender_domain)),
        merkle::Field::new("sender_localpart", json!(create_header.sender_localpart)),
        merkle::Field::new("state_key", json!(create_header.state_key.unwrap())),
        merkle::Field::new("type", json!(create_header.event_type)),
    ])
    .unwrap();
    assert_eq!(hex(&create_header_root), text(ce, "event_header_root_hex"));
    let create_causal =
        merkle::parse_causal_set_commitment(create_event.get("causal_set").unwrap()).unwrap();
    let create_content = create_event.get("content").unwrap();
    let (create_redacted, create_redactable) =
        rezzy::split_redaction_content(create_content, "m.room.create", "12");
    let create_content_hash = merkle::content_hash(
        merkle::redacted_content_hash(&create_redacted).unwrap(),
        merkle::redactable_content_hash(&create_redactable).unwrap(),
    );
    let create_root = merkle::event_root_v1(&merkle::EventRootV1Parts {
        depth: 1,
        prev_events_hash: merkle::PrevEventsHash(
            merkle::component_hash("prev_events", create_event.get("prev_events").unwrap())
                .unwrap(),
        ),
        auth_events_hash: merkle::AuthEventsHash(
            merkle::component_hash("auth_events", create_event.get("auth_events").unwrap())
                .unwrap(),
        ),
        causal_set: create_causal,
        event_header_root: merkle::EventHeaderRoot(create_header_root),
        content_hash: create_content_hash,
        other_signed_fields_hash: merkle::OtherSignedFieldsHash(
            merkle::component_hash("other_signed_fields", &json!({})).unwrap(),
        ),
    });
    assert_eq!(hex(&create_root), text(ce, "event_root_hex"));
    assert_eq!(merkle::event_id(create_root), text(ce, "event_id"));
    assert_eq!(
        merkle::create_room_id_from_event_root(create_root),
        text(ce, "room_id")
    );
    assert_eq!(
        merkle::event_root_from_create_room_id(text(ce, "room_id")).unwrap(),
        create_root
    );
    assert_eq!(
        merkle::create_event_id_from_room_id(text(ce, "room_id")).unwrap(),
        text(ce, "event_id")
    );
    assert_eq!(
        merkle::room_id_from_create_event_id(text(ce, "event_id")).unwrap(),
        text(ce, "room_id")
    );
}

#[test]
fn create_bundle_verification_uses_the_canonical_v1_layout() {
    let data = fixture();
    let ce = data.get("create_event").expect("create_event");
    let event = ce.get("event").expect("event");
    let header = header_from_event(event);
    let fields = [
        merkle::Field::new("origin_server_ts", json!(header.origin_server_ts)),
        merkle::Field::new("redacts", Value::Null),
        merkle::Field::new("room_id", Value::Null),
        merkle::Field::new("sender_domain", json!(header.sender_domain)),
        merkle::Field::new("sender_localpart", json!(header.sender_localpart)),
        merkle::Field::new("state_key", json!(header.state_key.unwrap())),
        merkle::Field::new("type", json!(header.event_type)),
    ];
    let (room_id, header_root) = merkle::leaf_path(&fields, "room_id").unwrap();
    let (event_type, _) = merkle::leaf_path(&fields, "type").unwrap();
    let (state_key, _) = merkle::leaf_path(&fields, "state_key").unwrap();
    let auth_events_hash =
        merkle::component_hash("auth_events", event.get("auth_events").unwrap()).unwrap();
    let content = event.get("content").unwrap();
    let (redacted, redactable) = rezzy::split_redaction_content(content, "m.room.create", "12");
    let content_hash = merkle::content_hash(
        merkle::redacted_content_hash(&redacted).unwrap(),
        merkle::redactable_content_hash(&redactable).unwrap(),
    );
    let other_signed_fields_hash =
        merkle::component_hash("other_signed_fields", &json!({})).unwrap();
    let body_root = merkle::body_root(
        auth_events_hash,
        header_root,
        content_hash.0,
        other_signed_fields_hash,
    );
    let causal_set = merkle::parse_causal_set_commitment(event.get("causal_set").unwrap()).unwrap();
    let bundle = merkle::StructuralBundleV1 {
        depth: 1,
        prev_events: Vec::new(),
        causal_set,
        body_root,
        create_header_proof: Some(merkle::CreateHeaderProofV1 {
            room_id,
            event_type,
            state_key,
            auth_events_hash,
            event_header_root: header_root,
            content_hash: content_hash.0,
            other_signed_fields_hash,
        }),
    };
    let expected_root = merkle::event_root_from_body_root_v1(&merkle::EventRootV1FromBodyParts {
        depth: 1,
        prev_events_hash: merkle::PrevEventsHash(
            merkle::event_id_list_hash("prev_events", &[]).unwrap(),
        ),
        causal_set,
        body_root,
    });
    assert_eq!(hex(&expected_root), text(ce, "event_root_hex"));
    assert!(merkle::verify_structural_bundle_v1(&bundle, expected_root).unwrap());

    let mut tampered = bundle;
    tampered
        .create_header_proof
        .as_mut()
        .unwrap()
        .room_id
        .clear();
    assert!(!merkle::verify_structural_bundle_v1(&tampered, expected_root).unwrap());
}

#[test]
fn causal_trie_v1_vectors() {
    let data = fixture();
    let ct = data.get("causal_trie").expect("causal_trie");
    let keys = ct.get("keys").unwrap();
    let depths = ct.get("depths").unwrap();
    let key = |name: &str| unhex64(text(keys, name));
    let depth = |name: &str| depths.get(name).and_then(Value::as_u64).unwrap();

    let empty = causal::CausalSet::empty_v1();
    assert_eq!(hex(&empty.root()), text(ct, "empty_root_hex"));
    assert_eq!(empty.count(), 0);
    let single = empty.insert_with_depth(key("a"), depth("a")).unwrap();
    assert_eq!(hex(&single.root()), text(ct, "single_predecessor_root_hex"));
    assert_eq!(single.count(), 1);
    let merged = empty
        .insert_with_depth(key("a"), depth("a"))
        .unwrap()
        .insert_with_depth(key("b"), depth("b"))
        .unwrap()
        .insert_with_depth(key("c"), depth("c"))
        .unwrap();
    assert_eq!(hex(&merged.root()), text(ct, "merge_union_root_hex"));
    assert_eq!(merged.count(), 3);
    let branch_left = empty
        .insert_with_depth(key("a"), depth("a"))
        .unwrap()
        .insert_with_depth(key("b"), depth("b"))
        .unwrap();
    let branch_right = empty
        .insert_with_depth(key("a"), depth("a"))
        .unwrap()
        .insert_with_depth(key("c"), depth("c"))
        .unwrap();
    // The two branches share key A; union must deduplicate it.
    let branch_union = branch_left.union_v1(&branch_right).unwrap();
    assert_eq!(branch_union.root(), merged.root());
    assert_eq!(branch_union.count(), merged.count());

    let inclusion = merged.prove(&key("b"));
    assert!(matches!(
        inclusion.terminal,
        causal::ProofTerminal::Leaf { depth: d, .. } if d == depth("b")
    ));
    assert!(causal::verify_causal_inclusion_v1(
        &key("b"),
        &inclusion,
        merged.root(),
        merged.count()
    )
    .unwrap());
    let foreign = merged.prove(&key("d"));
    assert!(matches!(
        foreign.terminal,
        causal::ProofTerminal::ForeignLeaf { depth: d, .. } if d == depth("c")
    ));
    assert!(causal::verify_causal_non_inclusion_v1(
        &key("d"),
        &foreign,
        merged.root(),
        merged.count()
    )
    .unwrap());
    let (inserted_root, inserted_count) =
        causal::apply_insert_v1(&key("d"), 5, &foreign, merged.root(), merged.count()).unwrap();
    let direct = merged.insert_with_depth(key("d"), 5).unwrap();
    assert_eq!(inserted_root, direct.root());
    assert_eq!(inserted_count, direct.count());
    let diverged = merged.prove(&key("diverged"));
    assert!(matches!(
        diverged.terminal,
        causal::ProofTerminal::DivergedBranch { .. }
    ));
    assert!(causal::verify_causal_non_inclusion_v1(
        &key("diverged"),
        &diverged,
        merged.root(),
        merged.count()
    )
    .unwrap());
}

pub(crate) fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len().is_multiple_of(2), "odd hex length");
    text.as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| {
            let pair = std::str::from_utf8(pair).expect("hex chunk");
            u8::from_str_radix(pair, 16).expect("hex byte")
        })
        .collect()
}

#[test]
fn causal_multiproof_v1_vectors() {
    let data = fixture();
    let cases = data
        .get("causal_multiproof_v1")
        .and_then(Value::as_object)
        .expect("causal_multiproof_v1");
    assert_eq!(cases.len(), 2);
    for (name, case) in cases {
        let raw = unhex(text(case, "proof_hex"));
        let proof = causal::CausalMultiproof::decode_v1(&raw).unwrap_or_else(|err| {
            panic!("{name}: decode_v1: {err}");
        });
        assert_eq!(
            proof.encode_v1().unwrap(),
            raw,
            "{name}: re-encoding differs"
        );
        let root = unhex64(text(case, "root_hex"));
        let count = case.get("count").and_then(Value::as_u64).unwrap();
        let queries: Vec<causal::MultiproofQuery> = case
            .get("queries")
            .and_then(Value::as_array)
            .expect("queries")
            .iter()
            .map(|query| causal::MultiproofQuery {
                key: unhex64(text(query, "key_hex")),
                kind: if text(query, "kind") == "inclusion" {
                    causal::CausalQueryKind::Inclusion
                } else {
                    causal::CausalQueryKind::NonInclusion
                },
            })
            .collect();
        assert!(
            causal::verify_multiproof_queries_v1(&proof, &queries, root, count).unwrap(),
            "{name}"
        );
        assert!(
            causal::verify_multiproof_v1(&proof, root, count).unwrap(),
            "{name}"
        );
        if queries.len() == 1 {
            let single = causal::CausalProof::decode_v1(&raw, &queries[0].key, queries[0].kind)
                .unwrap_or_else(|err| panic!("{name}: decode single: {err}"));
            assert!(causal::verify_proof_v1(
                &queries[0].key,
                queries[0].kind,
                &single,
                root,
                count
            )
            .unwrap());
            if name == "single_leaf" {
                assert!(
                    causal::CausalMultiproof::decode(&raw).is_err(),
                    "legacy decoder must not accept the v1 leaf depth trailing bytes"
                );
            }
        }
    }
}

fn cross_fixture() -> Value {
    let path = format!(
        "{}/tests/vectors/msc4511-c-cross-proofs-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(path).expect("read cross-proof fixture");
    Value::parse(&text).expect("parse cross-proof fixture")
}

fn query_kind(kind: &str) -> causal::CausalQueryKind {
    if kind == "inclusion" {
        causal::CausalQueryKind::Inclusion
    } else {
        causal::CausalQueryKind::NonInclusion
    }
}

#[test]
fn cross_implementation_proofs_in_rust() {
    let data = cross_fixture();
    assert_eq!(text(&data, "format"), "msc4511-c-cross-proofs-v1");
    let set_value = data.get("set").expect("set");
    let mut set = causal::CausalSet::empty_v1();
    for key in set_value
        .get("keys")
        .and_then(Value::as_array)
        .expect("keys")
    {
        set = set
            .insert_with_depth(
                unhex64(text(key, "key_hex")),
                key.get("depth").and_then(Value::as_u64).unwrap(),
            )
            .unwrap();
    }
    assert_eq!(hex(&set.root()), text(set_value, "root_hex"));
    assert_eq!(
        set.count(),
        set_value.get("count").and_then(Value::as_u64).unwrap()
    );

    for field in ["go_single_inclusion", "go_single_non_inclusion"] {
        let case = data.get(field).expect(field);
        let raw = unhex(text(case, "proof_hex"));
        let key = unhex64(text(case, "key_hex"));
        let kind = query_kind(text(case, "kind"));
        let proof = causal::CausalProof::decode_v1(&raw, &key, kind)
            .unwrap_or_else(|err| panic!("{field}: decode Go proof: {err}"));
        assert!(
            causal::verify_proof_v1(&key, kind, &proof, set.root(), set.count()).unwrap(),
            "{field}: Rust did not verify Go proof"
        );
        assert_eq!(proof.encode_v1(&key, kind).unwrap(), raw, "{field}");
        // Our single-key encoder must agree byte for byte with Go's.
        let local = set.prove(&key);
        assert_eq!(
            local.encode_v1(&key, kind).unwrap(),
            raw,
            "{field}: encoder mismatch"
        );
    }

    let multi = data.get("rust_multiproof").expect("rust_multiproof");
    let raw = unhex(text(multi, "proof_hex"));
    let proof = causal::CausalMultiproof::decode_v1(&raw).unwrap();
    let queries: Vec<causal::MultiproofQuery> = multi
        .get("queries")
        .and_then(Value::as_array)
        .expect("queries")
        .iter()
        .map(|query| causal::MultiproofQuery {
            key: unhex64(text(query, "key_hex")),
            kind: query_kind(text(query, "kind")),
        })
        .collect();
    assert!(
        causal::verify_multiproof_queries_v1(&proof, &queries, set.root(), set.count()).unwrap()
    );
    assert_eq!(proof.encode_v1().unwrap(), raw);
    let regenerated = set.multiproof(&queries).unwrap().encode_v1().unwrap();
    assert_eq!(regenerated, raw, "Rust multiproof encoder changed");
}

#[test]
fn legacy_event_and_causal_roots_stay_unchanged() {
    let prev = merkle::component_hash("prev_events", &json!(["$a:example.org"])).unwrap();
    let auth = merkle::component_hash("auth_events", &json!(["$auth:example.org"])).unwrap();
    let state_preds =
        merkle::component_hash("prev_state_events", &json!(["$s:example.org"])).unwrap();
    let header = merkle::header_root(&merkle::Header {
        room_id: "!room:example.org".into(),
        sender_localpart: "alice".into(),
        sender_domain: "example.org".into(),
        event_type: "m.room.message".into(),
        state_key: None,
        redacts: None,
        origin_server_ts: 123_456_789,
    })
    .unwrap();
    let content =
        merkle::component_hash("content", &json!({"body": "hello", "msgtype": "m.text"})).unwrap();
    let other =
        merkle::component_hash("other_signed_fields", &json!({"origin": "example.org"})).unwrap();
    let legacy = merkle::event_root(&merkle::EventRootParts {
        depth: 42,
        depth_state: 7,
        prev_events_hash: merkle::PrevEventsHash(prev),
        auth_events_hash: merkle::AuthEventsHash(auth),
        state_predecessors_hash: merkle::StatePredecessorsHash(state_preds),
        causal_set: merkle::CausalSetCommitment {
            root: [0x11; 32],
            count: 3,
        },
        event_header_root: header,
        content_hash: merkle::ContentHash(content),
        other_signed_fields_hash: merkle::OtherSignedFieldsHash(other),
    });
    assert_eq!(
        hex(&legacy),
        "bc54c8829b0d124e3435c1bb441d827eb758c9dc0db655d1ea3ed0c07f93868d"
    );
    assert_eq!(
        merkle::event_id(legacy),
        "$vFTIgpsNEk40NcG7RB2CfrdYydwNtlXR6j7QwH-Tho0"
    );
    let v1 = merkle::event_root_v1(&merkle::EventRootV1Parts {
        depth: 42,
        prev_events_hash: merkle::PrevEventsHash(prev),
        auth_events_hash: merkle::AuthEventsHash(auth),
        causal_set: merkle::CausalSetCommitment {
            root: [0x11; 32],
            count: 3,
        },
        event_header_root: header,
        content_hash: merkle::ContentHash(content),
        other_signed_fields_hash: merkle::OtherSignedFieldsHash(other),
    });
    assert_ne!(legacy, v1);

    let key = [0xa1_u8; 32];
    let legacy_causal = causal::CausalSet::empty().insert(key);
    assert_eq!(
        hex(&legacy_causal.root()),
        "f155bfe86734a13a44bb2673572433ffa4fecf61dd674d043dc61538e75e443c"
    );
    let v1_causal = causal::CausalSet::empty_v1()
        .insert_with_depth(key, 2)
        .unwrap();
    assert_ne!(legacy_causal.root(), v1_causal.root());
}

#[test]
fn causal_set_encoding_vectors() {
    let data = fixture();
    let enc = data
        .get("causal_set_encoding")
        .expect("causal_set_encoding");
    for (name, case) in enc
        .get("accept")
        .and_then(Value::as_object)
        .expect("accept")
    {
        let commitment = merkle::parse_causal_set_commitment(case.get("value").unwrap())
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(
            hex(&merkle::causal_hash(commitment)),
            text(case, "causal_hex"),
            "{name}"
        );
    }
    for (name, case) in enc
        .get("reject")
        .and_then(Value::as_object)
        .expect("reject")
    {
        assert!(
            merkle::parse_causal_set_commitment(case.get("value").unwrap()).is_err(),
            "{name}"
        );
    }
}
