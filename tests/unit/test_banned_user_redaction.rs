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
//!   `membership`, so a redaction cannot change who is joined.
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

/// A banned user with no redact power cannot use the same path on someone
/// else's membership event; only the same-sender exception makes it apply.
#[test]
fn banned_user_cannot_redact_another_users_membership() {
    let after_ban = state_with_bob("ban", ADMIN);
    let mut other = redaction();
    other.event_id = "$mallory_redact".to_owned();
    other.sender = MALLORY.to_owned();
    let mut batch = vec![target_member(), other];
    let report = apply_authorized_redactions(&mut batch, &after_ban, StateResVersion::V2_1, "12");
    assert!(
        report
            .skipped_unauthorized
            .contains(&("$mallory_redact".to_owned(), "$old_member".to_owned())),
        "an unrelated PL-0 sender must not strip the membership: {report:?}"
    );
    let target = batch
        .iter()
        .find(|e| e.event_id == "$old_member")
        .expect("target present");
    assert!(
        target.content.get("displayname").is_some(),
        "the unauthorized redaction leaves the profile intact"
    );
}
