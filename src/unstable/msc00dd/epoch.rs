//! **Unstable:** `MSC00DD` epoch-dominance model for State Resolution v2.
//!
//! Enable with `unstable-msc00dd`. This is a standalone model of the rules in
//! the carrier proposal, not a change to the production resolver. It pins the
//! two orderings the proposal requires before the room-version plumbing depends
//! on them:
//!
//! - inherited baseline state sits at virtual mainline position `-1`, so a
//!   native event that references the inherited `m.room.power_levels` floor is
//!   strictly later;
//! - non-auth conflicts compare `(is_native_to_current_room, origin_server_ts,
//!   event_id)`, so a future-skewed inherited timestamp cannot beat a native
//!   event.
//!
//! It also models the inbound cross-epoch `auth_events` rule: an inherited auth
//! event is legal when it is not `m.room.create`, `m.room.tombstone`, or
//! `m.room.upgrade`, and its `(type, state_key) -> event_id` is committed in
//! `S_pre`. The event's own `room_id` may be any ancestor epoch, not only the
//! immediate predecessor.

use core::cmp::Ordering;

use crate::basespec::event_types::EventType;
use crate::basespec::rezzy_types::LeanEvent;
use crate::unstable::msc00dd::StateEntry;

/// The `m.room.upgrade` event type, which is excluded from cross-epoch auth.
pub const M_ROOM_UPGRADE: &str = "m.room.upgrade";

/// Virtual mainline position assigned to every inherited baseline event.
pub const INHERITED_MAINLINE_POSITION: i64 = -1;

/// The resolved power-level floor of a successor room.
///
/// Position `0` is the inherited `$pl_old`, or `$create_new` when the
/// predecessor had no power-level event. Native power-level events after the
/// floor occupy positions `1, 2, ...`.
#[derive(Debug, Clone, Copy)]
pub struct MainlineFloor<'a> {
    /// Event ID at position `0`.
    pub floor: &'a str,
    /// Native power-level events after the floor, in mainline order.
    pub native_power_levels: &'a [&'a str],
}

impl<'a> MainlineFloor<'a> {
    /// Builds a mainline floor.
    #[must_use]
    pub const fn new(floor: &'a str, native_power_levels: &'a [&'a str]) -> Self {
        Self {
            floor,
            native_power_levels,
        }
    }

    /// Number of entries in the mainline, including the floor.
    #[must_use]
    pub fn len(&self) -> usize {
        self.native_power_levels.len().saturating_add(1)
    }

    /// Returns whether the mainline has no native power-level events.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Returns the position of a mainline event, if it is on the mainline.
    #[must_use]
    pub fn position_of(&self, event_id: &str) -> Option<i64> {
        if event_id == self.floor {
            return Some(0);
        }
        self.native_power_levels
            .iter()
            .position(|id| *id == event_id)
            .and_then(|index| i64::try_from(index).ok())
            .map(|index| index.saturating_add(1))
    }
}

/// Epoch-dominance view over one successor room.
#[derive(Debug, Clone, Copy)]
pub struct EpochDominance<'a> {
    /// The current epoch's routing identifier.
    pub current_room_id: &'a str,
    /// The resolved mainline floor for this epoch.
    pub mainline: MainlineFloor<'a>,
    /// The committed `S_pre` state entries.
    pub committed: &'a [StateEntry<'a>],
}

impl<'a> EpochDominance<'a> {
    /// Builds an epoch view.
    #[must_use]
    pub const fn new(
        current_room_id: &'a str,
        mainline: MainlineFloor<'a>,
        committed: &'a [StateEntry<'a>],
    ) -> Self {
        Self {
            current_room_id,
            mainline,
            committed,
        }
    }

    /// Returns whether `event` was signed for the current epoch.
    #[must_use]
    pub fn is_native(&self, event: &LeanEvent) -> bool {
        event.room_id.as_deref() == Some(self.current_room_id)
    }

    /// Returns whether `event` is an inherited baseline event.
    #[must_use]
    pub fn is_inherited(&self, event: &LeanEvent) -> bool {
        !self.is_native(event)
    }

    /// Returns the event's virtual mainline position.
    ///
    /// Inherited events are pinned to `-1`. A native event follows only its
    /// power-level auth edge; when no mainline ancestor is found it clamps to
    /// the end of the mainline, matching the production sorter's fallback.
    ///
    /// This standalone model inspects only the event's immediate `auth_events`,
    /// which is enough for the fixed vectors. The production
    /// `get_closest_mainline_event` walk must stop at
    /// [`MainlineFloor::floor`] (`$pl_old` or `$create_new`) and never follow
    /// that event's outbound `auth_events` into predecessor epochs.
    #[must_use]
    pub fn mainline_position(&self, event: &LeanEvent) -> i64 {
        if self.is_inherited(event) {
            return INHERITED_MAINLINE_POSITION;
        }
        event
            .auth_events
            .iter()
            .find_map(|auth| self.mainline.position_of(auth))
            .unwrap_or_else(|| i64::try_from(self.mainline.len()).unwrap_or(i64::MAX))
    }

    /// Orders two non-auth conflicts. The greater value is applied last and
    /// therefore wins for the same state key.
    #[must_use]
    pub fn conflict_order(&self, left: &LeanEvent, right: &LeanEvent) -> Ordering {
        conflict_key(self, left).cmp(&conflict_key(self, right))
    }

    /// Returns the winning event for one non-auth state-key conflict.
    ///
    /// Ties on `(is_native, origin_server_ts, event_id)` cannot occur because
    /// event IDs are unique, but the last element still decides them
    /// deterministically.
    #[must_use]
    pub fn conflict_winner<'e>(&self, events: &[&'e LeanEvent]) -> Option<&'e LeanEvent> {
        events.iter().copied().max_by(|left, right| {
            let left = conflict_key(self, left);
            let right = conflict_key(self, right);
            left.cmp(&right)
        })
    }

    /// Returns whether a cited `auth_event` is legal across an epoch boundary.
    ///
    /// A native citation must be a state event other than `m.room.create`:
    /// successor events are authorized against `$create_new` directly and must
    /// not list it in `auth_events`. An inherited citation may come from any
    /// ancestor epoch, but only its committed `(type, state_key) -> event_id`
    /// entry and the excluded-type rule matter.
    #[must_use]
    pub fn auth_event_allowed(&self, cited: &LeanEvent) -> bool {
        if self.is_native(cited) {
            return cited.state_key.is_some()
                && !matches!(
                    EventType::from(cited.event_type.as_str()),
                    EventType::RoomCreate
                );
        }

        let Some(state_key) = cited.state_key.as_deref() else {
            return false;
        };
        if matches!(
            EventType::from(cited.event_type.as_str()),
            EventType::RoomCreate | EventType::RoomTombstone
        ) || cited.event_type == M_ROOM_UPGRADE
        {
            return false;
        }

        self.committed.iter().any(|entry| {
            entry.event_type == cited.event_type
                && entry.state_key == state_key
                && entry.event_id == cited.event_id
        })
    }
}

fn conflict_key<'e>(view: &EpochDominance<'_>, event: &'e LeanEvent) -> (u8, u64, &'e str) {
    (
        u8::from(view.is_native(event)),
        event.origin_server_ts,
        event.event_id.as_str(),
    )
}

/// Returns whether `event_type` may cross an epoch boundary as an auth event.
#[must_use]
pub fn is_cross_epoch_auth_type(event_type: &str) -> bool {
    !matches!(
        EventType::from(event_type),
        EventType::RoomCreate | EventType::RoomTombstone
    ) && event_type != M_ROOM_UPGRADE
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::basespec::event_types::{
        M_ROOM_CREATE, M_ROOM_MEMBER, M_ROOM_POWER_LEVELS, M_ROOM_TOMBSTONE, M_ROOM_TOPIC,
    };
    use crate::RoomId;
    use alloc::string::ToString;

    const CURRENT: &str = "!epoch2:example.org";
    const PREDECESSOR: &str = "!epoch1:example.org";
    const EPOCH0: &str = "!epoch0:example.org";
    const PL_OLD: &str = "$pl-old:example.org";
    const JOIN_EPOCH0: &str = "$join-epoch0:example.org";

    fn event(
        id: &str,
        event_type: &str,
        state_key: &str,
        room_id: &str,
        ts: u64,
        auth: &[&str],
    ) -> LeanEvent {
        LeanEvent {
            event_id: id.to_string(),
            event_type: event_type.to_string(),
            state_key: Some(state_key.to_string()),
            sender: "@alice:example.org".to_string(),
            origin_server_ts: ts,
            auth_events: auth.iter().map(|id| (*id).to_string()).collect(),
            room_id: Some(RoomId::new(room_id)),
            ..Default::default()
        }
    }

    fn view<'a>(
        mainline: MainlineFloor<'a>,
        committed: &'a [StateEntry<'a>],
    ) -> EpochDominance<'a> {
        EpochDominance::new(CURRENT, mainline, committed)
    }

    #[test]
    fn native_ban_beats_future_skewed_inherited_join() {
        let mainline = MainlineFloor::new(PL_OLD, &[]);
        let view = view(mainline, &[]);
        let inherited_join = event(
            JOIN_EPOCH0,
            M_ROOM_MEMBER,
            "@bob:example.org",
            EPOCH0,
            u64::MAX,
            &[PL_OLD],
        );
        let native_ban = event(
            "$ban-new:example.org",
            M_ROOM_MEMBER,
            "@bob:example.org",
            CURRENT,
            0,
            &[PL_OLD],
        );

        assert_eq!(view.mainline_position(&inherited_join), -1);
        assert_eq!(view.mainline_position(&native_ban), 0);
        assert_eq!(
            view.conflict_winner(&[&inherited_join, &native_ban]),
            Some(&native_ban)
        );
    }

    #[test]
    fn native_topic_beats_future_skewed_inherited_topic() {
        let mainline = MainlineFloor::new(PL_OLD, &[]);
        let view = view(mainline, &[]);
        let inherited_topic = event(
            "$topic-old:example.org",
            M_ROOM_TOPIC,
            "",
            PREDECESSOR,
            u64::MAX,
            &[PL_OLD],
        );
        let native_topic = event(
            "$topic-new:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            0,
            &[PL_OLD],
        );

        assert_eq!(view.mainline_position(&inherited_topic), -1);
        assert_eq!(view.mainline_position(&native_topic), 0);
        assert_eq!(
            view.conflict_winner(&[&inherited_topic, &native_topic]),
            Some(&native_topic)
        );
    }

    #[test]
    fn native_mainline_positions_follow_the_floor() {
        let mainline = MainlineFloor::new(PL_OLD, &["$pl-native-1:example.org"]);
        let view = view(mainline, &[]);
        let first = event(
            "$non-power-1:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            10,
            &[PL_OLD],
        );
        let second = event(
            "$non-power-2:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            11,
            &["$pl-native-1:example.org"],
        );
        let orphan = event(
            "$non-power-3:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            12,
            &[],
        );

        assert_eq!(view.mainline_position(&first), 0);
        assert_eq!(view.mainline_position(&second), 1);
        assert_eq!(view.mainline_position(&orphan), 2);
    }

    #[test]
    fn same_epoch_conflicts_keep_timestamp_and_id_ordering() {
        let mainline = MainlineFloor::new(PL_OLD, &[]);
        let view = view(mainline, &[]);
        let earlier = event(
            "$topic-earlier:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            10,
            &[PL_OLD],
        );
        let later = event(
            "$topic-later:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            20,
            &[PL_OLD],
        );
        let lower_id = event(
            "$topic-a:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            20,
            &[PL_OLD],
        );
        let higher_id = event(
            "$topic-z:example.org",
            M_ROOM_TOPIC,
            "",
            CURRENT,
            20,
            &[PL_OLD],
        );

        assert_eq!(view.conflict_winner(&[&later, &earlier]), Some(&later));
        assert_eq!(
            view.conflict_winner(&[&lower_id, &higher_id]),
            Some(&higher_id)
        );
        assert_eq!(view.mainline_position(&earlier), 0);
        assert_eq!(view.mainline_position(&later), 0);
    }

    #[test]
    fn epoch0_member_auth_is_valid_two_epochs_later() {
        let committed = [StateEntry::new(
            M_ROOM_MEMBER,
            "@alice:example.org",
            JOIN_EPOCH0,
        )];
        let mainline = MainlineFloor::new("$create-epoch2:example.org", &[]);
        let view = view(mainline, &committed);
        let inherited_join = event(
            JOIN_EPOCH0,
            M_ROOM_MEMBER,
            "@alice:example.org",
            EPOCH0,
            u64::MAX,
            &[],
        );
        let native_pl = event(
            "$pl-epoch2:example.org",
            M_ROOM_POWER_LEVELS,
            "",
            CURRENT,
            5,
            &[JOIN_EPOCH0],
        );

        assert_eq!(inherited_join.room_id.as_deref(), Some(EPOCH0));
        assert_ne!(inherited_join.room_id.as_deref(), Some(PREDECESSOR));
        assert!(view.auth_event_allowed(&inherited_join));
        assert!(view.auth_event_allowed(&native_pl));
    }

    #[test]
    fn cross_epoch_auth_rejects_uncommitted_and_structural_events() {
        let committed = [StateEntry::new(
            M_ROOM_MEMBER,
            "@alice:example.org",
            JOIN_EPOCH0,
        )];
        let mainline = MainlineFloor::new("$create-epoch2:example.org", &[]);
        let view = view(mainline, &committed);

        let uncommitted = event(
            "$uncommitted:example.org",
            M_ROOM_MEMBER,
            "@mallory:example.org",
            EPOCH0,
            1,
            &[],
        );
        let old_create = event(
            "$create-epoch0:example.org",
            M_ROOM_CREATE,
            "",
            EPOCH0,
            1,
            &[],
        );
        let old_tombstone = event(
            "$tombstone-epoch0:example.org",
            M_ROOM_TOMBSTONE,
            "",
            EPOCH0,
            1,
            &[],
        );
        let old_upgrade = event(
            "$upgrade-epoch0:example.org",
            M_ROOM_UPGRADE,
            "",
            EPOCH0,
            1,
            &[],
        );

        assert!(!view.auth_event_allowed(&uncommitted));
        assert!(!view.auth_event_allowed(&old_create));
        assert!(!view.auth_event_allowed(&old_tombstone));
        assert!(!view.auth_event_allowed(&old_upgrade));
        assert!(is_cross_epoch_auth_type(M_ROOM_MEMBER));
        assert!(!is_cross_epoch_auth_type(M_ROOM_CREATE));
    }

    #[test]
    fn native_auth_rejects_create_and_non_state_events() {
        let mainline = MainlineFloor::new("$create-epoch2:example.org", &[]);
        let view = view(mainline, &[]);
        let native_create = event(
            "$create-epoch2:example.org",
            M_ROOM_CREATE,
            "",
            CURRENT,
            1,
            &[],
        );
        let mut native_non_state = event(
            "$message:example.org",
            "m.room.message",
            "",
            CURRENT,
            2,
            &[],
        );
        native_non_state.state_key = None;
        let native_member = event(
            "$member:example.org",
            M_ROOM_MEMBER,
            "@alice:example.org",
            CURRENT,
            3,
            &[],
        );

        assert!(!view.auth_event_allowed(&native_create));
        assert!(!view.auth_event_allowed(&native_non_state));
        assert!(view.auth_event_allowed(&native_member));
    }
}
