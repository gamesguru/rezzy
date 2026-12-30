//! Merges that `rezzy` once resolved differently from state resolution v2.1
//! (MSC4297).
//!
//! Each fixture is a small, complete room v12 history that forks and merges at
//! `$end`. The expected results are what Synapse's v2.1 resolver returns.

use crate::utils;
use rezzy::basespec::event_types::EventType;
use rezzy::StateResVersion;

/// The event that holds `(event_type, state_key)` after the merge at `$end`.
fn merged(fixture: &str, event_type: &str, state_key: &str) -> Option<String> {
    let events = utils::load_jsonl_fixture(&format!("tests/fixtures/state_resolution/{fixture}"));
    rezzy::compute_state_at("$end", &events, StateResVersion::V2_1, &String::new())
        .expect("the fixture has an `$end` event")
        .remove(&(EventType::from(event_type), state_key.to_string()))
}

/// Alice's second join lies on the auth path between Carol's invite rule and
/// Alice's own, so it is in the conflicted subgraph. It shows that Alice's rule
/// came after Carol's, so Alice's is replayed last and wins.
/// `resolve_merged_parent_states` previously added only the auth difference, not
/// the subgraph.
#[test]
fn a_merge_replays_the_conflicted_subgraph() {
    assert_eq!(
        merged("subgraph-join-rule.jsonl", "m.room.join_rules", "").as_deref(),
        Some("$rule-invite-alice")
    );
}

/// Alice created the room and left it. Carol then made it invite-only while
/// Alice rejoined on the other branch. Creators skip the join rule only when
/// the create event is the join's sole `prev_events` entry, so under Carol's
/// rule Alice stays out.
#[test]
fn a_creator_cannot_rejoin_an_invite_only_room() {
    assert_eq!(
        merged(
            "creator-rejoins-invite-only-room.jsonl",
            "m.room.member",
            "@alice:x"
        )
        .as_deref(),
        Some("$alice-leaves-alice")
    );
}

/// Neither of Bob's join rules survives the merge. Alice's older public rule is
/// outside the full conflicted set, so nothing puts it back and the room ends
/// up with no join rule. Older code added such ancestral power events.
#[test]
fn a_merge_does_not_restore_an_older_join_rule() {
    assert_eq!(
        merged("ancestral-join-rule.jsonl", "m.room.join_rules", ""),
        None
    );
}

/// Carol set a topic while she had the power to, and Alice demoted her later.
/// Both branches agree on Alice's new power levels, so those are not conflicted
/// and take no part in the replay: Carol's topic is checked against the levels
/// it cites, passes, and wins as the later one. Older code put agreed power
/// levels into the working state before replaying ordinary events.
#[test]
fn a_replayed_topic_is_not_checked_against_later_agreed_power_levels() {
    assert_eq!(
        merged("topic-before-demotion.jsonl", "m.room.topic", "").as_deref(),
        Some("$topic-carol")
    );
}
