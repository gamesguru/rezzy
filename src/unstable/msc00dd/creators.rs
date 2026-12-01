//! **Unstable:** creator-continuity rules for MSC00DD lineage upgrades.
//!
//! Enable with `unstable-msc00dd`. This module is the pure validation layer for
//! the creator set carried through an upgrade. It does not parse wire events or
//! inspect room versions; callers extract the sender and creator arrays first.
//!
//! The rules implemented here are:
//!
//! - `content.creators` is a complete, canonically sorted set: strictly
//!   increasing, no duplicates, no empty entries.
//! - `m.room.upgrade` commits to the same set the successor `m.room.create`
//!   carries.
//! - A Room v12 predecessor's authorized set is
//!   `{create.sender} ∪ content.additional_creators`, and the successor set MUST
//!   equal it exactly.
//! - A lineage predecessor's set is immutable across epochs.
//! - A pre-v12 predecessor has no MSC4289 creator set. Until the initialization
//!   rule is settled, the successor set MUST be empty; a sender-chosen non-empty
//!   list is rejected rather than accepted as a Sybil self-grant.
//! - The upgrade sender is never an implicit creator. For lineage and fresh
//!   anchors it is not an input to validation at all, so it gains `+∞` only by
//!   appearing in an authorized set.
//!
//! A fresh epoch-0 anchor has no predecessor and may choose any canonical set,
//! including the empty set.

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;

/// The `content.creators` field of an `m.room.create` or `m.room.upgrade`.
pub const FIELD_CREATORS: &str = "creators";

/// Why a creator set or upgrade transition was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreatorError {
    /// The list is not in strictly increasing canonical order.
    NotCanonicallySorted {
        /// Index of the entry that is smaller than its predecessor.
        index: usize,
    },
    /// The list contains the same creator twice.
    DuplicateCreator {
        /// Index of the duplicate entry.
        index: usize,
    },
    /// The list contains an empty identifier.
    EmptyCreator {
        /// Index of the empty entry.
        index: usize,
    },
    /// `m.room.upgrade` and the successor `m.room.create` name different sets.
    UpgradeMismatch,
    /// The successor set differs from the predecessor's authorized set.
    PredecessorMismatch,
    /// A pre-v12 predecessor carried a sender-chosen non-empty creator set.
    PreV12NonEmpty,
}

impl core::fmt::Display for CreatorError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotCanonicallySorted { index } => {
                write!(formatter, "creators[{index}] is not in canonical order")
            }
            Self::DuplicateCreator { index } => {
                write!(formatter, "creators[{index}] duplicates an earlier entry")
            }
            Self::EmptyCreator { index } => write!(formatter, "creators[{index}] is empty"),
            Self::UpgradeMismatch => {
                write!(
                    formatter,
                    "m.room.upgrade and m.room.create creator sets differ"
                )
            }
            Self::PredecessorMismatch => {
                write!(
                    formatter,
                    "successor creator set differs from predecessor set"
                )
            }
            Self::PreV12NonEmpty => {
                write!(
                    formatter,
                    "pre-v12 predecessor cannot mint a non-empty creator set"
                )
            }
        }
    }
}

/// A complete creator set in canonical order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CreatorSet {
    creators: Vec<String>,
}

impl CreatorSet {
    /// Parses an already canonical list.
    ///
    /// # Errors
    /// Returns [`CreatorError`] if the list is unsorted, duplicated, or contains
    /// an empty entry.
    pub fn parse(creators: &[String]) -> Result<Self, CreatorError> {
        for (index, creator) in creators.iter().enumerate() {
            if creator.is_empty() {
                return Err(CreatorError::EmptyCreator { index });
            }
            let Some(previous) = index.checked_sub(1).and_then(|i| creators.get(i)) else {
                continue;
            };
            match previous.cmp(creator) {
                Ordering::Less => {}
                Ordering::Equal => return Err(CreatorError::DuplicateCreator { index }),
                Ordering::Greater => return Err(CreatorError::NotCanonicallySorted { index }),
            }
        }
        Ok(Self {
            creators: creators.to_vec(),
        })
    }

    /// Builds a canonical set from unordered entries.
    ///
    /// # Errors
    /// Returns [`CreatorError::EmptyCreator`] if any entry is empty.
    pub fn from_unsorted(creators: impl IntoIterator<Item = String>) -> Result<Self, CreatorError> {
        let mut creators = creators.into_iter().collect::<Vec<_>>();
        if let Some(index) = creators.iter().position(String::is_empty) {
            return Err(CreatorError::EmptyCreator { index });
        }
        creators.sort_unstable();
        creators.dedup();
        Ok(Self { creators })
    }

    /// Builds the effective Room v12 creator set:
    /// `{create_sender} ∪ content.additional_creators`.
    ///
    /// # Errors
    /// Returns [`CreatorError::EmptyCreator`] if the sender or an additional
    /// creator is empty.
    pub fn from_room_v12(
        create_sender: &str,
        additional_creators: &[String],
    ) -> Result<Self, CreatorError> {
        Self::from_unsorted(
            core::iter::once(create_sender.to_string()).chain(additional_creators.iter().cloned()),
        )
    }

    /// Returns the creators in canonical order.
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        &self.creators
    }

    /// Returns whether the set has no creators.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.creators.is_empty()
    }

    /// Returns the number of creators.
    #[must_use]
    pub fn len(&self) -> usize {
        self.creators.len()
    }

    /// Returns whether `creator` belongs to the set.
    #[must_use]
    pub fn contains(&self, creator: &str) -> bool {
        self.creators
            .binary_search_by(|entry| entry.as_str().cmp(creator))
            .is_ok()
    }
}

/// The predecessor's authorized creator set.
#[derive(Debug, Clone, Copy)]
pub enum PredecessorCreators<'a> {
    /// A Room v12 predecessor, whose set is implicit in its create event.
    RoomV12 {
        /// `m.room.create.sender` of the predecessor.
        create_sender: &'a str,
        /// `m.room.create.content.additional_creators` of the predecessor.
        additional_creators: &'a [String],
    },
    /// A lineage predecessor with an explicit creator set.
    Lineage {
        /// The predecessor's canonical `content.creators`.
        creators: &'a CreatorSet,
    },
    /// A pre-v12 predecessor with no MSC4289 creator set.
    PreV12,
    /// A fresh epoch-0 anchor with no predecessor.
    ///
    /// It may choose any canonical set, including the empty set. Use
    /// [`validate_fresh_anchor_creators`] when there is no upgrade event to
    /// cross-check.
    FreshAnchor,
}

/// Validates the creator set committed by an upgrade.
///
/// `upgrade_creators` is `m.room.upgrade.content.creators`; `successor_creators`
/// is the successor's `m.room.create.content.creators`.
///
/// # Errors
/// Returns [`CreatorError`] when either list is non-canonical, the two lists
/// differ, or the set does not match the predecessor's authorized set.
pub fn validate_successor_creators(
    predecessor: PredecessorCreators<'_>,
    upgrade_creators: &[String],
    successor_creators: &[String],
) -> Result<CreatorSet, CreatorError> {
    let upgrade_set = CreatorSet::parse(upgrade_creators)?;
    let successor_set = CreatorSet::parse(successor_creators)?;
    if upgrade_set != successor_set {
        return Err(CreatorError::UpgradeMismatch);
    }

    let expected = match predecessor {
        PredecessorCreators::RoomV12 {
            create_sender,
            additional_creators,
        } => CreatorSet::from_room_v12(create_sender, additional_creators)?,
        PredecessorCreators::Lineage { creators } => creators.clone(),
        PredecessorCreators::PreV12 => {
            if !successor_set.is_empty() {
                return Err(CreatorError::PreV12NonEmpty);
            }
            return Ok(successor_set);
        }
        PredecessorCreators::FreshAnchor => return Ok(successor_set),
    };

    if successor_set != expected {
        return Err(CreatorError::PredecessorMismatch);
    }
    Ok(successor_set)
}

/// Validates the creator set of a fresh epoch-0 anchor.
///
/// A fresh anchor has no predecessor, so it may choose any canonical set,
/// including the empty set.
///
/// # Errors
/// Returns [`CreatorError`] when the list is not canonically sorted.
pub fn validate_fresh_anchor_creators(creators: &[String]) -> Result<CreatorSet, CreatorError> {
    CreatorSet::parse(creators)
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn set(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_string()).collect()
    }

    #[test]
    fn accepts_canonical_set() {
        let parsed = CreatorSet::parse(&set(&["@alice:example.org", "@bob:example.org"]))
            .expect("sorted unique set");
        assert_eq!(parsed.len(), 2);
        assert!(parsed.contains("@alice:example.org"));
        assert!(!parsed.contains("@carol:example.org"));
    }

    #[test]
    fn rejects_non_canonical_sets() {
        assert_eq!(
            CreatorSet::parse(&set(&["@bob:example.org", "@alice:example.org"])),
            Err(CreatorError::NotCanonicallySorted { index: 1 })
        );
        assert_eq!(
            CreatorSet::parse(&set(&["@alice:example.org", "@alice:example.org"])),
            Err(CreatorError::DuplicateCreator { index: 1 })
        );
        assert_eq!(
            CreatorSet::parse(&set(&[""])),
            Err(CreatorError::EmptyCreator { index: 0 })
        );
    }

    #[test]
    fn room_v12_predecessor_requires_exact_union() {
        let additional = set(&["@carol:example.org", "@alice:example.org"]);
        let creators = set(&[
            "@alice:example.org",
            "@carol:example.org",
            "@ops:example.org",
        ]);
        let validated = validate_successor_creators(
            PredecessorCreators::RoomV12 {
                create_sender: "@ops:example.org",
                additional_creators: &additional,
            },
            &creators,
            &creators,
        )
        .expect("exact v12 union");
        assert_eq!(validated.as_slice(), creators.as_slice());
    }

    #[test]
    fn room_v12_predecessor_rejects_missing_or_extra_creator() {
        let additional = set(&["@alice:example.org"]);
        let missing_sender = set(&["@alice:example.org"]);
        assert_eq!(
            validate_successor_creators(
                PredecessorCreators::RoomV12 {
                    create_sender: "@ops:example.org",
                    additional_creators: &additional,
                },
                &missing_sender,
                &missing_sender,
            ),
            Err(CreatorError::PredecessorMismatch)
        );

        let extra = set(&[
            "@alice:example.org",
            "@mallory:example.org",
            "@ops:example.org",
        ]);
        assert_eq!(
            validate_successor_creators(
                PredecessorCreators::RoomV12 {
                    create_sender: "@ops:example.org",
                    additional_creators: &additional,
                },
                &extra,
                &extra,
            ),
            Err(CreatorError::PredecessorMismatch)
        );
    }

    #[test]
    fn lineage_predecessor_requires_immutable_set() {
        let predecessor = CreatorSet::parse(&set(&["@alice:example.org", "@bob:example.org"]))
            .expect("canonical predecessor");

        let unchanged = set(&["@alice:example.org", "@bob:example.org"]);
        assert!(validate_successor_creators(
            PredecessorCreators::Lineage {
                creators: &predecessor,
            },
            &unchanged,
            &unchanged,
        )
        .is_ok());

        let dropped = set(&["@alice:example.org"]);
        assert_eq!(
            validate_successor_creators(
                PredecessorCreators::Lineage {
                    creators: &predecessor,
                },
                &dropped,
                &dropped,
            ),
            Err(CreatorError::PredecessorMismatch)
        );

        let added = set(&[
            "@alice:example.org",
            "@bob:example.org",
            "@carol:example.org",
        ]);
        assert_eq!(
            validate_successor_creators(
                PredecessorCreators::Lineage {
                    creators: &predecessor,
                },
                &added,
                &added,
            ),
            Err(CreatorError::PredecessorMismatch)
        );
    }

    #[test]
    fn lineage_predecessor_may_stay_creatorless() {
        let predecessor = CreatorSet::default();
        let empty: Vec<String> = vec![];
        let validated = validate_successor_creators(
            PredecessorCreators::Lineage {
                creators: &predecessor,
            },
            &empty,
            &empty,
        )
        .expect("creatorless lineage stays creatorless");
        assert!(validated.is_empty());
    }

    #[test]
    fn pre_v12_predecessor_requires_empty_set() {
        let empty: Vec<String> = vec![];
        assert!(
            validate_successor_creators(PredecessorCreators::PreV12, &empty, &empty,)
                .expect("empty interim set")
                .is_empty()
        );

        let chosen = set(&["@mallory:example.org"]);
        assert_eq!(
            validate_successor_creators(PredecessorCreators::PreV12, &chosen, &chosen),
            Err(CreatorError::PreV12NonEmpty)
        );
    }

    #[test]
    fn upgrade_must_commit_to_successor_set() {
        let committed = set(&["@alice:example.org"]);
        let successor = set(&["@alice:example.org", "@bob:example.org"]);
        assert_eq!(
            validate_successor_creators(
                PredecessorCreators::RoomV12 {
                    create_sender: "@alice:example.org",
                    additional_creators: &[],
                },
                &committed,
                &successor,
            ),
            Err(CreatorError::UpgradeMismatch)
        );
    }

    #[test]
    fn fresh_anchor_accepts_explicit_set_or_empty() {
        let explicit = set(&["@alice:example.org"]);
        assert_eq!(
            validate_fresh_anchor_creators(&explicit)
                .expect("explicit set")
                .len(),
            1
        );
        assert_eq!(
            validate_successor_creators(PredecessorCreators::FreshAnchor, &explicit, &explicit,)
                .expect("fresh anchor has no predecessor set to match")
                .as_slice(),
            explicit.as_slice()
        );
        let empty: Vec<String> = vec![];
        assert!(validate_fresh_anchor_creators(&empty)
            .expect("empty set")
            .is_empty());
        assert_eq!(
            validate_fresh_anchor_creators(&set(&["@bob:example.org", "@alice:example.org"])),
            Err(CreatorError::NotCanonicallySorted { index: 1 })
        );
    }
}
