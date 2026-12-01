//! **Unstable:** epoch-aware mainline walk for the `MSC00DD` harness.
//!
//! Enable with `unstable-msc00dd`. This mirrors the production
//! `compute_closest_mainline_positions` and `mainline_sort` order, but adds the
//! two lineage rules:
//!
//! - inherited events sort before every native event;
//! - the walk stops at the mainline floor (`$pl_old` or `$create_new`) instead
//!   of following the floor's outbound `auth_events` into predecessor epochs.
//!
//! The `mainline` slice uses the production orientation: index `0` is the
//! resolved/latest power-level event and the last entry is the oldest, which is
//! the floor. Descending index order therefore applies older events first and
//! lets the newest (smallest index) win the state key.
//!
//! The functions are not called by [`crate::resolve`] yet. They are the
//! standalone reference the production hook should match.

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::hash::BuildHasher;

use crate::basespec::event_types::M_ROOM_POWER_LEVELS;
use crate::basespec::rezzy_types::LeanEvent;
use crate::unstable::msc00dd::epoch::EpochDominance;
use crate::{FastSet, HashMap};

fn index_to_position(index: usize) -> i64 {
    i64::try_from(index).unwrap_or(i64::MAX)
}

fn inherited_position(mainline_len: usize) -> i64 {
    index_to_position(mainline_len).saturating_add(1)
}

/// Returns an event's epoch-aware mainline position.
///
/// Inherited events are placed past the oldest mainline entry so they sort
/// before every native event. Native events follow only power-level auth
/// edges, stop at the first mainline nodes they reach, and return the closest
/// (smallest) index. When no mainline ancestor is reachable they clamp to
/// `mainline.len()`, matching the production sorter.
#[must_use]
pub fn mainline_position<S: BuildHasher>(
    view: &EpochDominance<'_>,
    event: &LeanEvent,
    mainline: &[String],
    auth_context: &HashMap<String, LeanEvent, S>,
) -> i64 {
    if view.is_inherited(event) {
        return inherited_position(mainline.len());
    }

    let mut queue: VecDeque<&String> = event
        .auth_events
        .iter()
        .filter(|id| {
            mainline.iter().any(|candidate| candidate == *id)
                || auth_context
                    .get(*id)
                    .is_some_and(|parent| parent.event_type == M_ROOM_POWER_LEVELS)
        })
        .collect();
    let mut visited = FastSet::default();
    let mut closest: Option<usize> = None;

    while let Some(id) = queue.pop_front() {
        if !visited.insert(id.as_str()) {
            continue;
        }
        if let Some(index) = mainline.iter().position(|candidate| candidate == id) {
            closest = Some(closest.map_or(index, |current| current.min(index)));
            // Never follow a mainline node, especially the floor, into an older
            // predecessor auth chain.
            continue;
        }
        let Some(auth_event) = auth_context.get(id) else {
            continue;
        };
        for parent in &auth_event.auth_events {
            let on_mainline = mainline.iter().any(|candidate| candidate == parent);
            let is_power = auth_context
                .get(parent)
                .is_some_and(|event| event.event_type == M_ROOM_POWER_LEVELS);
            if on_mainline || is_power {
                queue.push_back(parent);
            }
        }
    }

    closest.map_or_else(|| index_to_position(mainline.len()), index_to_position)
}

/// Sorts non-power events under epoch dominance.
///
/// The order matches [`crate::resolve::sorting::mainline_sort`] for same-epoch
/// events: farther (larger index) first, then earlier timestamp, then event ID.
/// An inherited event is applied before every native event, so a native
/// conflict on the same state key overwrites it regardless of timestamps.
pub fn mainline_sort<S: BuildHasher>(
    view: &EpochDominance<'_>,
    events: &mut [&LeanEvent],
    mainline: &[String],
    auth_context: &HashMap<String, LeanEvent, S>,
) {
    let mut decorated: Vec<(&LeanEvent, i64, bool)> = events
        .iter()
        .map(|&event| {
            (
                event,
                mainline_position(view, event, mainline, auth_context),
                view.is_native(event),
            )
        })
        .collect();

    decorated.sort_by(
        |(left, left_pos, left_native), (right, right_pos, right_native)| {
            match left_native.cmp(right_native) {
                // `false` (inherited) is applied before `true` (native).
                Ordering::Equal => match right_pos.cmp(left_pos) {
                    Ordering::Equal => match left.origin_server_ts.cmp(&right.origin_server_ts) {
                        Ordering::Equal => left.event_id.cmp(&right.event_id),
                        order => order,
                    },
                    order => order,
                },
                order => order,
            }
        },
    );

    for (index, (event, _, _)) in decorated.into_iter().enumerate() {
        events[index] = event;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::basespec::event_types::{M_ROOM_MEMBER, M_ROOM_TOPIC};
    use crate::RoomId;
    use alloc::string::ToString;
    use alloc::vec;

    const CURRENT: &str = "!epoch2:example.org";
    const EPOCH0: &str = "!epoch0:example.org";
    const PL_OLD: &str = "$pl-old:example.org";
    const PL_ANCIENT: &str = "$pl-ancient:example.org";
    const JOIN_EPOCH0: &str = "$join-epoch0:example.org";

    fn event(id: &str, event_type: &str, room_id: &str, ts: u64, auth: &[&str]) -> LeanEvent {
        LeanEvent {
            event_id: id.to_string(),
            event_type: event_type.to_string(),
            state_key: Some(String::new()),
            sender: "@alice:example.org".to_string(),
            origin_server_ts: ts,
            auth_events: auth.iter().map(|id| (*id).to_string()).collect(),
            room_id: Some(RoomId::new(room_id)),
            ..Default::default()
        }
    }

    fn view<'a>(committed: &'a [crate::unstable::msc00dd::StateEntry<'a>]) -> EpochDominance<'a> {
        EpochDominance::new(
            CURRENT,
            crate::unstable::msc00dd::epoch::MainlineFloor::new(PL_OLD, &[]),
            committed,
        )
    }

    #[test]
    fn floor_halts_before_predecessor_auth_chain() {
        let mut auth_context: HashMap<String, LeanEvent> = HashMap::default();
        auth_context.insert(
            PL_OLD.to_string(),
            event(PL_OLD, M_ROOM_POWER_LEVELS, EPOCH0, 1, &[PL_ANCIENT]),
        );
        auth_context.insert(
            PL_ANCIENT.to_string(),
            event(PL_ANCIENT, M_ROOM_POWER_LEVELS, EPOCH0, 0, &[]),
        );
        let mainline = vec![PL_OLD.to_string()];
        let view = view(&[]);
        let native = event("$topic:example.org", M_ROOM_TOPIC, CURRENT, 5, &[PL_OLD]);

        assert_eq!(
            mainline_position(&view, &native, &mainline, &auth_context),
            0
        );
    }

    #[test]
    fn native_positions_follow_native_power_levels() {
        let mut auth_context: HashMap<String, LeanEvent> = HashMap::default();
        auth_context.insert(
            PL_OLD.to_string(),
            event(PL_OLD, M_ROOM_POWER_LEVELS, EPOCH0, 1, &[]),
        );
        auth_context.insert(
            "$pl-native:example.org".to_string(),
            event(
                "$pl-native:example.org",
                M_ROOM_POWER_LEVELS,
                CURRENT,
                2,
                &[PL_OLD],
            ),
        );
        auth_context.insert(
            "$pl-native-2:example.org".to_string(),
            event(
                "$pl-native-2:example.org",
                M_ROOM_POWER_LEVELS,
                CURRENT,
                3,
                &["$pl-native:example.org"],
            ),
        );
        let mainline = vec![
            "$pl-native-2:example.org".to_string(),
            "$pl-native:example.org".to_string(),
            PL_OLD.to_string(),
        ];
        let view = view(&[]);

        let first = event("$topic-1:example.org", M_ROOM_TOPIC, CURRENT, 5, &[PL_OLD]);
        let second = event(
            "$topic-2:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            6,
            &["$pl-native:example.org"],
        );
        let third = event(
            "$topic-3:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            7,
            &["$pl-native-2:example.org"],
        );

        assert_eq!(
            mainline_position(&view, &first, &mainline, &auth_context),
            2
        );
        assert_eq!(
            mainline_position(&view, &second, &mainline, &auth_context),
            1
        );
        assert_eq!(
            mainline_position(&view, &third, &mainline, &auth_context),
            0
        );
    }

    #[test]
    fn inherited_events_sort_before_native_events() {
        let mut auth_context: HashMap<String, LeanEvent> = HashMap::default();
        auth_context.insert(
            PL_OLD.to_string(),
            event(PL_OLD, M_ROOM_POWER_LEVELS, EPOCH0, 1, &[]),
        );
        let mainline = vec![PL_OLD.to_string()];
        let view = view(&[]);
        let inherited_join = event(JOIN_EPOCH0, M_ROOM_MEMBER, EPOCH0, u64::MAX, &[PL_OLD]);
        let native_ban = event("$ban:example.org", M_ROOM_MEMBER, CURRENT, 0, &[PL_OLD]);
        let mut events = vec![&native_ban, &inherited_join];

        mainline_sort(&view, &mut events, &mainline, &auth_context);

        assert_eq!(events[0].event_id, JOIN_EPOCH0);
        assert_eq!(events[1].event_id, "$ban:example.org");
    }

    #[test]
    fn same_epoch_events_keep_existing_order() {
        let mut auth_context: HashMap<String, LeanEvent> = HashMap::default();
        auth_context.insert(
            PL_OLD.to_string(),
            event(PL_OLD, M_ROOM_POWER_LEVELS, EPOCH0, 1, &[]),
        );
        let mainline = vec![PL_OLD.to_string()];
        let view = view(&[]);
        let earlier = event(
            "$topic-earlier:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            10,
            &[PL_OLD],
        );
        let later = event(
            "$topic-later:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            20,
            &[PL_OLD],
        );
        let mut events = vec![&later, &earlier];

        mainline_sort(&view, &mut events, &mainline, &auth_context);

        assert_eq!(events[0].event_id, "$topic-earlier:example.org");
        assert_eq!(events[1].event_id, "$topic-later:example.org");
    }

    fn power_chain_context() -> HashMap<String, LeanEvent> {
        let mut auth_context: HashMap<String, LeanEvent> = HashMap::default();
        auth_context.insert(
            PL_OLD.to_string(),
            event(PL_OLD, M_ROOM_POWER_LEVELS, EPOCH0, 1, &[]),
        );
        auth_context.insert(
            "$pl-native:example.org".to_string(),
            event(
                "$pl-native:example.org",
                M_ROOM_POWER_LEVELS,
                CURRENT,
                2,
                &[PL_OLD],
            ),
        );
        auth_context.insert(
            "$pl-native-2:example.org".to_string(),
            event(
                "$pl-native-2:example.org",
                M_ROOM_POWER_LEVELS,
                CURRENT,
                3,
                &["$pl-native:example.org"],
            ),
        );
        auth_context
    }

    fn tip_first_mainline() -> Vec<String> {
        vec![
            "$pl-native-2:example.org".to_string(),
            "$pl-native:example.org".to_string(),
            PL_OLD.to_string(),
        ]
    }

    #[test]
    fn newer_tip_event_wins_regardless_of_timestamp() {
        let mut auth_context = power_chain_context();
        let mainline = tip_first_mainline();
        let view = view(&[]);
        let newer = event(
            "$topic-newer:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            u64::MAX,
            &["$pl-native-2:example.org"],
        );
        let older = event(
            "$topic-older:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            0,
            &["$pl-native:example.org"],
        );
        auth_context.insert(newer.event_id.clone(), newer.clone());
        auth_context.insert(older.event_id.clone(), older.clone());
        let mut events = vec![&newer, &older];

        mainline_sort(&view, &mut events, &mainline, &auth_context);

        // `older` is farther from the tip (position 1), so it is applied first
        // and `newer` (position 0), not its timestamp, decides the winner.
        assert_eq!(events[0].event_id, "$topic-older:example.org");
        assert_eq!(events[1].event_id, "$topic-newer:example.org");
    }

    #[test]
    fn same_epoch_order_matches_the_production_sorter() {
        let mut auth_context = power_chain_context();
        let mainline = tip_first_mainline();
        let view = view(&[]);
        let tie_a = event("$topic-a:example.org", M_ROOM_TOPIC, CURRENT, 10, &[PL_OLD]);
        let tie_b = event(
            "$topic-b:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            10,
            &["$pl-native:example.org"],
        );
        let newest = event(
            "$topic-c:example.org",
            M_ROOM_TOPIC,
            CURRENT,
            5,
            &["$pl-native-2:example.org"],
        );
        auth_context.insert(tie_a.event_id.clone(), tie_a.clone());
        auth_context.insert(tie_b.event_id.clone(), tie_b.clone());
        auth_context.insert(newest.event_id.clone(), newest.clone());

        let mut ours = vec![&tie_a, &tie_b, &newest];
        let mut production = vec![&tie_a, &tie_b, &newest];
        mainline_sort(&view, &mut ours, &mainline, &auth_context);
        crate::resolve::sorting::mainline_sort(
            &mut production,
            &mainline,
            &auth_context,
            crate::basespec::rezzy_types::StateResVersion::V2,
        );

        let ours: Vec<_> = ours.iter().map(|event| event.event_id.as_str()).collect();
        let production: Vec<_> = production
            .iter()
            .map(|event| event.event_id.as_str())
            .collect();
        assert_eq!(ours, production);
    }

    #[test]
    fn missing_mainline_ancestor_clamps_to_end() {
        let auth_context: HashMap<String, LeanEvent> = HashMap::default();
        let mainline = vec![PL_OLD.to_string()];
        let view = view(&[]);
        let orphan = event("$topic:example.org", M_ROOM_TOPIC, CURRENT, 5, &[]);

        assert_eq!(
            mainline_position(&view, &orphan, &mainline, &auth_context),
            1
        );
    }
}
