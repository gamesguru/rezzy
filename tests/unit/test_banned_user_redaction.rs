//! A banned user's `m.room.redaction` (Room v12).
//!
//! Pins what rezzy does when a user who is banned *in the current state*
//! authors a redaction of a membership event, and what a pre-ban fork can and
//! cannot do:
//!
//! * Against a state where the author is banned, `check_auth` rejects the
//!   redaction (the sender must be joined).
//! * Against the pre-ban state the author cites, the same redaction passes
//!   auth. So the only way to get a valid redaction from a currently banned
//!   user is a fork rooted before the ban.
//! * On the receiving server `validate_forward_extremity` therefore returns
//!   `SoftFailed`, not `Rejected`: the event stays in the DAG as a resolution
//!   candidate (see `SoftFail.lean`) but is not accepted as a forward
//!   extremity.
//! * Redacting an `m.room.member` event strips profile data but keeps
//!   `membership`, so a redaction cannot change who is joined. Room v11+ also
//!   keeps the `join_authorised_via_users_server` and
//!   `third_party_invite.signed` identity bindings; v10 keeps only the former
//!   and pre-v9 keeps neither.
//!
//! * The spec's v3+ "handling redactions" rule applies when the redaction
//!   sender's domain matches the target sender's domain (or the redactor meets
//!   `redact`), not only when the sender is identical. Both cases are pinned
//!   below.
//!
//! These tests measure rezzy's behaviour; they do not formalize the result.

use crate::test_lib::make_event;
use rezzy::auth::{
    apply_authorized_redactions, apply_authorized_redactions_with_state_at, check_auth,
    validate_forward_extremity, ForwardExtremityResult, RoomState,
};
use rezzy::basespec::rezzy_types::split_redaction_content;
use rezzy::json;
use rezzy::*;

const ADMIN: &str = "@admin:example.com";
const BOB: &str = "@bob:example.com";
// Same homeserver as Bob: the spec's v3+ redaction application rule applies a
// same-domain peer's redaction even without the `redact` power level.
const MALLORY: &str = "@mallory:example.com";

fn put(state: &mut RoomState, event: LeanEvent) {
    state.insert(
        (
            event.event_type.clone(),
            event.state_key.clone().unwrap_or_default(),
        ),
        event,
    );
}

fn member(id: &str, target: &str, sender: &str, membership: &str) -> LeanEvent {
    make_event(
        id,
        "m.room.member",
        Some(target),
        sender,
        json!({"membership": membership}),
    )
}

/// Base state: creator joined, Bob's membership supplied by the caller.
fn state_with_bob(membership: &str, sender: &str) -> RoomState {
    let mut state = RoomState::new();
    put(
        &mut state,
        make_event(
            "$create",
            "m.room.create",
            Some(""),
            ADMIN,
            json!({"room_version": "12"}),
        ),
    );
    put(&mut state, member("$admin_join", ADMIN, ADMIN, "join"));
    put(&mut state, member("$bob_m", BOB, sender, membership));
    state
}

fn redaction() -> LeanEvent {
    make_event(
        "$redact",
        "m.room.redaction",
        None,
        BOB,
        json!({"redacts": "$old_member"}),
    )
}

#[test]
fn banned_author_redaction_is_rejected_by_auth() {
    let banned = state_with_bob("ban", ADMIN);
    assert!(
        check_auth(&redaction(), &banned, StateResVersion::V2_1, None).is_err(),
        "a sender banned in the auth state cannot author a redaction"
    );
}

#[test]
fn pre_ban_fork_redaction_passes_auth_but_soft_fails_on_current_state() {
    let before_ban = state_with_bob("join", BOB);
    let after_ban = state_with_bob("ban", ADMIN);
    let event = redaction();
    assert!(
        check_auth(&event, &before_ban, StateResVersion::V2_1, None).is_ok(),
        "the redaction is authorized against the pre-ban state it cites"
    );
    assert!(
        matches!(
            validate_forward_extremity(
                &event,
                &before_ban,
                &after_ban,
                StateResVersion::V2_1,
                None
            ),
            ForwardExtremityResult::SoftFailed(_)
        ),
        "against the current (banned) state the redaction is soft-failed, not rejected"
    );
}

#[test]
fn redacting_a_member_event_keeps_membership() {
    let content = json!({
        "membership": "join",
        "displayname": "Bob",
        "avatar_url": "mxc://example.com/a",
    });
    let (kept, _rest) = split_redaction_content(&content, "m.room.member", "12");
    assert_eq!(kept.get("membership"), Some(&json!("join")));
    assert!(
        kept.get("displayname").is_none(),
        "profile data is stripped"
    );
    assert!(kept.get("avatar_url").is_none(), "profile data is stripped");
}

/// Redacting a ban event strips non-allowlisted content such as `reason` but
/// cannot turn the ban into a different membership. This is the same-domain
/// peer edge case in prose: a peer on the target's homeserver may redact the
/// event, and `membership: "ban"` survives.
#[test]
fn redacting_a_ban_event_strips_reason_but_keeps_ban() {
    let content = json!({
        "membership": "ban",
        "reason": "spam",
        "displayname": "Bob",
        "avatar_url": "mxc://example.com/bob",
    });
    let (kept, _rest) = split_redaction_content(&content, "m.room.member", "12");
    assert_eq!(
        kept.get("membership"),
        Some(&json!("ban")),
        "the ban itself survives the redaction"
    );
    assert!(kept.get("reason").is_none(), "reason is stripped");
    assert!(
        kept.get("displayname").is_none(),
        "profile data is stripped"
    );
    assert!(kept.get("avatar_url").is_none(), "profile data is stripped");
}

/// The membership event that Bob's redaction targets, with profile fields.
fn target_member() -> LeanEvent {
    make_event(
        "$old_member",
        "m.room.member",
        Some(BOB),
        BOB,
        json!({
            "membership": "join",
            "displayname": "Bob",
            "avatar_url": "mxc://example.com/bob",
        }),
    )
}

/// Applying the pre-ban redaction against its event-time state strips the
/// profile fields through the real application path, not just the content
/// splitter, and leaves the membership identity pairing intact.
#[test]
fn preban_redaction_application_strips_profile_only() {
    let before_ban = state_with_bob("join", BOB);
    let mut batch = vec![target_member(), redaction()];
    let report = apply_authorized_redactions_with_state_at(
        &mut batch,
        |_| Some(&before_ban),
        StateResVersion::V2_1,
        "12",
    );
    assert!(
        report
            .applied
            .contains(&("$redact".to_owned(), "$old_member".to_owned())),
        "the pre-ban self-redaction must be applied: {report:?}"
    );
    let target = batch
        .iter()
        .find(|e| e.event_id == "$old_member")
        .expect("target present");
    assert_eq!(
        target.content.get("membership"),
        Some(&json!("join")),
        "the membership value survives"
    );
    assert!(
        target.content.get("displayname").is_none(),
        "the display name is stripped"
    );
    assert!(
        target.content.get("avatar_url").is_none(),
        "the avatar URL is stripped"
    );
    assert_eq!(target.sender, BOB);
    assert_eq!(target.state_key.as_deref(), Some(BOB));
}

/// Application is about the target's sender or the redact power, not the
/// redactor's current membership: the same valid redaction still applies
/// against the post-ban snapshot.
#[test]
fn application_does_not_recheck_membership() {
    let after_ban = state_with_bob("ban", ADMIN);
    let mut batch = vec![target_member(), redaction()];
    let report = apply_authorized_redactions(&mut batch, &after_ban, StateResVersion::V2_1, "12");
    assert!(
        report
            .applied
            .contains(&("$redact".to_owned(), "$old_member".to_owned())),
        "application does not revisit membership: {report:?}"
    );
}

/// A same-domain peer with no redact power can apply a redaction under the
/// spec's v3+ handling rule, even though the redactor is not the target's
/// sender and has no power level.
#[test]
fn same_domain_peer_can_redact_another_users_membership() {
    let mut after_ban = state_with_bob("ban", ADMIN);
    put(
        &mut after_ban,
        member("$mallory_join", MALLORY, MALLORY, "join"),
    );
    let mut other = redaction();
    other.event_id = "$mallory_redact".to_owned();
    other.sender = MALLORY.to_owned();
    assert!(
        check_auth(&other, &after_ban, StateResVersion::V2_1, None).is_ok(),
        "the same-domain redactor must still be joined and pass event auth"
    );
    let mut batch = vec![target_member(), other];
    let report = apply_authorized_redactions(&mut batch, &after_ban, StateResVersion::V2_1, "12");
    assert!(
        report
            .applied
            .contains(&("$mallory_redact".to_owned(), "$old_member".to_owned())),
        "the sender's domain matches the target sender's domain: {report:?}"
    );
    let target = batch
        .iter()
        .find(|e| e.event_id == "$old_member")
        .expect("target present");
    assert!(target.content.get("displayname").is_none());
}

#[test]
fn rejected_same_domain_redaction_is_not_applied() {
    let mut after_ban = state_with_bob("ban", ADMIN);
    put(
        &mut after_ban,
        member("$mallory_join", MALLORY, MALLORY, "join"),
    );
    let mut rejected = redaction();
    rejected.event_id = "$mallory_rejected_redact".to_owned();
    rejected.sender = MALLORY.to_owned();
    rejected.rejected = true;
    let mut batch = vec![target_member(), rejected];
    let report = apply_authorized_redactions(&mut batch, &after_ban, StateResVersion::V2_1, "12");
    assert_eq!(report.applied, Vec::new());
    let target = batch
        .iter()
        .find(|event| event.event_id == "$old_member")
        .expect("target present");
    assert!(target.content.get("displayname").is_some());
}

/// The same-domain branch is an exception, not a general one: a cross-domain
/// sender without the `redact` power remains unauthorized.
#[test]
fn cross_domain_peer_without_redact_power_cannot_redact() {
    let after_ban = state_with_bob("ban", ADMIN);
    let mut other = redaction();
    other.event_id = "$mallory_redact".to_owned();
    other.sender = "@mallory:elsewhere.com".to_owned();
    let mut batch = vec![target_member(), other];
    let report = apply_authorized_redactions(&mut batch, &after_ban, StateResVersion::V2_1, "12");
    assert!(report
        .skipped_unauthorized
        .contains(&("$mallory_redact".to_owned(), "$old_member".to_owned())));
    let target = batch
        .iter()
        .find(|e| e.event_id == "$old_member")
        .expect("target present");
    assert!(target.content.get("displayname").is_some());
}

#[test]
fn member_redaction_preserves_3pid_fields_only_in_v11_plus() {
    let content = json!({
        "membership": "join",
        "join_authorised_via_users_server": "@moderator:example.com",
        "third_party_invite": {
            "signed": {"mxid": BOB, "token": "invite-token"},
            "displayname": "stripped"
        }
    });
    let (v10, _) = split_redaction_content(&content, "m.room.member", "10");
    let (v12, _) = split_redaction_content(&content, "m.room.member", "12");

    assert_eq!(v10.get("membership"), Some(&json!("join")));
    assert!(v10.get("join_authorised_via_users_server").is_some());
    assert!(v10.get("third_party_invite").is_none());

    assert_eq!(v12.get("membership"), Some(&json!("join")));
    assert!(v12.get("join_authorised_via_users_server").is_some());
    assert_eq!(
        v12.pointer("/third_party_invite/signed"),
        content.pointer("/third_party_invite/signed")
    );
    assert!(v12.pointer("/third_party_invite/displayname").is_none());
}
