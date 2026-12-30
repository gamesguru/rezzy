//! Whole MSC4511C events, from the fixture that `gomatrixcrypto` also reads.
#![allow(clippy::arithmetic_side_effects)] // small numbers in test helpers

use rezzy::unstable::msc4511::event::{self, EventError};
use rezzy::unstable::msc4511::merkle::{self, causal::CausalSet, Hash, ProofStep, Side};
use rezzy::JsonValue as Value;
use std::fmt::Write as _;

const EVENT_SIZE_LIMIT: usize = 65_536;

fn fixture() -> Value {
    let path = format!(
        "{}/tests/vectors/msc4511-c-events-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let data = Value::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    assert_eq!(text(&data, "format"), "msc4511-c-events-v1");
    data
}

fn text<'a>(value: &'a Value, field: &str) -> &'a str {
    value
        .get(field)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("missing string field {field}"))
}

fn canonical(value: &Value) -> String {
    String::from_utf8(merkle::canonical_json(value).unwrap()).unwrap()
}

fn hex(hash: &Hash) -> String {
    hash.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}

fn case(data: &Value, name: &str) -> Value {
    let case = data.get("accept").and_then(|all| all.get(name)).unwrap();
    event::parse(text(case, "event").as_bytes()).unwrap()
}

/// Decodes unpadded base64url without the code under test.
fn hash(encoded: &str) -> Hash {
    let mut bits = 0_u32;
    let mut have = 0_u32;
    let mut out = Vec::new();
    for byte in encoded.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte.checked_sub(b'A').expect("ASCII uppercase letter"),
            b'a'..=b'z' => byte
                .checked_sub(b'a')
                .and_then(|value| value.checked_add(26))
                .expect("ASCII lowercase letter"),
            b'0'..=b'9' => byte
                .checked_sub(b'0')
                .and_then(|value| value.checked_add(52))
                .expect("ASCII digit"),
            b'-' => 62,
            b'_' => 63,
            _ => panic!("not base64url: {encoded}"),
        };
        bits = bits << 6 | u32::from(value);
        have = have.checked_add(6).expect("base64 length");
        if have >= 8 {
            have = have.checked_sub(8).expect("base64 length");
            out.push(u8::try_from(bits >> have & 0xff).expect("base64 byte"));
        }
    }
    out.try_into().unwrap()
}

fn path(steps: &Value) -> Vec<ProofStep> {
    let Value::Array(steps) = steps else {
        panic!("path is not a list")
    };
    steps
        .iter()
        .map(|step| ProofStep {
            side: match text(step, "side") {
                "left" => Side::Left,
                "right" => Side::Right,
                side => panic!("unknown side {side}"),
            },
            hash: hash(text(step, "hash")),
        })
        .collect()
}

#[test]
fn accepts_and_commits() {
    let data = fixture();
    let version = text(&data, "room_version");
    let cases = data.get("accept").and_then(Value::as_object).unwrap();
    assert!(cases.len() > 20);
    for (name, case) in cases {
        let decoded = event::parse(text(case, "event").as_bytes()).unwrap();
        let got = event::commit(&decoded).unwrap_or_else(|err| panic!("{name}: {err}"));
        let want = case.get("hashes").unwrap();
        for (field, value) in [
            ("event_header_root", got.event_header_root),
            ("prev_events_hash", got.prev_events_hash),
            ("auth_events_hash", got.auth_events_hash),
            ("other_signed_fields_hash", got.other_signed_fields_hash),
            ("redacted_content_hash", got.redacted_content_hash),
            ("redactable_content_hash", got.redactable_content_hash),
            ("content_hash", got.content_hash),
            ("body_root", got.body_root),
            ("prev_dag", got.prev_dag),
            ("causal", got.causal),
            ("struct_root", got.struct_root),
            ("event_root", got.event_root),
        ] {
            assert_eq!(hex(&value), text(want, field), "{name} {field}");
        }
        let id = text(case, "event_id");
        assert_eq!(got.event_id(), id, "{name}");
        let envelope = String::from_utf8(got.signed_envelope(version).unwrap()).unwrap();
        assert_eq!(envelope, text(case, "envelope"), "{name}");

        let redacted = event::redact(&decoded).unwrap();
        assert_eq!(canonical(&redacted), text(case, "redacted"), "{name}");
        // Another server derives the ID from the redacted form alone.
        let received = event::parse(text(case, "redacted").as_bytes()).unwrap();
        assert_eq!(event::commit(&received).unwrap().event_id(), id, "{name}");
        assert_eq!(event::redact(&received).unwrap(), redacted, "{name}");
    }
}

#[test]
fn refuses_malformed_events() {
    let data = fixture();
    let cases = data.get("refuse").and_then(Value::as_object).unwrap();
    assert!(cases.len() > 90);
    for (name, raw) in cases {
        let decoded = event::parse(raw.as_str().unwrap().as_bytes());
        let result = decoded.and_then(|event| {
            let redacted = event::redact(&event);
            assert!(matches!(redacted, Err(EventError::Invalid(_))), "{name}");
            event::commit(&event)
        });
        assert!(
            matches!(result, Err(EventError::Invalid(_))),
            "{name}: {result:?}"
        );
    }
    // Invalid UTF-8 cannot be written in the JSON fixture.
    let member = canonical(&case(&data, "member"));
    let at = member.find("Bob").unwrap();
    let mut raw = member.into_bytes();
    raw[at] = 0xff;
    assert!(matches!(event::parse(&raw), Err(EventError::Invalid(_))));
}

/// The nesting limit belongs to this library, so it is not reported as invalid.
/// `gomatrixcrypto` uses the same limit.
#[test]
fn reports_deep_nesting_separately() {
    let member = canonical(&case(&fixture(), "member"));
    let nested = |lists: usize| {
        let value = format!("{}{}", "[".repeat(lists), "]".repeat(lists));
        member.replace(
            r#""example.org","origin_server_ts""#,
            &format!(r#"{value},"origin_server_ts""#),
        )
    };
    let deepest = event::parse(nested(127).as_bytes()).unwrap();
    assert!(event::commit(&deepest).is_ok());
    assert_eq!(
        event::parse(nested(128).as_bytes()),
        Err(EventError::TooDeep)
    );

    // Raising the local limit covers nesting that still fits in the 65,536-byte
    // event size limit. Parsing, canonical JSON, hashing and dropping must all
    // survive that depth without overflowing the stack.
    let base = nested(0);
    let lists = (EVENT_SIZE_LIMIT - base.len()) / 2;
    let deep = nested(lists);
    assert!(deep.len() <= EVENT_SIZE_LIMIT, "{} bytes", deep.len());
    let event = event::parse_with_max_nesting(deep.as_bytes(), lists + 1).unwrap();
    assert_eq!(event, event.clone());
    assert!(event::commit(&event).is_ok());
    let canonical_deep = canonical(&event);
    assert_eq!(canonical_deep.len(), deep.len());
    assert!(event::redact(&event).is_ok());
    assert_eq!(
        event::parse_with_max_nesting(deep.as_bytes(), lists),
        Err(EventError::TooDeep)
    );
    assert_eq!(event::parse(deep.as_bytes()), Err(EventError::TooDeep));
}

#[test]
fn header_paths_match() {
    let data = fixture();
    let member = case(&data, "member");
    let root = event::commit(&member).unwrap().event_header_root;
    let paths = data.get("member_header_paths").unwrap();
    for field in event::header_fields(&member).unwrap() {
        let want = paths.get(&field.name).unwrap();
        assert_eq!(&field.value, want.get("value").unwrap(), "{}", field.name);
        let want = path(want.get("path").unwrap());
        let (got, got_root) = event::header_path(&member, &field.name).unwrap();
        assert_eq!(got_root, root);
        assert_eq!(got.len(), want.len());
        for (got, want) in got.iter().zip(&want) {
            assert_eq!(got.hash, want.hash, "{}", field.name);
            assert_eq!(got.side == Side::Left, want.side == Side::Left);
        }
        let leaf = merkle::component_hash(&field.name, &field.value).unwrap();
        assert!(merkle::verify_leaf_path(leaf, &want, root));
    }
    assert!(event::header_path(&member, "content").is_err());
}

/// Checks the published Appendix B answer as a requester would. Its signature is
/// checked in `published_signatures`, which needs a feature that is off by
/// default.
#[test]
fn proof_example_leads_to_the_event_id() {
    let data = fixture();
    let example = data.get("proof_example").unwrap();
    let Some(Value::Array(rows)) = example.get("events") else {
        panic!("no events")
    };
    let Value::Array(row) = &rows[0] else {
        panic!("no row")
    };
    let id = row[0].as_str().unwrap();
    let proof = example.get("proofs").and_then(|all| all.get(id)).unwrap();
    let parts = proof.get("event_root_parts").unwrap();
    let envelope = proof.get("signed_envelope").unwrap();
    let header = event::commit(&case(&data, "member"))
        .unwrap()
        .event_header_root;
    let room = Value::from(text(envelope, "room_id"));
    for (name, value) in [
        ("sender_domain", &row[1]),
        ("origin_server_ts", &row[2]),
        ("room_id", &room),
    ] {
        let leaf = merkle::component_hash(name, value).unwrap();
        let steps = path(proof.get("leaf_paths").unwrap().get(name).unwrap());
        assert!(merkle::verify_leaf_path(leaf, &steps, header), "{name}");
    }
    let part = |name| hash(text(parts, name));
    let body = merkle::body_root(
        part("auth_events_hash"),
        header,
        part("content_hash"),
        part("other_signed_fields_hash"),
    );
    assert_eq!(
        body,
        event::commit(&case(&data, "member")).unwrap().body_root
    );
    let tag = &b"msc4511:root:blake3:v1"[..];
    let root = blake3::hash(&[tag, &part("struct_root"), &body].concat());
    assert_eq!(merkle::event_id(*root.as_bytes()), id);
    assert_eq!(text(envelope, "event_root"), &id[1..]);
}

/// The create event's signature in Appendix A, and the one in the Appendix B
/// answer. Both are over the canonical signed envelope, by the same key.
#[cfg(feature = "signing-consensus")]
#[test]
fn published_signatures() {
    use base64::{alphabet, engine::general_purpose, engine::GeneralPurpose, Engine as _};
    use ed25519_zebra::{Signature, SigningKey};

    const STRICT: GeneralPurpose = general_purpose::STANDARD_NO_PAD;
    // The seed is the Matrix specification's own. Its last character has bits
    // that belong to no byte, which a strict decoder refuses.
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &alphabet::STANDARD,
        general_purpose::NO_PAD.with_decode_allow_trailing_bits(true),
    );

    fn bytes<const N: usize>(engine: &GeneralPurpose, encoded: &str) -> [u8; N] {
        let mut out = [0; N];
        assert_eq!(engine.decode_slice(encoded, &mut out), Ok(N));
        out
    }

    let data = fixture();
    let published = data.get("create_signature").unwrap();
    let key = SigningKey::from(bytes::<32>(&LENIENT, text(published, "seed")));

    let create = text(
        data.get("accept")
            .and_then(|all| all.get("create"))
            .unwrap(),
        "envelope",
    );
    assert_eq!(
        key.sign(create.as_bytes()).to_bytes(),
        bytes::<64>(&STRICT, text(published, "signature"))
    );

    let Some(Value::Object(proofs)) = data
        .get("proof_example")
        .and_then(|answer| answer.get("proofs"))
    else {
        panic!("no proofs")
    };
    let proof = proofs.values().next().unwrap();
    let encoded = proof
        .get("signatures")
        .and_then(|all| all.get("example.org"))
        .map(|keys| text(keys, "ed25519:1"))
        .unwrap();
    let signature = Signature::from(bytes::<64>(&STRICT, encoded));
    let envelope = merkle::canonical_json(proof.get("signed_envelope").unwrap()).unwrap();
    let public = key.verification_key();
    public.verify(&signature, &envelope).unwrap();
    assert!(public.verify(&signature, create.as_bytes()).is_err());
}

/// The published example names the one key and depth in its `causal_set`, which
/// must give the published root. The key is not derived from `prev_events`,
/// whose entries there are placeholders and not event IDs of this room version.
#[test]
fn published_causal_set_follows_from_its_key() {
    let path = format!(
        "{}/tests/vectors/msc4511-c-conformance-v1.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let data = Value::parse(&std::fs::read_to_string(path).unwrap()).unwrap();
    let example = data.get("redacted_event").unwrap();
    let event = example.get("event").unwrap();
    let key = crate::test_conformance::unhex64(text(example, "causal_set_key_hex"));
    let depth = example.get("causal_set_key_depth").and_then(Value::as_u64);
    let set = CausalSet::from_predecessors_v1(&[], &[(key, depth.unwrap())]).unwrap();
    let committed = event::commit(event).unwrap();
    assert_eq!(set.root(), committed.causal_set_root);
    assert_eq!(set.count(), committed.causal_set_count);
}
