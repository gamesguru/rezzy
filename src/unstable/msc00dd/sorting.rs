//! **Unstable:** epoch-aware mainline walk for the `MSC00DD` harness.
//!
//! Enable with `unstable-msc00dd`. This mirrors the production
//! `compute_closest_mainline_positions` and `mainline_sort` order, but adds the
//! two lineage rules:
//!
//! - inherited events clamp to virtual position `-1` and are applied before
//!   every native event;
//! - the walk stops at the mainline floor (`$pl_old` or `$create_new`) instead
//!   of following the floor's outbound `auth_events` into predecessor epochs.
//!
//! The functions are not called by [`crate::resolve`] yet. They are the
//! standalone reference the production hook should match.

use alloc::string::String;
use alloc::vec::Vec;
use core::cmp::Ordering;
use core::hash::BuildHasher;

use crate::basespec::event_types::M_ROOM_POWER_LEVELS;
use crate::basespec::rezzy_types::LeanEvent;
use crate::unstable::msc00dd::epoch::{EpochDominance, INHERITED_MAINLINE_POSITION};
use crate::{FastSet, HashMap};

/// Returns an event's epoch-aware mainline position.
///
/// Inherited events are pinned to `-1`. Native events follow only their
/// power-level auth edge, stop as soon as they reach a mainline event, and
/// clamp to `mainline.len()` when no mainline ancestor is reachable.
#[must_use]
pub fn mainline_position<S: BuildHasher>(
    view: &EpochDominance<'_>,
    event: &LeanEvent,
    mainline: &[String],
    auth_context: &HashMap<String, LeanEvent, S>,
) -> i64 {
    if view.is_inherited(event) {
        return INHERITED_MAINLINE_POSITION;
    }

    let floor = mainline.first().map(String::as_str);
    let mut stack: Vec<&String> = event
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

    while let Some(id) = stack.pop() {
        if !visited.insert(id.as_str()) {
            continue;
        }
        if let Some(index) = mainline.iter().position(|candidate| candidate == id) {
            // Halt at the floor: never follow its outbound auth chain into an
            // older predecessor epoch.
            if floor == Some(id.as_str()) {
                return 0;
            }
            return i64::try_from(index).unwrap_or(i64::MAX);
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
                stack.push(parent);
            }
        }
    }

    i64::try_from(mainline.len()).unwrap_or(i64::MAX)
}

/// Sorts non-power events under epoch dominance.
///
/// The order matches [`crate::resolve::sorting::mainline_sort`] for same-epoch
/// events: farther mainline first, then earlier timestamp, then event ID. An
/// inherited event is applied before every native event, so a native conflict
/// on the same state key overwrites it regardless of timestamps.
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
            PL_OLD.to_string(),
            "$pl-native:example.org".to_string(),
            "$pl-native-2:example.org".to_string(),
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
            0
        );
        assert_eq!(
            mainline_position(&view, &second, &mainline, &auth_context),
            1
        );
        assert_eq!(
            mainline_position(&view, &third, &mainline, &auth_context),
            2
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
