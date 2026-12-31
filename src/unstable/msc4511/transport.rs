//! MSC4511C federation transport messages, openings, witnesses, and subtree
//! answers.
//!
//! The transport model is defined by the `causal_witness`, `causal_openings`,
//! and `causal_keys` sections of MSC4511C. This module validates their JSON
//! requests and verifies their answers, keeping malformed or mismatched data
//! (`BadResponse`) separate from verified data that proves an event or anchor
//! false (`InvalidEvent`).

use alloc::collections::{BTreeMap, BTreeSet};
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;

use super::merkle;
use super::merkle::causal::{self, CausalMultiproof, MultiproofNode};
use super::merkle::{CausalSetCommitment, EventRootV1FromBodyParts, Hash, PrevEventsHash};
use crate::json::{Object, Value};

/// MSC4511C federation-transport message limits.
pub const MAX_WITNESS_ENTRIES: usize = 64;
pub const MAX_EVENT_IDS: usize = 1024;
pub const MAX_OPENINGS: usize = 256;
pub const MAX_SUBTREES: usize = 256;
pub const MAX_LIST: u64 = 4096;
pub const MAX_RESPONSE_BYTES: usize = 1 << 20;

const CAUSAL_LEAF_DST: &[u8] = b"msc4511:causal-leaf:blake3:v1";
const CAUSAL_BRANCH_DST: &[u8] = b"msc4511:causal-branch:blake3:v1";
const NODE_DST: &[u8] = b"msc4511:node:blake3:v1";
const MAX_EVENT_DEPTH: u64 = (1 << 53) - 1;

/// Why a transport message or answer was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportError {
    /// A malformed request (`M_INVALID_PARAM`).
    InvalidParam,
    /// A malformed or mismatched response to drop and ask elsewhere.
    BadResponse,
    /// A template lacks its transition, a required opening or a witness path.
    Unavailable,
    /// Verified data that proves an event or anchor false.
    InvalidEvent,
}

impl fmt::Display for TransportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidParam => "msc4511 transport: M_INVALID_PARAM",
            Self::BadResponse => "msc4511 transport: bad response",
            Self::Unavailable => "msc4511 transport: unavailable",
            Self::InvalidEvent => "msc4511 transport: invalid event",
        })
    }
}

impl core::error::Error for TransportError {}

// --- small JSON helpers -----------------------------------------------------

fn object(value: &Value) -> Result<&Object, TransportError> {
    value.as_object().ok_or(TransportError::BadResponse)
}

fn exact_object<'a>(
    value: &'a Value,
    names: &[&str],
    error: TransportError,
) -> Result<&'a Object, TransportError> {
    let map = value.as_object().ok_or(error)?;
    if map.len() != names.len() || names.iter().any(|name| !map.contains_key(*name)) {
        return Err(error);
    }
    Ok(map)
}

fn string_field<'a>(
    map: &'a Object,
    name: &str,
    error: TransportError,
) -> Result<&'a str, TransportError> {
    map.get(name).and_then(Value::as_str).ok_or(error)
}

fn bool_field(map: &Object, name: &str, error: TransportError) -> Result<bool, TransportError> {
    map.get(name).and_then(Value::as_bool).ok_or(error)
}

fn uint_value(value: &Value) -> Option<u64> {
    let Value::Number(number) = value else {
        return None;
    };
    let text = number.as_str();
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

fn uint_field(map: &Object, name: &str, error: TransportError) -> Result<u64, TransportError> {
    map.get(name).and_then(uint_value).ok_or(error)
}

fn decode_hash(text: &str) -> Option<Hash> {
    if text.len() != 43 {
        return None;
    }
    let mut hash = [0_u8; 32];
    let written = URL_SAFE_NO_PAD
        .decode_slice(text.as_bytes(), &mut hash)
        .ok()?;
    if written != hash.len() || crate::event::base64_utils::encode(&URL_SAFE_NO_PAD, &hash) != text
    {
        return None;
    }
    Some(hash)
}

fn decode_raw_b64(text: &str) -> Option<Vec<u8>> {
    let capacity = text
        .len()
        .saturating_div(4)
        .saturating_mul(3)
        .saturating_add(3);
    let mut raw = vec![0_u8; capacity];
    let written = URL_SAFE_NO_PAD
        .decode_slice(text.as_bytes(), &mut raw)
        .ok()?;
    raw.truncate(written);
    if crate::event::base64_utils::encode(&URL_SAFE_NO_PAD, &raw) == text {
        Some(raw)
    } else {
        None
    }
}

fn event_id_value(value: &Value) -> Option<(String, Hash)> {
    let text = value.as_str()?;
    let rest = text.strip_prefix('$')?;
    let hash = decode_hash(rest)?;
    Some((text.to_string(), hash))
}

fn several(value: &Value, max: usize) -> Result<&[Value], TransportError> {
    let items = match value {
        Value::Array(items) => items.as_slice(),
        _ => return Err(TransportError::InvalidParam),
    };
    if items.is_empty() || items.len() > max {
        return Err(TransportError::InvalidParam);
    }
    let mut seen: BTreeSet<Vec<u8>> = BTreeSet::new();
    for item in items {
        let canonical = merkle::canonical_json(item).map_err(|_| TransportError::InvalidParam)?;
        if !seen.insert(canonical) {
            return Err(TransportError::InvalidParam);
        }
    }
    Ok(items)
}

fn event_ids(value: &Value, max: usize) -> Result<(Vec<String>, Vec<Hash>), TransportError> {
    let Value::Array(items) = value else {
        return Err(TransportError::InvalidParam);
    };
    if items.is_empty() || items.len() > max {
        return Err(TransportError::InvalidParam);
    }
    let mut ids = Vec::with_capacity(items.len());
    let mut keys = Vec::with_capacity(items.len());
    let mut seen = BTreeSet::new();
    for item in items {
        let (text, key) = event_id_value(item).ok_or(TransportError::InvalidParam)?;
        if !seen.insert(text.clone()) {
            return Err(TransportError::InvalidParam);
        }
        ids.push(text);
        keys.push(key);
    }
    Ok((ids, keys))
}

// --- request messages -------------------------------------------------------

/// One anchor and the event IDs a `causal_witness` request asks about.
pub struct CausalWitnessRequestEntry {
    pub anchor: String,
    pub anchor_key: Hash,
    pub event_ids: Vec<String>,
    pub keys: Vec<Hash>,
}

/// A validated `causal_witness` request body.
pub struct CausalWitnessRequest {
    pub room_id: String,
    pub entries: Vec<CausalWitnessRequestEntry>,
}

/// Validates a `causal_witness` request body.
///
/// # Errors
///
/// Returns [`TransportError::InvalidParam`] for any malformed request.
pub fn parse_causal_witness_request(value: &Value) -> Result<CausalWitnessRequest, TransportError> {
    let map = exact_object(
        value,
        &["room_id", "requests"],
        TransportError::InvalidParam,
    )?;
    let room_id = string_field(map, "room_id", TransportError::InvalidParam)?.to_string();
    let entries = several(
        map.get("requests").ok_or(TransportError::InvalidParam)?,
        MAX_WITNESS_ENTRIES,
    )?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let entry = exact_object(
            entry,
            &["anchor", "event_ids"],
            TransportError::InvalidParam,
        )?;
        let (anchor, anchor_key) =
            event_id_value(entry.get("anchor").ok_or(TransportError::InvalidParam)?)
                .ok_or(TransportError::InvalidParam)?;
        let (event_ids, keys) = event_ids(
            entry.get("event_ids").ok_or(TransportError::InvalidParam)?,
            MAX_EVENT_IDS,
        )?;
        out.push(CausalWitnessRequestEntry {
            anchor,
            anchor_key,
            event_ids,
            keys,
        });
    }
    Ok(CausalWitnessRequest {
        room_id,
        entries: out,
    })
}

/// A validated `causal_openings` request body.
pub struct CausalOpeningsRequest {
    pub room_id: String,
    pub event_ids: Vec<String>,
    pub keys: Vec<Hash>,
    pub limit: usize,
    pub room_proofs: bool,
}

/// Validates a `causal_openings` request body.
///
/// # Errors
///
/// Returns [`TransportError::InvalidParam`] for any malformed request.
pub fn parse_causal_openings_request(
    value: &Value,
) -> Result<CausalOpeningsRequest, TransportError> {
    let map = exact_object(
        value,
        &["room_id", "event_ids", "limit", "room_proofs"],
        TransportError::InvalidParam,
    )?;
    let room_id = string_field(map, "room_id", TransportError::InvalidParam)?.to_string();
    let (event_ids, keys) = event_ids(
        map.get("event_ids").ok_or(TransportError::InvalidParam)?,
        MAX_OPENINGS,
    )?;
    let limit = uint_field(map, "limit", TransportError::InvalidParam)?;
    if limit < event_ids.len() as u64 || limit > MAX_OPENINGS as u64 {
        return Err(TransportError::InvalidParam);
    }
    let room_proofs = bool_field(map, "room_proofs", TransportError::InvalidParam)?;
    Ok(CausalOpeningsRequest {
        room_id,
        event_ids,
        keys,
        limit: usize::try_from(limit).map_err(|_| TransportError::InvalidParam)?,
        room_proofs,
    })
}

/// One trusted subtree handle in a `causal_keys` request.
pub struct CausalKeysHandle {
    pub bits: usize,
    pub prefix: Hash,
    pub reference: CausalSetCommitment,
    pub max_list: u64,
}

/// A validated `causal_keys` request body.
pub struct CausalKeysRequest {
    pub room_id: String,
    pub anchor: String,
    pub anchor_key: Hash,
    pub subtrees: Vec<CausalKeysHandle>,
}

/// Validates one `causal_keys` subtree handle.
///
/// # Errors
///
/// Returns [`TransportError::InvalidParam`] for any malformed handle.
pub fn parse_causal_keys_handle(value: &Value) -> Result<CausalKeysHandle, TransportError> {
    let map = exact_object(
        value,
        &["bits", "prefix", "hash", "count", "max_list"],
        TransportError::InvalidParam,
    )?;
    let bits = uint_field(map, "bits", TransportError::InvalidParam)?;
    if bits > 256 {
        return Err(TransportError::InvalidParam);
    }
    let bits = usize::try_from(bits).map_err(|_| TransportError::InvalidParam)?;
    let prefix_text = string_field(map, "prefix", TransportError::InvalidParam)?;
    let size = bits.div_ceil(8);
    let raw_prefix = decode_raw_b64(prefix_text).ok_or(TransportError::InvalidParam)?;
    if raw_prefix.len() != size {
        return Err(TransportError::InvalidParam);
    }
    let mut prefix = [0_u8; 32];
    prefix[..size].copy_from_slice(&raw_prefix);
    if mask_prefix(&prefix, bits) != prefix {
        return Err(TransportError::InvalidParam);
    }
    let root = decode_hash(string_field(map, "hash", TransportError::InvalidParam)?)
        .ok_or(TransportError::InvalidParam)?;
    let count_text = string_field(map, "count", TransportError::InvalidParam)?;
    let count = parse_decimal(count_text).ok_or(TransportError::InvalidParam)?;
    let max_list = uint_field(map, "max_list", TransportError::InvalidParam)?;
    if max_list == 0 || max_list > MAX_LIST {
        return Err(TransportError::InvalidParam);
    }
    Ok(CausalKeysHandle {
        bits,
        prefix,
        reference: CausalSetCommitment { root, count },
        max_list,
    })
}

/// Validates a `causal_keys` request body.
///
/// # Errors
///
/// Returns [`TransportError::InvalidParam`] for any malformed request.
pub fn parse_causal_keys_request(value: &Value) -> Result<CausalKeysRequest, TransportError> {
    let map = exact_object(
        value,
        &["room_id", "anchor", "subtrees"],
        TransportError::InvalidParam,
    )?;
    let room_id = string_field(map, "room_id", TransportError::InvalidParam)?.to_string();
    let (anchor, anchor_key) =
        event_id_value(map.get("anchor").ok_or(TransportError::InvalidParam)?)
            .ok_or(TransportError::InvalidParam)?;
    let entries = several(
        map.get("subtrees").ok_or(TransportError::InvalidParam)?,
        MAX_SUBTREES,
    )?;
    let mut subtrees = Vec::with_capacity(entries.len());
    for item in entries {
        subtrees.push(parse_causal_keys_handle(item)?);
    }
    Ok(CausalKeysRequest {
        room_id,
        anchor,
        anchor_key,
        subtrees,
    })
}

fn parse_decimal(text: &str) -> Option<u64> {
    if text.is_empty()
        || text.len() > 20
        || (text.len() > 1 && text.starts_with('0'))
        || !text.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    text.parse::<u64>().ok()
}

// --- openings ---------------------------------------------------------------

/// The structure of an event proven by an opening.
#[derive(Clone)]
pub struct KnownOpening {
    pub event_id: String,
    pub depth: u64,
    pub prev_events: Vec<String>,
    pub causal_set: CausalSetCommitment,
}

fn node_hash(left: Hash, right: Hash) -> Hash {
    merkle::hash_parts(&[NODE_DST, &left[..], &right[..]])
}

fn hash_field(map: &Object, name: &str) -> Result<Hash, TransportError> {
    decode_hash(string_field(map, name, TransportError::BadResponse)?)
        .ok_or(TransportError::BadResponse)
}

fn body_root_from_room_proof(
    map: &Object,
    room_id: &str,
    create: bool,
) -> Result<Hash, TransportError> {
    let proof = object(map.get("room_proof").ok_or(TransportError::BadResponse)?)?;
    let auth = hash_field(proof, "auth_events_hash")?;
    let content = hash_field(proof, "content_hash")?;
    let other = hash_field(proof, "other_signed_fields_hash")?;
    let paths = object(proof.get("leaf_paths").ok_or(TransportError::BadResponse)?)?;
    let expected: Vec<(&str, Value)> = if create {
        vec![
            ("room_id", Value::Null),
            ("type", Value::from("m.room.create")),
            ("state_key", Value::from("")),
        ]
    } else {
        vec![("room_id", Value::from(room_id.to_string()))]
    };
    if paths.len() != expected.len() {
        return Err(TransportError::BadResponse);
    }
    let mut header_root: Option<Hash> = None;
    for (name, leaf_value) in &expected {
        let Some(Value::Array(steps)) = paths.get(*name) else {
            return Err(TransportError::BadResponse);
        };
        let mut current =
            merkle::component_hash(name, leaf_value).map_err(|_| TransportError::BadResponse)?;
        for raw_step in steps {
            let step = object(raw_step)?;
            let side = string_field(step, "side", TransportError::BadResponse)?;
            let sibling = hash_field(step, "hash")?;
            current = match side {
                "right" => node_hash(current, sibling),
                "left" => node_hash(sibling, current),
                _ => return Err(TransportError::BadResponse),
            };
        }
        if let Some(root) = header_root {
            if root != current {
                return Err(TransportError::BadResponse);
            }
        } else {
            header_root = Some(current);
        }
    }
    let header_root = header_root.ok_or(TransportError::BadResponse)?;
    Ok(merkle::body_root(auth, header_root, content, other))
}

/// Checks an opening (plain or room-proved) for `room_id`.
///
/// # Errors
///
/// Returns [`TransportError::BadResponse`] when the opening is malformed or
/// does not give its event ID, and [`TransportError::InvalidEvent`] when a
/// structurally authenticated opening is not the room's create event.
pub fn verify_opening(
    value: &Value,
    room_id: &str,
    room_proof: bool,
) -> Result<KnownOpening, TransportError> {
    let map = object(value)?;
    let (event_id, event_root) =
        event_id_value(map.get("event_id").ok_or(TransportError::BadResponse)?)
            .ok_or(TransportError::BadResponse)?;
    let depth = uint_field(map, "depth", TransportError::BadResponse)?;
    let prev_events = match map.get("prev_events") {
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str()
                    .map(ToString::to_string)
                    .ok_or(TransportError::BadResponse)
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(TransportError::BadResponse),
    };
    let causal_set = merkle::parse_causal_set_commitment(
        map.get("causal_set").ok_or(TransportError::BadResponse)?,
    )
    .map_err(|_| TransportError::BadResponse)?;
    let create = event_id.get(1..) == room_id.get(1..);

    let body_root = if room_proof {
        body_root_from_room_proof(map, room_id, create)?
    } else {
        decode_hash(string_field(map, "body_root", TransportError::BadResponse)?)
            .ok_or(TransportError::BadResponse)?
    };

    let previous_values = Value::Array(
        prev_events
            .iter()
            .map(|prev| Value::from(prev.clone()))
            .collect(),
    );
    let previous_hash = merkle::component_hash("prev_events", &previous_values)
        .map_err(|_| TransportError::BadResponse)?;
    let root = merkle::event_root_from_body_root_v1(&EventRootV1FromBodyParts {
        depth,
        prev_events_hash: PrevEventsHash(previous_hash),
        causal_set,
        body_root,
    });
    if root != event_root {
        return Err(TransportError::BadResponse);
    }
    let first = prev_events.is_empty()
        && depth == 1
        && causal_set.root == causal::EMPTY_HASH
        && causal_set.count == 0;
    if create != first || prev_events.is_empty() != create {
        return Err(TransportError::InvalidEvent);
    }
    Ok(KnownOpening {
        event_id,
        depth,
        prev_events,
        causal_set,
    })
}

// --- witnesses --------------------------------------------------------------

/// Whether a queried key is in the anchor's set, and at what depth when it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CausalPresence {
    pub depth: Option<u64>,
}

impl CausalPresence {
    /// Returns whether the key is in the committed set.
    #[must_use]
    pub const fn present(self) -> bool {
        self.depth.is_some()
    }
}

fn collect_leaves(node: &MultiproofNode, out: &mut BTreeMap<Hash, u64>) {
    match node {
        MultiproofNode::Leaf { key, depth } => {
            out.insert(*key, *depth);
        }
        MultiproofNode::InternalBranch { left, right, .. } => {
            collect_leaves(left, out);
            collect_leaves(right, out);
        }
        _ => {}
    }
}

/// Verifies a v1 witness multiproof against a trusted anchor and returns
/// presence and committed depth for every requested key.
///
/// # Errors
///
/// Returns [`TransportError::BadResponse`] when the proof is malformed, does
/// not cover exactly `keys`, or does not match the anchor.
pub fn verify_causal_witness(
    witness: &[u8],
    anchor: CausalSetCommitment,
    keys: &[Hash],
) -> Result<BTreeMap<Hash, CausalPresence>, TransportError> {
    let proof = CausalMultiproof::decode_v1(witness).map_err(|_| TransportError::BadResponse)?;
    let valid = causal::verify_multiproof_for_keys_v1(&proof, keys, anchor.root, anchor.count)
        .map_err(|_| TransportError::BadResponse)?;
    if !valid {
        return Err(TransportError::BadResponse);
    }
    let mut leaves = BTreeMap::new();
    collect_leaves(&proof.root, &mut leaves);
    let mut out = BTreeMap::new();
    for key in keys {
        out.insert(
            *key,
            CausalPresence {
                depth: leaves.get(key).copied(),
            },
        );
    }
    Ok(out)
}

// --- membership templates ---------------------------------------------------

/// Check a membership template's causal fields against a room and transition.
/// Leave and knock responses can omit the transition entirely.
///
/// # Errors
///
/// Returns `Unavailable` for missing proof data, `BadResponse` for malformed
/// or inconsistent templates and propagates errors from opening verification.
pub fn verify_template(
    room_id: &str,
    template: &Value,
    transition: Option<&Value>,
) -> Result<CausalSetCommitment, TransportError> {
    use TransportError::{BadResponse, Unavailable};

    let event = object(template)?;
    if !room_id.starts_with('!') || string_field(event, "room_id", BadResponse)? != room_id {
        return Err(BadResponse);
    }
    let (_, prev) = event_ids(event.get("prev_events").ok_or(BadResponse)?, MAX_EVENT_IDS)
        .map_err(|_| BadResponse)?;
    let depth = uint_field(event, "depth", BadResponse)?;
    if !(1..=MAX_EVENT_DEPTH).contains(&depth) {
        return Err(BadResponse);
    }
    let claimed = merkle::parse_causal_set_commitment(event.get("causal_set").ok_or(BadResponse)?)
        .map_err(|_| BadResponse)?;
    let transition = object(transition.ok_or(Unavailable)?)?;
    let openings = transition
        .get("openings")
        .and_then(Value::as_array)
        .ok_or(BadResponse)?;
    let mut known = BTreeMap::new();
    for raw in openings {
        let opening = verify_opening(raw, room_id, true)?;
        let id = opening.event_id.strip_prefix('$').ok_or(BadResponse)?;
        if Some(id) == room_id.strip_prefix('!') || !(1..=MAX_EVENT_DEPTH).contains(&opening.depth)
        {
            return Err(BadResponse);
        }
        known.insert(decode_hash(id).ok_or(BadResponse)?, opening);
    }
    let (_, anchor) =
        event_id_value(transition.get("anchor").ok_or(BadResponse)?).ok_or(BadResponse)?;
    let one = known
        .get(&anchor)
        .filter(|_| prev.contains(&anchor))
        .ok_or(BadResponse)?;
    let default = prev
        .iter()
        .filter_map(|key| {
            known
                .get(key)
                .map(|opening| (*key, opening.causal_set.count))
        })
        .min_by(|(left, left_count), (right, right_count)| {
            right_count.cmp(left_count).then(left.cmp(right))
        })
        .map(|(key, _)| key);
    if default != Some(anchor) {
        return Err(BadResponse);
    }
    let bytes =
        decode_raw_b64(string_field(transition, "witness", BadResponse)?).ok_or(BadResponse)?;
    let proof = CausalMultiproof::decode_v1(&bytes).map_err(|_| BadResponse)?;
    if proof.queries.len() > MAX_EVENT_IDS
        || !causal::verify_multiproof_v1(&proof, one.causal_set.root, one.causal_set.count)
            .map_err(|_| BadResponse)?
    {
        return Err(BadResponse);
    }
    let mut leaves = BTreeMap::new();
    collect_leaves(&proof.root, &mut leaves);
    let added = walk_template(&prev, anchor, &known, &proof, &leaves)?;
    let mut highest = 0;
    for key in prev {
        let predecessor_depth = if let Some(opening) = known.get(&key) {
            let count = opening.causal_set.count;
            if count > one.causal_set.count || (count == one.causal_set.count && key < anchor) {
                return Err(BadResponse);
            }
            opening.depth
        } else {
            *leaves.get(&key).ok_or(Unavailable)?
        };
        highest = highest.max(predecessor_depth);
    }
    if depth != highest.saturating_add(1) {
        return Err(BadResponse);
    }
    let (root, count) = causal::extend_verified_v1(&proof, &added).map_err(|_| BadResponse)?;
    if claimed.root != root || claimed.count != count {
        return Err(BadResponse);
    }
    Ok(claimed)
}

fn walk_template(
    prev: &[Hash],
    anchor: Hash,
    known: &BTreeMap<Hash, KnownOpening>,
    proof: &CausalMultiproof,
    leaves: &BTreeMap<Hash, u64>,
) -> Result<Vec<(Hash, u64)>, TransportError> {
    use TransportError::{BadResponse, Unavailable};

    let mut remaining: BTreeSet<_> = proof.queries.iter().map(|query| query.key).collect();
    let mut todo = prev.to_vec();
    let mut seen = BTreeSet::new();
    let mut added = BTreeMap::new();
    while let Some(key) = todo.pop() {
        if !seen.insert(key) {
            continue;
        }
        if !remaining.remove(&key) {
            return Err(Unavailable);
        }
        if leaves.contains_key(&key) {
            if key == anchor {
                return Err(BadResponse);
            }
            continue;
        }
        let opening = known.get(&key).ok_or(Unavailable)?;
        added.insert(key, opening.depth);
        if key != anchor {
            for id in &opening.prev_events {
                let parent = id
                    .strip_prefix('$')
                    .and_then(decode_hash)
                    .ok_or(BadResponse)?;
                todo.push(parent);
            }
        }
    }
    if !remaining.is_empty() {
        return Err(BadResponse);
    }
    Ok(added.into_iter().collect())
}

// --- causal_keys subtree answers --------------------------------------------

/// Which encoding a `causal_keys` answer carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubtreeAnswerKind {
    Keys,
    Branches,
}

/// One key and committed event depth from a `keys` answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CausalKeyDepth {
    pub key: Hash,
    pub depth: u64,
}

/// One branch node from a verified `branches` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CausalBranch {
    pub depth: usize,
    pub prefix: Hash,
    pub left: CausalSetCommitment,
    pub right: CausalSetCommitment,
}

/// A verified `causal_keys` answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CausalSubtreeAnswer {
    pub kind: SubtreeAnswerKind,
    pub keys: Vec<CausalKeyDepth>,
    pub branches: Vec<CausalBranch>,
}

#[allow(clippy::arithmetic_side_effects)] // callers keep bit below 256
fn key_bit(key: &Hash, bit: usize) -> u8 {
    (key[bit / 8] >> (7 - bit % 8)) & 1
}

fn first_diff(a: &Hash, b: &Hash) -> usize {
    for bit in 0..256 {
        if key_bit(a, bit) != key_bit(b, bit) {
            return bit;
        }
    }
    256
}

#[allow(clippy::arithmetic_side_effects)] // bits is at most 256
fn mask_prefix(key: &Hash, bits: usize) -> Hash {
    let mut out = [0_u8; 32];
    for bit in 0..bits {
        if key_bit(key, bit) != 0 {
            out[bit / 8] |= 1 << (7 - bit % 8);
        }
    }
    out
}

fn prefix_eq(a: &Hash, b: &Hash, bits: usize) -> bool {
    for bit in 0..bits {
        if key_bit(a, bit) != key_bit(b, bit) {
            return false;
        }
    }
    true
}

fn branch_hash(
    depth: usize,
    prefix: &Hash,
    left: &Hash,
    left_count: u64,
    right: &Hash,
    right_count: u64,
) -> Hash {
    let depth_bytes = u16::try_from(depth).map_or([0, 0], u16::to_be_bytes);
    let size = depth.div_ceil(8);
    let left_count_bytes = left_count.to_be_bytes();
    let right_count_bytes = right_count.to_be_bytes();
    merkle::hash_parts(&[
        CAUSAL_BRANCH_DST,
        &depth_bytes,
        &prefix[..size],
        &left[..],
        &left_count_bytes,
        &right[..],
        &right_count_bytes,
    ])
}

fn leaf_hash(key: &Hash, depth: u64) -> Hash {
    let depth_bytes = depth.to_be_bytes();
    merkle::hash_parts(&[CAUSAL_LEAF_DST, &key[..], &depth_bytes])
}

fn last_key(entries: &[CausalKeyDepth]) -> Hash {
    let at = entries.len().saturating_sub(1);
    entries[at].key
}

fn build_subtree(entries: &[CausalKeyDepth]) -> (Hash, u64) {
    if entries.len() == 1 {
        return (leaf_hash(&entries[0].key, entries[0].depth), 1);
    }
    let depth = first_diff(&entries[0].key, &last_key(entries));
    let at = entries
        .iter()
        .position(|entry| key_bit(&entry.key, depth) != 0)
        .unwrap_or(entries.len());
    let (left, left_count) = build_subtree(&entries[..at]);
    let (right, right_count) = build_subtree(&entries[at..]);
    let prefix = mask_prefix(&entries[0].key, depth);
    (
        branch_hash(depth, &prefix, &left, left_count, &right, right_count),
        left_count.saturating_add(right_count),
    )
}

fn verify_subtree_keys(
    handle: &CausalKeysHandle,
    data: &[u8],
) -> Result<CausalSubtreeAnswer, TransportError> {
    let count = handle.reference.count;
    let expected = count
        .checked_mul(40)
        .and_then(|bytes| usize::try_from(bytes).ok())
        .ok_or(TransportError::BadResponse)?;
    if count == 0 || data.len() != expected {
        return Err(TransportError::BadResponse);
    }
    let mut entries: Vec<CausalKeyDepth> = Vec::with_capacity(data.len() / 40);
    for row in data.as_chunks::<40>().0 {
        let mut key = [0_u8; 32];
        key.copy_from_slice(&row[..32]);
        let depth = u64::from_be_bytes(row[32..40].try_into().unwrap_or([0; 8]));
        if let Some(last) = entries.last() {
            let last: &CausalKeyDepth = last;
            if last.key >= key {
                return Err(TransportError::BadResponse);
            }
        }
        entries.push(CausalKeyDepth { key, depth });
    }
    let (root, rebuilt_count) = build_subtree(&entries);
    if rebuilt_count != handle.reference.count || root != handle.reference.root {
        return Err(TransportError::BadResponse);
    }
    if entries
        .iter()
        .any(|entry| entry.depth == 0 || entry.depth > MAX_EVENT_DEPTH)
    {
        return Err(TransportError::InvalidEvent);
    }
    let (root_depth, representative) = if entries.len() == 1 {
        (256, entries[0].key)
    } else {
        (
            first_diff(&entries[0].key, &last_key(&entries)),
            entries[0].key,
        )
    };
    if root_depth < handle.bits || !prefix_eq(&representative, &handle.prefix, handle.bits) {
        return Err(TransportError::InvalidEvent);
    }
    Ok(CausalSubtreeAnswer {
        kind: SubtreeAnswerKind::Keys,
        keys: entries,
        branches: Vec::new(),
    })
}

#[allow(clippy::arithmetic_side_effects)] // offsets are bounded by preceding length checks
fn verify_subtree_branches(
    handle: &CausalKeysHandle,
    data: &[u8],
) -> Result<CausalSubtreeAnswer, TransportError> {
    let mut trusted: BTreeMap<(Hash, u64), (usize, Hash)> = BTreeMap::new();
    trusted.insert(
        (handle.reference.root, handle.reference.count),
        (handle.bits, handle.prefix),
    );
    let mut branches = Vec::new();
    let mut at = 0_usize;
    let mut parsed_any = false;
    while at < data.len() || !parsed_any {
        if at + 2 > data.len() {
            return Err(TransportError::BadResponse);
        }
        parsed_any = true;
        let depth = usize::from(u16::from_be_bytes([data[at], data[at + 1]]));
        let size = depth.div_ceil(8);
        let end = at
            .checked_add(2 + size + 2 * 40)
            .ok_or(TransportError::BadResponse)?;
        if depth > 255 || end > data.len() {
            return Err(TransportError::BadResponse);
        }
        let mut prefix = [0_u8; 32];
        prefix[..size].copy_from_slice(&data[at + 2..at + 2 + size]);
        if mask_prefix(&prefix, depth) != prefix {
            return Err(TransportError::BadResponse);
        }
        let offset = at + 2 + size;
        let mut left = [0_u8; 32];
        left.copy_from_slice(&data[offset..offset + 32]);
        let left_count =
            u64::from_be_bytes(data[offset + 32..offset + 40].try_into().unwrap_or([0; 8]));
        let offset = offset + 40;
        let mut right = [0_u8; 32];
        right.copy_from_slice(&data[offset..offset + 32]);
        let right_count =
            u64::from_be_bytes(data[offset + 32..offset + 40].try_into().unwrap_or([0; 8]));
        let count = left_count
            .checked_add(right_count)
            .ok_or(TransportError::BadResponse)?;
        let hash = branch_hash(depth, &prefix, &left, left_count, &right, right_count);
        branches.push(CausalBranch {
            depth,
            prefix,
            left: CausalSetCommitment {
                root: left,
                count: left_count,
            },
            right: CausalSetCommitment {
                root: right,
                count: right_count,
            },
        });
        let (bits, low) = trusted
            .remove(&(hash, count))
            .ok_or(TransportError::BadResponse)?;
        if depth < bits || !prefix_eq(&prefix, &low, bits) || left_count == 0 || right_count == 0 {
            return Err(TransportError::InvalidEvent);
        }
        let left_prefix = mask_prefix(&prefix, depth);
        let mut right_prefix = left_prefix;
        if key_bit(&left_prefix, depth) == 0 {
            let bit = 7_usize.saturating_sub(depth % 8);
            right_prefix[depth / 8] |= 1 << bit;
        }
        let child_bits = depth.checked_add(1).ok_or(TransportError::BadResponse)?;
        if left_count > handle.max_list {
            trusted.insert((left, left_count), (child_bits, left_prefix));
        }
        if right_count > handle.max_list {
            trusted.insert((right, right_count), (child_bits, right_prefix));
        }
        at = end;
    }
    Ok(CausalSubtreeAnswer {
        kind: SubtreeAnswerKind::Branches,
        keys: Vec::new(),
        branches,
    })
}

/// Checks one `causal_keys` subtree answer against a trusted handle.
///
/// # Errors
///
/// Returns [`TransportError::BadResponse`] for an encoding, hash-chain, or
/// handle mismatch, and [`TransportError::InvalidEvent`] when verified data
/// does not belong at the handle's position.
pub fn verify_causal_subtree(
    handle: &CausalKeysHandle,
    kind: SubtreeAnswerKind,
    data: &[u8],
) -> Result<CausalSubtreeAnswer, TransportError> {
    let expected = if handle.reference.count <= handle.max_list {
        SubtreeAnswerKind::Keys
    } else {
        SubtreeAnswerKind::Branches
    };
    if kind != expected {
        return Err(TransportError::BadResponse);
    }
    match kind {
        SubtreeAnswerKind::Keys => verify_subtree_keys(handle, data),
        SubtreeAnswerKind::Branches => verify_subtree_branches(handle, data),
    }
}

// --- result entries ---------------------------------------------------------

/// Classifies one `causal_witness` result entry.
///
/// Returns `Ok((witness, unavailable))`. Malformed entries are a
/// [`TransportError::BadResponse`].
///
/// # Errors
///
/// Returns [`TransportError::BadResponse`] for any malformed entry.
pub fn parse_causal_witness_result(
    value: &Value,
) -> Result<(Option<Vec<u8>>, bool), TransportError> {
    let map = object(value)?;
    if map.len() != 1 {
        return Err(TransportError::BadResponse);
    }
    if let Some(Value::String(text)) = map.get("error") {
        if text == "not_available" || text == "too_large" {
            return Ok((None, true));
        }
        return Err(TransportError::BadResponse);
    }
    let Some(Value::String(encoded)) = map.get("witness") else {
        return Err(TransportError::BadResponse);
    };
    let raw = decode_raw_b64(encoded).ok_or(TransportError::BadResponse)?;
    Ok((Some(raw), false))
}

/// Classifies one `causal_keys` result entry for the expected `kind`.
///
/// # Errors
///
/// Returns [`TransportError::BadResponse`] for any malformed entry.
pub fn parse_causal_subtree_result(
    value: &Value,
    kind: SubtreeAnswerKind,
) -> Result<(Option<Vec<u8>>, bool), TransportError> {
    let map = object(value)?;
    if map.len() != 1 {
        return Err(TransportError::BadResponse);
    }
    if let Some(Value::String(text)) = map.get("error") {
        if text == "not_available" || text == "too_large" {
            return Ok((None, true));
        }
        return Err(TransportError::BadResponse);
    }
    let field = match kind {
        SubtreeAnswerKind::Keys => "keys",
        SubtreeAnswerKind::Branches => "branches",
    };
    let Some(Value::String(encoded)) = map.get(field) else {
        return Err(TransportError::BadResponse);
    };
    let raw = decode_raw_b64(encoded).ok_or(TransportError::BadResponse)?;
    Ok((Some(raw), false))
}

// --- copying and provider recovery -----------------------------------------

/// A subtree a partial server still lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CausalSubtreeWant {
    pub reference: CausalSetCommitment,
    pub bits: usize,
    pub prefix: Hash,
    pub max_list: u64,
}

impl CausalSubtreeWant {
    /// The request handle for this subtree.
    #[must_use]
    pub fn handle(&self) -> CausalKeysHandle {
        CausalKeysHandle {
            bits: self.bits,
            prefix: self.prefix,
            reference: self.reference,
            max_list: self.max_list,
        }
    }

    /// Whether the answer is expected to be a `keys` or `branches` body.
    #[must_use]
    pub fn kind(&self) -> SubtreeAnswerKind {
        if self.reference.count <= self.max_list {
            SubtreeAnswerKind::Keys
        } else {
            SubtreeAnswerKind::Branches
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RecoveryNode {
    Leaf,
    Branch {
        depth: usize,
        prefix: Hash,
        left: CausalSetCommitment,
        right: CausalSetCommitment,
    },
}

/// Verified causal-trie nodes copied from providers.
///
/// The store is the only recovery state: a restart keeps what was already
/// verified, and `wanted_subtrees` works out what is still missing.
#[derive(Default)]
pub struct CausalRecovery {
    nodes: BTreeMap<Hash, RecoveryNode>,
}

impl CausalRecovery {
    /// An empty recovery store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of verified trie nodes held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether no nodes are held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Whether every node below `reference` is held.
    #[must_use]
    pub fn whole(&self, reference: CausalSetCommitment) -> bool {
        if reference.count == 0 {
            return true;
        }
        match self.nodes.get(&reference.root) {
            Some(RecoveryNode::Leaf) => reference.count == 1,
            Some(RecoveryNode::Branch { left, right, .. }) => {
                self.whole(*left) && self.whole(*right)
            }
            None => false,
        }
    }

    /// The subtrees to ask for under an accepted event's causal set, deepest
    /// first, matching the `wanted` walk in the transport model.
    #[must_use]
    pub fn wanted_subtrees(
        &self,
        anchor: CausalSetCommitment,
        limit: u64,
    ) -> Vec<CausalSubtreeWant> {
        let mut out = Vec::new();
        let mut todo = vec![(anchor, 0_usize, [0_u8; 32])];
        while let Some((reference, bits, low)) = todo.pop() {
            if reference.count == 0 || self.whole(reference) {
                continue;
            }
            if reference.count > limit {
                if let Some(RecoveryNode::Branch {
                    depth,
                    prefix,
                    left,
                    right,
                }) = self.nodes.get(&reference.root).copied()
                {
                    let mut right_prefix = prefix;
                    if key_bit(&right_prefix, depth) == 0 {
                        let bit = 7_usize.saturating_sub(depth % 8);
                        right_prefix[depth / 8] |= 1 << bit;
                    }
                    let child_bits = depth.saturating_add(1);
                    todo.push((right, child_bits, right_prefix));
                    todo.push((left, child_bits, prefix));
                    continue;
                }
            }
            out.push(CausalSubtreeWant {
                reference,
                bits,
                prefix: mask_prefix(&low, bits),
                max_list: limit,
            });
        }
        out
    }

    /// Verify one subtree answer and store it only if it matches the handle.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`verify_causal_subtree`].
    pub fn accept_subtree(
        &mut self,
        want: &CausalSubtreeWant,
        kind: SubtreeAnswerKind,
        data: &[u8],
    ) -> Result<(), TransportError> {
        let answer = verify_causal_subtree(&want.handle(), kind, data)?;
        match answer.kind {
            SubtreeAnswerKind::Keys => {
                let (root, count) = self.store_keys(&answer.keys);
                if root != want.reference.root || count != want.reference.count {
                    return Err(TransportError::BadResponse);
                }
            }
            SubtreeAnswerKind::Branches => {
                for branch in &answer.branches {
                    let hash = branch_hash(
                        branch.depth,
                        &branch.prefix,
                        &branch.left.root,
                        branch.left.count,
                        &branch.right.root,
                        branch.right.count,
                    );
                    self.nodes.insert(
                        hash,
                        RecoveryNode::Branch {
                            depth: branch.depth,
                            prefix: branch.prefix,
                            left: branch.left,
                            right: branch.right,
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn store_keys(&mut self, entries: &[CausalKeyDepth]) -> (Hash, u64) {
        if entries.len() == 1 {
            let entry = entries[0];
            let hash = leaf_hash(&entry.key, entry.depth);
            self.nodes.insert(hash, RecoveryNode::Leaf);
            return (hash, 1);
        }
        let depth = first_diff(&entries[0].key, &last_key(entries));
        let at = entries
            .iter()
            .position(|entry| key_bit(&entry.key, depth) != 0)
            .unwrap_or(entries.len());
        let (left_root, left_count) = self.store_keys(&entries[..at]);
        let (right_root, right_count) = self.store_keys(&entries[at..]);
        let prefix = mask_prefix(&entries[0].key, depth);
        let hash = branch_hash(
            depth,
            &prefix,
            &left_root,
            left_count,
            &right_root,
            right_count,
        );
        let count = left_count.saturating_add(right_count);
        self.nodes.insert(
            hash,
            RecoveryNode::Branch {
                depth,
                prefix,
                left: CausalSetCommitment {
                    root: left_root,
                    count: left_count,
                },
                right: CausalSetCommitment {
                    root: right_root,
                    count: right_count,
                },
            },
        );
        (hash, count)
    }
}

/// One server that can answer `causal_keys` subtree requests.
pub trait CausalKeysProvider {
    /// Return `None` when the provider lacks the subtree, or the verified
    /// answer kind and raw body. Malformed answers are `BadResponse`.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::BadResponse`] for a malformed answer, or
    /// another [`TransportError`] when the provider cannot complete the
    /// request.
    fn fetch_subtree(
        &mut self,
        handle: &CausalKeysHandle,
    ) -> Result<Option<(SubtreeAnswerKind, Vec<u8>)>, TransportError>;
}

/// Copy as much as possible of `anchor` from the providers in order.
///
/// Each provider is tried until one gives a valid answer; malformed answers
/// are dropped and the next provider is tried. Returns the number of verified
/// subtrees added to `self`.
///
/// # Errors
///
/// Propagates [`TransportError::InvalidEvent`] when verified data proves the
/// anchor false. Missing data and malformed answers leave the store untouched.
pub fn recover_from_providers(
    store: &mut CausalRecovery,
    anchor: CausalSetCommitment,
    limit: u64,
    providers: &mut [&mut dyn CausalKeysProvider],
) -> Result<usize, TransportError> {
    let mut stored = 0_usize;
    loop {
        let wants = store.wanted_subtrees(anchor, limit);
        if wants.is_empty() {
            break;
        }
        let mut progressed = false;
        for want in &wants {
            let handle = want.handle();
            for provider in providers.iter_mut() {
                let answer = match provider.fetch_subtree(&handle) {
                    Ok(Some(answer)) => answer,
                    Ok(None) | Err(TransportError::BadResponse | TransportError::Unavailable) => {
                        continue;
                    }
                    Err(error) => return Err(error),
                };
                if answer.0 != want.kind() {
                    continue;
                }
                match store.accept_subtree(want, answer.0, &answer.1) {
                    Ok(()) => {
                        stored = stored.saturating_add(1);
                        progressed = true;
                        break;
                    }
                    Err(TransportError::BadResponse) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        if !progressed {
            break;
        }
    }
    Ok(stored)
}

/// One server that can answer `causal_openings` requests while rebuilding.
pub trait CausalOpeningsProvider {
    /// Return `None` when the provider cannot supply the requested page.
    ///
    /// # Errors
    ///
    /// Returns [`TransportError::BadResponse`] for a malformed page, or
    /// another [`TransportError`] when the provider cannot complete the
    /// request.
    fn fetch_openings(
        &mut self,
        event_ids: &[String],
        limit: u64,
    ) -> Result<Option<Vec<Value>>, TransportError>;
}

impl CausalRecovery {
    /// Add a complete canonical causal set to the store.
    pub(crate) fn store_causal_set(
        &mut self,
        set: &causal::CausalSet,
    ) -> Result<(), TransportError> {
        let entries: Vec<CausalKeyDepth> = set
            .entries_with_depth()
            .into_iter()
            .map(|(key, depth)| CausalKeyDepth { key, depth })
            .collect();
        if entries.is_empty() {
            return Ok(());
        }
        let (root, count) = self.store_keys(&entries);
        if root != set.root() || count != set.count() {
            return Err(TransportError::InvalidEvent);
        }
        Ok(())
    }
}

fn fetch_openings_page(
    room_id: &str,
    batch: &[String],
    limit: u64,
    providers: &mut [&mut dyn CausalOpeningsProvider],
) -> Result<Vec<KnownOpening>, TransportError> {
    let named: BTreeSet<&str> = batch.iter().map(String::as_str).collect();
    for provider in providers.iter_mut() {
        let values = match provider.fetch_openings(batch, limit) {
            Ok(Some(values)) => values,
            Ok(None) | Err(TransportError::BadResponse | TransportError::Unavailable) => {
                continue;
            }
            Err(error) => return Err(error),
        };
        let mut verified = Vec::with_capacity(values.len());
        let mut referenced: BTreeSet<String> = BTreeSet::new();
        let mut bad = false;
        let mut invalid = None;
        for value in &values {
            let map = match object(value) {
                Ok(map) => map,
                Err(_) => {
                    bad = true;
                    break;
                }
            };
            let Some(event_id) = map
                .get("event_id")
                .and_then(event_id_value)
                .map(|(event_id, _)| event_id)
            else {
                bad = true;
                break;
            };
            if !named.contains(event_id.as_str()) && !referenced.contains(&event_id) {
                continue;
            }
            match verify_opening(value, room_id, true) {
                Ok(opening) => {
                    referenced.extend(opening.prev_events.iter().cloned());
                    verified.push(opening);
                }
                Err(TransportError::BadResponse) => {
                    bad = true;
                    break;
                }
                Err(error) => {
                    invalid = Some(error);
                    break;
                }
            }
        }
        if let Some(error) = invalid {
            return Err(error);
        }
        if bad {
            continue;
        }
        if !batch
            .iter()
            .all(|id| verified.iter().any(|opening| &opening.event_id == id))
        {
            continue;
        }
        return Ok(verified);
    }
    Err(TransportError::Unavailable)
}

/// Rebuild a causal set from the event graph when no provider has the trie.
///
/// Missing openings are fetched page by page from the first provider that
/// returns a valid complete page for the requested event IDs. Each event's
/// causal set is recomputed from its predecessors' sets; false graph data is
/// an `InvalidEvent`. On success the requested event's full trie is added to
/// `store`.
///
/// # Errors
///
/// Returns `Unavailable` when no provider can close the graph and
/// `InvalidEvent` when the verified graph commits to inconsistent sets.
pub fn rebuild_from_providers(
    room_id: &str,
    root_event_id: &str,
    page: u64,
    providers: &mut [&mut dyn CausalOpeningsProvider],
    store: &mut CausalRecovery,
) -> Result<(), TransportError> {
    let page = usize::try_from(page.max(1)).map_err(|_| TransportError::BadResponse)?;
    let mut graph: BTreeMap<String, KnownOpening> = BTreeMap::new();
    let mut need = vec![root_event_id.to_string()];
    while !need.is_empty() {
        let batch: Vec<String> = need
            .iter()
            .filter(|id| !graph.contains_key(*id))
            .take(page)
            .cloned()
            .collect();
        if !batch.is_empty() {
            let verified = fetch_openings_page(room_id, &batch, page as u64, providers)?;
            for opening in verified {
                graph.insert(opening.event_id.clone(), opening);
            }
        }
        let mut next = Vec::new();
        let mut seen = BTreeSet::new();
        for opening in graph.values() {
            for prev in &opening.prev_events {
                if !graph.contains_key(prev) && seen.insert(prev.clone()) {
                    next.push(prev.clone());
                }
            }
        }
        need = next;
    }

    let mut ordered: Vec<KnownOpening> = graph.values().cloned().collect();
    ordered.sort_by(|left, right| {
        left.depth
            .cmp(&right.depth)
            .then_with(|| left.event_id.cmp(&right.event_id))
    });
    let mut sets: BTreeMap<String, causal::CausalSet> = BTreeMap::new();
    for opening in &ordered {
        let mut parents = Vec::with_capacity(opening.prev_events.len());
        let mut predecessors = Vec::with_capacity(opening.prev_events.len());
        for prev in &opening.prev_events {
            let parent = graph.get(prev).ok_or(TransportError::Unavailable)?;
            let set = sets.get(prev).cloned().ok_or(TransportError::Unavailable)?;
            let key = prev
                .strip_prefix('$')
                .and_then(decode_hash)
                .ok_or(TransportError::BadResponse)?;
            parents.push(set);
            predecessors.push((key, parent.depth));
        }
        let computed = causal::CausalSet::from_predecessors_v1(&parents, &predecessors)
            .map_err(|_| TransportError::InvalidEvent)?;
        if computed.root() != opening.causal_set.root
            || computed.count() != opening.causal_set.count
        {
            return Err(TransportError::InvalidEvent);
        }
        sets.insert(opening.event_id.clone(), computed);
    }
    let root = sets.get(root_event_id).ok_or(TransportError::Unavailable)?;
    store.store_causal_set(root)
}
