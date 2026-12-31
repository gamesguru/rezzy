//! Shared MSC4511C federation-transport cases.
//!
//! `tools/msc4511-vectors/transport_cases.py` in the proposal writes the
//! fixture; `gomatrixcrypto` runs the same file.

use crate::test_conformance::{hex, text, unhex, unhex64};
use rezzy::unstable::msc4511::merkle::{parse_causal_set_commitment, CausalSetCommitment};
use rezzy::unstable::msc4511::transport::{
    parse_causal_keys_request, parse_causal_openings_request, parse_causal_subtree_result,
    parse_causal_witness_request, parse_causal_witness_result, rebuild_from_providers,
    recover_from_providers, verify_causal_subtree, verify_causal_witness, verify_opening,
    verify_template, CausalKeysHandle, CausalKeysProvider, CausalOpeningsProvider, CausalRecovery,
    SubtreeAnswerKind, TransportError,
};
use rezzy::JsonValue as Value;

fn fixture() -> Value {
    let data = Value::parse(include_str!("../vectors/msc4511-c-transport-v1.json")).unwrap();
    assert_eq!(text(&data, "format"), "msc4511-c-transport-v1");
    data
}

fn list<'a>(value: &'a Value, field: &str) -> &'a [Value] {
    value
        .get(field)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("missing array {field}"))
}

fn number(value: &Value, field: &str) -> u64 {
    value.get(field).and_then(Value::as_u64).expect(field)
}

fn kind(value: &str) -> SubtreeAnswerKind {
    match value {
        "keys" => SubtreeAnswerKind::Keys,
        "branches" => SubtreeAnswerKind::Branches,
        other => panic!("unknown subtree kind {other}"),
    }
}

fn handle(value: &Value) -> CausalKeysHandle {
    CausalKeysHandle {
        bits: usize::try_from(number(value, "bits")).unwrap(),
        prefix: unhex64(text(value, "prefix_hex")),
        reference: CausalSetCommitment {
            root: unhex64(text(value, "hash_hex")),
            count: number(value, "count"),
        },
        max_list: number(value, "max_list"),
    }
}

#[test]
fn transport_requests() {
    let data = fixture();
    let requests = data.get("requests").unwrap();
    for case in list(requests, "valid") {
        let name = text(case, "name");
        let body = case.get("body").unwrap();
        let expected = case.get("expected").unwrap();
        match text(case, "kind") {
            "witness" => {
                let parsed = parse_causal_witness_request(body)
                    .unwrap_or_else(|err| panic!("{name}: {err}"));
                assert_eq!(parsed.room_id, text(expected, "room_id"), "{name}");
                let want = list(expected, "requests");
                assert_eq!(parsed.entries.len(), want.len(), "{name}");
                for (entry, want) in parsed.entries.iter().zip(want) {
                    assert_eq!(entry.anchor, text(want, "anchor"), "{name}");
                    let ids: Vec<&str> = list(want, "event_ids")
                        .iter()
                        .map(|id| id.as_str().unwrap())
                        .collect();
                    assert_eq!(
                        entry
                            .event_ids
                            .iter()
                            .map(String::as_str)
                            .collect::<Vec<_>>(),
                        ids,
                        "{name}"
                    );
                }
            }
            "openings" => {
                let parsed = parse_causal_openings_request(body)
                    .unwrap_or_else(|err| panic!("{name}: {err}"));
                assert_eq!(parsed.room_id, text(expected, "room_id"), "{name}");
                assert_eq!(
                    parsed.room_proofs,
                    expected.get("room_proofs").unwrap().as_bool().unwrap(),
                    "{name}"
                );
                assert_eq!(parsed.limit as u64, number(expected, "limit"), "{name}");
                let ids: Vec<&str> = list(expected, "event_ids")
                    .iter()
                    .map(|id| id.as_str().unwrap())
                    .collect();
                assert_eq!(
                    parsed
                        .event_ids
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                    ids,
                    "{name}"
                );
            }
            "keys" => {
                let parsed =
                    parse_causal_keys_request(body).unwrap_or_else(|err| panic!("{name}: {err}"));
                assert_eq!(parsed.room_id, text(expected, "room_id"), "{name}");
                assert_eq!(parsed.anchor, text(expected, "anchor"), "{name}");
                let want = list(expected, "subtrees");
                assert_eq!(parsed.subtrees.len(), want.len(), "{name}");
                for (got, want) in parsed.subtrees.iter().zip(want) {
                    assert_eq!(got.bits as u64, number(want, "bits"), "{name}");
                    assert_eq!(hex(&got.prefix), text(want, "prefix_hex"), "{name}");
                    assert_eq!(hex(&got.reference.root), text(want, "hash_hex"), "{name}");
                    assert_eq!(got.reference.count, number(want, "count"), "{name}");
                    assert_eq!(got.max_list, number(want, "max_list"), "{name}");
                }
            }
            other => panic!("unknown request kind {other}"),
        }
    }
    for case in list(requests, "invalid") {
        let name = text(case, "name");
        let body = case.get("body").unwrap();
        let result = match text(case, "kind") {
            "witness" => parse_causal_witness_request(body).err(),
            "openings" => parse_causal_openings_request(body).err(),
            "keys" => parse_causal_keys_request(body).err(),
            other => panic!("unknown request kind {other}"),
        };
        assert_eq!(result, Some(TransportError::InvalidParam), "{name}");
    }
}

#[test]
fn transport_openings() {
    let data = fixture();
    let openings = data.get("openings").unwrap();
    for case in list(openings, "valid") {
        let name = text(case, "name");
        let known = verify_opening(
            case.get("opening").unwrap(),
            text(case, "room_id"),
            case.get("room_proof").unwrap().as_bool().unwrap(),
        )
        .unwrap_or_else(|err| panic!("{name}: {err}"));
        let want = case.get("known").unwrap();
        assert_eq!(known.event_id, text(want, "event_id"), "{name}");
        assert_eq!(known.depth, number(want, "depth"), "{name}");
        let want_prev: Vec<&str> = list(want, "prev_events")
            .iter()
            .map(|prev| prev.as_str().unwrap())
            .collect();
        assert_eq!(
            known
                .prev_events
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            want_prev,
            "{name}"
        );
        let want_set = parse_causal_set_commitment(want.get("causal_set").unwrap()).unwrap();
        assert_eq!(known.causal_set.root, want_set.root, "{name}");
        assert_eq!(known.causal_set.count, want_set.count, "{name}");
    }
    for case in list(openings, "bad") {
        let name = text(case, "name");
        let result = verify_opening(
            case.get("opening").unwrap(),
            text(case, "room_id"),
            case.get("room_proof").unwrap().as_bool().unwrap(),
        )
        .err();
        assert_eq!(result, Some(TransportError::BadResponse), "{name}");
    }
    for case in list(openings, "invalid") {
        let name = text(case, "name");
        let result = verify_opening(
            case.get("opening").unwrap(),
            text(case, "room_id"),
            case.get("room_proof").unwrap().as_bool().unwrap(),
        )
        .err();
        assert_eq!(result, Some(TransportError::InvalidEvent), "{name}");
    }
}

#[test]
fn transport_witnesses() {
    let data = fixture();
    let witnesses = data.get("witnesses").unwrap();
    for case in list(witnesses, "valid") {
        let name = text(case, "name");
        let anchor = case.get("anchor").unwrap();
        let commitment = CausalSetCommitment {
            root: unhex64(text(anchor, "root_hex")),
            count: number(anchor, "count"),
        };
        let keys: Vec<_> = list(case, "keys_hex")
            .iter()
            .map(|key| unhex64(key.as_str().unwrap()))
            .collect();
        let result = verify_causal_witness(&unhex(text(case, "witness_hex")), commitment, &keys)
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        for want in list(case, "expected") {
            let key = unhex64(text(want, "key_hex"));
            let got = result
                .get(&key)
                .unwrap_or_else(|| panic!("{name}: missing key"));
            match want.get("depth") {
                Some(Value::Null) => {
                    assert!(
                        !got.present(),
                        "{name}: {} unexpectedly present",
                        text(want, "key_hex")
                    );
                }
                Some(depth) => {
                    assert_eq!(
                        got.depth,
                        depth.as_u64(),
                        "{name}: {}",
                        text(want, "key_hex")
                    );
                }
                None => panic!("{name}: missing depth field"),
            }
        }
    }
    for case in list(witnesses, "bad") {
        let name = text(case, "name");
        let anchor = case.get("anchor").unwrap();
        let commitment = CausalSetCommitment {
            root: unhex64(text(anchor, "root_hex")),
            count: number(anchor, "count"),
        };
        let keys: Vec<_> = list(case, "keys_hex")
            .iter()
            .map(|key| unhex64(key.as_str().unwrap()))
            .collect();
        let result =
            verify_causal_witness(&unhex(text(case, "witness_hex")), commitment, &keys).err();
        assert_eq!(result, Some(TransportError::BadResponse), "{name}");
    }
}

#[test]
fn transport_subtrees() {
    let data = fixture();
    let subtrees = data.get("subtrees").unwrap();
    for case in list(subtrees, "valid") {
        let name = text(case, "name");
        let kind = kind(text(case, "kind"));
        let answer = verify_causal_subtree(
            &handle(case.get("handle").unwrap()),
            kind,
            &unhex(text(case, "data_hex")),
        )
        .unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(answer.kind, kind, "{name}");
        if kind == SubtreeAnswerKind::Keys {
            let want = list(case, "entries");
            assert_eq!(answer.keys.len(), want.len(), "{name}");
            for (got, want) in answer.keys.iter().zip(want) {
                assert_eq!(hex(&got.key), text(want, "key_hex"), "{name}");
                assert_eq!(got.depth, number(want, "depth"), "{name}");
            }
        }
    }
    for case in list(subtrees, "bad") {
        let name = text(case, "name");
        let result = verify_causal_subtree(
            &handle(case.get("handle").unwrap()),
            kind(text(case, "kind")),
            &unhex(text(case, "data_hex")),
        )
        .err();
        assert_eq!(result, Some(TransportError::BadResponse), "{name}");
    }
    for case in list(subtrees, "invalid") {
        let name = text(case, "name");
        let result = verify_causal_subtree(
            &handle(case.get("handle").unwrap()),
            kind(text(case, "kind")),
            &unhex(text(case, "data_hex")),
        )
        .err();
        assert_eq!(result, Some(TransportError::InvalidEvent), "{name}");
    }
}

#[test]
fn transport_result_entries() {
    let data = fixture();
    let results = data.get("results").unwrap();
    for case in list(results, "witness") {
        let name = text(case, "name");
        let value = case.get("value").unwrap();
        let result = parse_causal_witness_result(value);
        if case
            .get("unavailable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            assert_eq!(result, Ok((None, true)), "{name}");
        } else if let Some(raw) = case.get("witness_hex").and_then(Value::as_str) {
            assert_eq!(result, Ok((Some(unhex(raw)), false)), "{name}");
        } else {
            assert_eq!(result, Err(TransportError::BadResponse), "{name}");
        }
    }
    for case in list(results, "subtrees") {
        let name = text(case, "name");
        let value = case.get("value").unwrap();
        let result = parse_causal_subtree_result(value, kind(text(case, "kind")));
        if case
            .get("unavailable")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            assert_eq!(result, Ok((None, true)), "{name}");
        } else if let Some(raw) = case.get("data_hex").and_then(Value::as_str) {
            assert_eq!(result, Ok((Some(unhex(raw)), false)), "{name}");
        } else {
            assert_eq!(result, Err(TransportError::BadResponse), "{name}");
        }
    }
}

#[test]
fn transport_templates() {
    let data = fixture();
    let templates = data.get("templates").unwrap();
    let room_id = text(templates, "room_id");
    for case in list(templates, "valid") {
        let name = text(case, "name");
        let template = case.get("template").unwrap();
        verify_template(room_id, template, case.get("transition"))
            .unwrap_or_else(|err| panic!("{name}: {err}"));
    }
    for case in list(templates, "bad") {
        let name = text(case, "name");
        let result = verify_template(
            room_id,
            case.get("template").unwrap(),
            case.get("transition"),
        )
        .err();
        assert_eq!(result, Some(TransportError::BadResponse), "{name}");
    }
    for case in list(templates, "unavailable") {
        let name = text(case, "name");
        let result = verify_template(
            room_id,
            case.get("template").unwrap(),
            case.get("transition"),
        )
        .err();
        assert_eq!(result, Some(TransportError::Unavailable), "{name}");
    }
}

struct TestKeysProvider {
    bad: bool,
    data: Vec<u8>,
    calls: usize,
    want_bits: usize,
    want_prefix: [u8; 32],
    want_reference: CausalSetCommitment,
    want_max_list: u64,
}

impl CausalKeysProvider for TestKeysProvider {
    fn fetch_subtree(
        &mut self,
        handle: &CausalKeysHandle,
    ) -> Result<Option<(SubtreeAnswerKind, Vec<u8>)>, TransportError> {
        self.calls = self.calls.saturating_add(1);
        assert_eq!(handle.bits, self.want_bits);
        assert_eq!(handle.prefix, self.want_prefix);
        assert_eq!(handle.reference, self.want_reference);
        assert_eq!(handle.max_list, self.want_max_list);
        if self.bad {
            Ok(Some((SubtreeAnswerKind::Keys, vec![1])))
        } else {
            Ok(Some((SubtreeAnswerKind::Keys, self.data.clone())))
        }
    }
}

#[test]
fn transport_recover_from_providers() {
    let data = fixture();
    let subtrees = data.get("subtrees").unwrap();
    let case = list(subtrees, "valid")
        .iter()
        .find(|case| text(case, "name") == "root_keys")
        .expect("root_keys");
    let handle = handle(case.get("handle").unwrap());
    let raw = unhex(text(case, "data_hex"));
    let anchor = handle.reference;
    let mut bad = TestKeysProvider {
        bad: true,
        data: Vec::new(),
        calls: 0,
        want_bits: handle.bits,
        want_prefix: handle.prefix,
        want_reference: handle.reference,
        want_max_list: handle.max_list,
    };
    let mut good = TestKeysProvider {
        bad: false,
        data: raw,
        calls: 0,
        want_bits: handle.bits,
        want_prefix: handle.prefix,
        want_reference: handle.reference,
        want_max_list: handle.max_list,
    };
    let mut store = CausalRecovery::new();
    let stored = recover_from_providers(
        &mut store,
        anchor,
        handle.max_list,
        &mut [&mut bad, &mut good],
    )
    .unwrap();
    assert_eq!(stored, 1);
    assert_eq!(bad.calls, 1);
    assert_eq!(good.calls, 1);
    assert!(store.whole(anchor));
}

struct TestOpeningsProvider {
    member: Value,
    unrelated: Value,
    member_id: String,
    calls: Vec<Vec<String>>,
}

impl CausalOpeningsProvider for TestOpeningsProvider {
    fn fetch_openings(
        &mut self,
        event_ids: &[String],
        _limit: u64,
    ) -> Result<Option<Vec<Value>>, TransportError> {
        let call = self.calls.len();
        self.calls.push(event_ids.to_vec());
        if call == 0 && event_ids == [self.member_id.as_str()] {
            Ok(Some(vec![self.member.clone(), self.unrelated.clone()]))
        } else {
            Ok(Some(Vec::new()))
        }
    }
}

#[test]
fn transport_rebuild_ignores_unrelated_openings() {
    let data = fixture();
    let openings = data.get("openings").unwrap();
    let valid = list(openings, "valid");
    let member = valid
        .iter()
        .find(|case| text(case, "name") == "member_room_proof")
        .expect("member_room_proof");
    let unrelated = valid
        .iter()
        .find(|case| text(case, "name") == "create_room_proof")
        .expect("create_room_proof");
    let room_id = text(member, "room_id");
    let member_id = text(member.get("known").unwrap(), "event_id");
    let member_opening = member.get("opening").unwrap().clone();
    let unrelated_opening = unrelated.get("opening").unwrap().clone();
    assert!(verify_opening(&unrelated_opening, room_id, true).is_err());

    let mut provider = TestOpeningsProvider {
        member: member_opening,
        unrelated: unrelated_opening,
        member_id: member_id.to_string(),
        calls: Vec::new(),
    };
    let mut store = CausalRecovery::new();
    let result = rebuild_from_providers(room_id, member_id, 1, &mut [&mut provider], &mut store);
    assert_eq!(result, Err(TransportError::Unavailable));
    assert_eq!(provider.calls.len(), 2);
    assert_eq!(provider.calls[0], vec![member_id.to_string()]);
    assert_eq!(provider.calls[1], vec!["$a:example.org".to_string()]);
}
