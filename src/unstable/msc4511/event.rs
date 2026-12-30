//! Whole MSC4511C events: strict decoding, commitments, event ID and redaction.
//!
//! [`commit`] implements the "Top-level keys" and "Redacted form" sections of
//! MSC4511C. It checks what one event shows on its own: that every committed key
//! is present with the right type, and that `redacted_hashes`, if there, is
//! valid. It does not check the signature, the auth rules, or the rules that
//! compare `depth` and `causal_set` with the predecessors.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

use super::merkle::{
    self, CausalSetCommitment, EventRootV1Parts, Field, Hash, MerkleError, ProofStep,
};
use crate::basespec::event_types::{MAX_SAFE_JSON_INTEGER, M_ROOM_CREATE, M_ROOM_REDACTION};
use crate::json::{Object, Value};

/// The room version whose redaction algorithm MSC4511C reuses.
const REDACTION_VERSION: &str = "12";

/// Top-level keys that MSC4511C commits somewhere other than
/// `other_signed_fields`.
const COMMITTED: [&str; 10] = [
    "auth_events",
    "causal_set",
    "content",
    "depth",
    "origin_server_ts",
    "prev_events",
    "room_id",
    "sender",
    "state_key",
    "type",
];

/// Top-level keys that the event ID does not cover.
const UNCOMMITTED: [&str; 3] = ["redacted_hashes", "signatures", "unsigned"];

/// Why an event could not be committed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EventError {
    /// The event breaks a format rule. Every server refuses it.
    Invalid(&'static str),
    /// The event is nested more deeply than this library can decode. That is a
    /// local limit and says nothing about whether the event is valid.
    TooDeep,
}

impl fmt::Display for EventError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(why) => write!(f, "invalid MSC4511C event: {why}"),
            Self::TooDeep => f.write_str("event is nested too deeply to decode"),
        }
    }
}

impl core::error::Error for EventError {}

impl From<MerkleError> for EventError {
    fn from(error: MerkleError) -> Self {
        Self::Invalid(match error {
            MerkleError::IntegerRange => "integer out of range",
            MerkleError::UnsupportedNumber => "not a canonical number",
            MerkleError::InvalidCausalSet => "malformed causal_set",
            _ => "cannot be hashed",
        })
    }
}

/// Every hash derived from one event, under the names MSC4511C gives them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventCommitments {
    pub event_header_root: Hash,
    pub prev_events_hash: Hash,
    pub auth_events_hash: Hash,
    pub other_signed_fields_hash: Hash,
    pub redacted_content_hash: Hash,
    pub redactable_content_hash: Hash,
    pub content_hash: Hash,
    pub body_root: Hash,
    pub prev_dag: Hash,
    pub causal: Hash,
    pub struct_root: Hash,
    pub event_root: Hash,
    /// The decoded `depth`.
    pub depth: u64,
    /// The decoded `causal_set` root.
    pub causal_set_root: Hash,
    /// The decoded `causal_set` count.
    pub causal_set_count: u64,
    /// The event's `room_id` or, for `m.room.create`, the room ID that follows
    /// from the event ID.
    pub room_id: String,
}

impl EventCommitments {
    /// Returns `$` followed by the unpadded base64url event root.
    #[must_use]
    pub fn event_id(&self) -> String {
        merkle::event_id(self.event_root)
    }

    /// Returns the canonical JSON bytes that the event signature covers.
    ///
    /// # Errors
    ///
    /// Returns [`EventError`] if the envelope cannot be encoded.
    pub fn signed_envelope(&self, room_version: &str) -> Result<Vec<u8>, EventError> {
        let mut envelope = Object::new();
        envelope.insert("event_root".into(), Value::from(b64url(&self.event_root)));
        envelope.insert("room_id".into(), Value::from(self.room_id.clone()));
        envelope.insert("room_version".into(), Value::from(room_version));
        Ok(merkle::canonical_json(&Value::Object(envelope))?)
    }
}

fn b64url(hash: &Hash) -> String {
    crate::event::base64_utils::encode(&URL_SAFE_NO_PAD, hash)
}

/// Decodes the canonical unpadded base64url form of exactly 32 bytes.
fn decode_hash(text: &str) -> Option<Hash> {
    if text.len() != 43 {
        return None;
    }
    let mut hash = [0; merkle::HASH_SIZE];
    let written = URL_SAFE_NO_PAD.decode_slice(text, &mut hash).ok()?;
    (written == hash.len() && b64url(&hash) == text).then_some(hash)
}

/// The default number of nested objects and arrays [`parse`] accepts,
/// counting the event object itself.
pub const DEFAULT_MAX_NESTING: usize = 128;

/// Decodes one event strictly, refusing duplicate keys and anything else that
/// would let two servers read different events from the same bytes.
///
/// It accepts the default 128 levels of JSON nesting. The error is
/// [`EventError::Invalid`] or [`EventError::TooDeep`]; use
/// [`parse_with_max_nesting`] to raise the local limit. A server implementing
/// MSC4511C MUST choose a limit that covers every event fitting the 65,536-byte
/// event size limit; the default alone is not enough.
///
/// # Errors
///
/// Returns [`EventError::Invalid`] if `raw` is not one JSON object, and
/// [`EventError::TooDeep`] if it is nested beyond the default limit.
pub fn parse(raw: &[u8]) -> Result<Value, EventError> {
    parse_with_max_nesting(raw, DEFAULT_MAX_NESTING)
}

/// Like [`parse`], with a caller-selected maximum number of nested objects and
/// arrays, counting the event object itself. Reaching the limit returns
/// [`EventError::TooDeep`] and defers the event; it never makes the event
/// invalid. MSC4511C sets no maximum nesting depth, so a server implementing it
/// MUST raise this as needed to cover every event that fits the 65,536-byte
/// event size limit.
///
/// # Errors
///
/// Returns [`EventError::Invalid`] if `raw` is not one JSON object, and
/// [`EventError::TooDeep`] if it is nested beyond `max_nesting`.
pub fn parse_with_max_nesting(raw: &[u8], max_nesting: usize) -> Result<Value, EventError> {
    match Value::parse_bytes_strict_with_max_depth(raw, max_nesting) {
        Ok(event @ Value::Object(_)) => Ok(event),
        Ok(_) => Err(EventError::Invalid("not a JSON object")),
        Err(crate::json::Error::DepthLimitExceeded) => Err(EventError::TooDeep),
        Err(crate::json::Error::DuplicateKey) => Err(EventError::Invalid("duplicate key")),
        Err(_) => Err(EventError::Invalid("malformed JSON")),
    }
}

fn string<'a>(event: &'a Value, key: &str, why: &'static str) -> Result<&'a str, EventError> {
    event
        .get(key)
        .and_then(Value::as_str)
        .ok_or(EventError::Invalid(why))
}

fn strings<'a>(event: &'a Value, key: &str, why: &'static str) -> Result<&'a Value, EventError> {
    match event.get(key) {
        Some(list @ Value::Array(items)) if items.iter().all(|item| item.as_str().is_some()) => {
            Ok(list)
        }
        _ => Err(EventError::Invalid(why)),
    }
}

/// Every top-level key that belongs to `other_signed_fields`.
fn other_signed_fields(event: &Object) -> Object {
    event
        .iter()
        .filter(|(key, _)| {
            let key: &str = key.as_ref();
            !COMMITTED.contains(&key) && !UNCOMMITTED.contains(&key)
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

/// Returns the seven header leaves of an event, for use with [`merkle::root`]
/// and [`merkle::leaf_path`]. A field that the event does not have is `null`.
///
/// # Errors
///
/// Returns [`EventError`] if a header field is missing or has the wrong type.
pub fn header_fields(event: &Value) -> Result<[Field; 7], EventError> {
    let event_type = string(event, "type", "type is not a string")?;
    let (localpart, domain) = string(event, "sender", "sender is not a string")?
        .strip_prefix('@')
        .and_then(|rest| rest.split_once(':'))
        .filter(|(_, domain)| !domain.is_empty())
        .ok_or(EventError::Invalid("sender is not a user ID"))?;
    let timestamp = event
        .get("origin_server_ts")
        .and_then(Value::as_i64)
        .filter(|ts| ts.unsigned_abs() <= MAX_SAFE_JSON_INTEGER)
        .ok_or(EventError::Invalid("origin_server_ts is not an integer"))?;

    let room_id = if event_type == M_ROOM_CREATE {
        if event.get("room_id").is_some() {
            return Err(EventError::Invalid("a create event has no room_id"));
        }
        Value::Null
    } else {
        Value::from(string(event, "room_id", "room_id is not a string")?)
    };
    let state_key = match event.get("state_key") {
        None => Value::Null,
        Some(Value::String(key)) => Value::from(key.as_str()),
        Some(_) => return Err(EventError::Invalid("state_key is not a string")),
    };
    let redacts = event
        .get("content")
        .filter(|_| event_type == M_ROOM_REDACTION)
        .and_then(|content| content.get("redacts"))
        .and_then(Value::as_str)
        .map_or(Value::Null, Value::from);
    Ok([
        Field::new("origin_server_ts", Value::from(timestamp)),
        Field::new("redacts", redacts),
        Field::new("room_id", room_id),
        Field::new("sender_domain", Value::from(domain)),
        Field::new("sender_localpart", Value::from(localpart)),
        Field::new("state_key", state_key),
        Field::new("type", Value::from(event_type)),
    ])
}

/// Returns a header leaf's path to `event_header_root`, along with that root.
///
/// # Errors
///
/// Returns [`EventError`] if the event's header is invalid or `name` is not one
/// of its seven leaves.
pub fn header_path(event: &Value, name: &str) -> Result<(Vec<ProofStep>, Hash), EventError> {
    merkle::leaf_path(&header_fields(event)?, name)
        .map_err(|_| EventError::Invalid("no such header field"))
}

/// Reads `redacted_hashes` as `(redactable_content, other_signed_fields)`.
fn carried_hashes(carried: &Value) -> Result<(Hash, Hash), EventError> {
    let read = |name| {
        carried
            .get(name)
            .and_then(Value::as_str)
            .and_then(decode_hash)
    };
    match (
        carried.as_object().map(Object::len),
        read("redactable_content"),
        read("other_signed_fields"),
    ) {
        (Some(2), Some(redactable), Some(other)) => Ok((redactable, other)),
        _ => Err(EventError::Invalid("malformed redacted_hashes")),
    }
}

/// Checks an event's format and derives its hashes and event ID. `event` is a
/// full event or one in its redacted form, as decoded by [`parse`].
///
/// # Errors
///
/// Returns [`EventError::Invalid`] if the event breaks a format rule.
pub fn commit(event: &Value) -> Result<EventCommitments, EventError> {
    let Value::Object(object) = event else {
        return Err(EventError::Invalid("not a JSON object"));
    };
    let header = header_fields(event)?;
    let Some(content @ Value::Object(_)) = event.get("content") else {
        return Err(EventError::Invalid("content is not an object"));
    };
    let depth = event
        .get("depth")
        .and_then(Value::as_u64)
        .filter(|depth| (1..=MAX_SAFE_JSON_INTEGER).contains(depth))
        .ok_or(EventError::Invalid("depth is not an integer in range"))?;
    let prev_events = strings(event, "prev_events", "prev_events is not a list of strings")?;
    let auth_events = strings(event, "auth_events", "auth_events is not a list of strings")?;
    let causal_set: CausalSetCommitment = merkle::parse_causal_set_commitment(
        event
            .get("causal_set")
            .ok_or(EventError::Invalid("causal_set is missing"))?,
    )?;

    let event_type = string(event, "type", "type is not a string")?;
    let (redacted, redactable) =
        crate::split_redaction_content(content, event_type, REDACTION_VERSION);
    let other = other_signed_fields(object);
    let (redactable_content_hash, other_signed_fields_hash) = match event.get("redacted_hashes") {
        Some(carried) => {
            if redactable.as_object().is_none_or(|rest| !rest.is_empty()) || !other.is_empty() {
                return Err(EventError::Invalid(
                    "a redacted event carries fields that redaction removes",
                ));
            }
            carried_hashes(carried)?
        }
        None => (
            merkle::redactable_content_hash(&redactable)?,
            merkle::component_hash("other_signed_fields", &Value::Object(other))?,
        ),
    };

    let redacted_content_hash = merkle::redacted_content_hash(&redacted)?;
    let content_hash = merkle::content_hash(redacted_content_hash, redactable_content_hash);
    let event_header_root = merkle::root(&header)?;
    let prev_events_hash = merkle::component_hash("prev_events", prev_events)?;
    let auth_events_hash = merkle::component_hash("auth_events", auth_events)?;
    let event_root = merkle::event_root_v1(&EventRootV1Parts {
        depth,
        prev_events_hash: merkle::PrevEventsHash(prev_events_hash),
        auth_events_hash: merkle::AuthEventsHash(auth_events_hash),
        causal_set,
        event_header_root: merkle::EventHeaderRoot(event_header_root),
        content_hash,
        other_signed_fields_hash: merkle::OtherSignedFieldsHash(other_signed_fields_hash),
    });
    let room_id = match event.get("room_id") {
        Some(room_id) => room_id.as_str().unwrap_or_default().to_string(),
        None => merkle::create_room_id_from_event_root(event_root),
    };
    let structure =
        merkle::struct_hashes_v1(depth, merkle::PrevEventsHash(prev_events_hash), causal_set);
    Ok(EventCommitments {
        prev_dag: structure.prev_dag,
        causal: structure.causal,
        struct_root: structure.struct_root,
        event_header_root,
        prev_events_hash,
        auth_events_hash,
        other_signed_fields_hash,
        redacted_content_hash,
        redactable_content_hash,
        content_hash: content_hash.0,
        body_root: merkle::body_root(
            auth_events_hash,
            event_header_root,
            content_hash.0,
            other_signed_fields_hash,
        ),
        event_root,
        depth,
        causal_set_root: causal_set.root,
        causal_set_count: causal_set.count,
        room_id,
    })
}

/// Returns the redacted form of an event. It has the same event ID, and carries
/// the hashes of what was removed. An event that is already redacted only loses
/// its `unsigned` data.
///
/// # Errors
///
/// Returns [`EventError::Invalid`] if the event breaks a format rule.
pub fn redact(event: &Value) -> Result<Value, EventError> {
    let commitments = commit(event)?;
    let mut out = Object::new();
    for (key, value) in event.as_object().into_iter().flat_map(Object::iter) {
        let name: &str = key.as_ref();
        if COMMITTED.contains(&name) || name == "signatures" || name == "redacted_hashes" {
            out.insert(key.clone(), value.clone());
        }
    }
    if event.get("redacted_hashes").is_none() {
        let null = Value::Null;
        let content = event.get("content").unwrap_or(&null);
        let event_type = string(event, "type", "type is not a string")?;
        let kept = crate::split_redaction_content(content, event_type, REDACTION_VERSION).0;
        out.insert("content".into(), kept);
        let mut carried = Object::new();
        for (name, hash) in [
            ("redactable_content", &commitments.redactable_content_hash),
            ("other_signed_fields", &commitments.other_signed_fields_hash),
        ] {
            carried.insert(name.into(), Value::from(b64url(hash)));
        }
        out.insert("redacted_hashes".into(), Value::Object(carried));
    }
    Ok(Value::Object(out))
}
