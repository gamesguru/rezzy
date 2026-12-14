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
use rezzy::auth::{check_auth, validate_forward_extremity, ForwardExtremityResult, RoomState};
use rezzy::basespec::rezzy_types::split_redaction_content;
use rezzy::json;
use rezzy::*;

const ADMIN: &str = "@admin:example.com";
const BOB: &str = "@bob:example.com";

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
