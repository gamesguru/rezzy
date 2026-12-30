//! Canonical MSC4511C causal sets, whose leaves commit each event's depth.
#![allow(clippy::arithmetic_side_effects)] // small numbers in test helpers

use rezzy::unstable::msc4511::merkle::causal::{
    build_union_witness, CausalSet, CausalSetError, UnionWitnessError,
};
use rezzy::unstable::msc4511::merkle::Hash;

fn key(byte: u8) -> Hash {
    [byte; 32]
}

fn set(leaves: &[(Hash, u64)]) -> CausalSet {
    CausalSet::from_predecessors_v1(&[], leaves).unwrap()
}

/// xorshift64, so that a failure can be repeated.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.checked_rem(limit).expect("limit is non-zero")
    }
}

/// Builds the same set in several ways. Many keys share a long prefix, so that
/// the operands split at different bits.
#[test]
fn unions_match_insertion() {
    let mut random = Random(1);
    for round in 0..3000 {
        let mut leaves: Vec<(Hash, u64)> = Vec::new();
        for _ in 0..2 + random.below(8) {
            let mut key = [0; 32];
            if leaves.is_empty() || random.below(2) == 0 {
                key[..8].copy_from_slice(&random.below(u64::MAX).to_be_bytes());
            } else {
                let from = usize::try_from(random.below(leaves.len() as u64)).unwrap();
                key = leaves[from].0;
                key[usize::try_from(random.below(4)).unwrap()] ^= 1 << random.below(8);
            }
            leaves.push((key, u64::from(key[0]) + 1));
        }
        let parts: Vec<CausalSet> = (0..2 + random.below(3))
            .map(|_| {
                let some: Vec<_> = leaves
                    .iter()
                    .filter(|_| random.below(2) == 0)
                    .copied()
                    .collect();
                set(&some)
            })
            .collect();
        let pairwise = parts
            .iter()
            .try_fold(CausalSet::empty_v1(), |all, part| all.union_v1(part))
            .unwrap();
        let at_once = CausalSet::union_all_v1(&parts).unwrap();
        let inserted: Vec<_> = leaves
            .iter()
            .filter(|(key, _)| parts.iter().any(|part| part.contains(key)))
            .copied()
            .collect();
        let want = set(&inserted);
        for got in [pairwise, at_once] {
            assert_eq!(got.root(), want.root(), "round {round}");
            assert_eq!(got.count(), want.count(), "round {round}");
        }
    }
}

/// One key has one depth. An event from another server can break that rule, so
/// it must be an error whatever the number of branches and their order.
#[test]
fn conflicting_depths_are_an_error() {
    let conflict = Some(CausalSetError::ConflictingDepth);
    let (a, b, c) = (key(0xa1), key(0xb2), key(0xc3));
    let base = set(&[(a, 2), (b, 3)]);
    assert_eq!(
        base.insert_with_depth(a, 2).unwrap().root(),
        base.root(),
        "the same leaf again changes nothing"
    );
    assert_eq!(base.insert_with_depth(a, 9).err(), conflict);
    for other in [set(&[(a, 9)]), set(&[(a, 2), (b, 9)])] {
        assert_eq!(base.union_v1(&other).err(), conflict);
        assert_eq!(other.union_v1(&base).err(), conflict);
    }
    for depths in [[2, 3, 4], [4, 3, 2], [2, 2, 3], [3, 2, 2], [2, 3, 2]] {
        let alone = depths.map(|depth| set(&[(a, depth)]));
        assert_eq!(
            CausalSet::union_all_v1(&alone).err(),
            conflict,
            "{depths:?}"
        );
        let mixed = [
            set(&[(a, depths[0]), (b, 1)]),
            set(&[(a, depths[1]), (c, 1)]),
            set(&[(a, depths[2])]),
            set(&[(b, 1), (c, 1)]),
        ];
        assert_eq!(
            CausalSet::union_all_v1(&mixed).err(),
            conflict,
            "{depths:?}"
        );
    }
    for depth in [0, 1 << 53, u64::MAX] {
        assert_eq!(
            base.insert_with_depth(c, depth).err(),
            Some(CausalSetError::InvalidDepth)
        );
    }
    assert!(base.insert_with_depth(c, (1 << 53) - 1).is_ok());
}

#[test]
fn predecessors_give_the_required_set() {
    let (a, b, c, d) = (key(0xa1), key(0xb2), key(0xc3), key(0xd4));
    let next = |sets: &[CausalSet], prev: &[(Hash, u64)]| {
        CausalSet::from_predecessors_v1(sets, prev).unwrap()
    };
    let at_a = next(&[], &[]);
    assert_eq!(at_a.root(), CausalSet::empty_v1().root());
    let at_b = next(&[at_a], &[(a, 1)]);
    // The room forks after b, and merges c and d again.
    let fork = next(std::slice::from_ref(&at_b), &[(b, 2)]);
    let merge = next(&[fork.clone(), fork.clone()], &[(c, 3), (d, 3)]);
    assert_eq!(merge.root(), set(&[(d, 3), (b, 2), (c, 3), (a, 1)]).root());
    assert_eq!(merge.count(), 4);

    // Predecessors that disagree about an ancestor cannot share a successor.
    let liar = next(&[at_b], &[(b, 7)]);
    for (sets, prev) in [
        (vec![fork.clone(), liar], vec![]),
        (vec![fork], vec![(a, 5)]),
    ] {
        assert_eq!(
            CausalSet::from_predecessors_v1(&sets, &prev).err(),
            Some(CausalSetError::ConflictingDepth)
        );
    }
}

/// Choosing the wrong layout is a caller's bug, not something that another
/// server can cause.
#[test]
fn layouts_do_not_mix() {
    let calls: [fn(); 7] = [
        || drop(CausalSet::empty_v1().insert([0; 32])),
        || drop(CausalSet::empty().insert_with_depth([0; 32], 1)),
        || drop(CausalSet::empty().union(&CausalSet::empty_v1())),
        || drop(CausalSet::empty_v1().union(&CausalSet::empty_v1())),
        || drop(CausalSet::empty_v1().union_v1(&CausalSet::empty())),
        || drop(CausalSet::union_all(&[CausalSet::empty_v1()])),
        || drop(CausalSet::union_all_v1(&[CausalSet::empty()])),
    ];
    for (index, call) in calls.into_iter().enumerate() {
        assert!(std::panic::catch_unwind(call).is_err(), "call {index}");
    }
}

/// The older union witness carries no depths, so it cannot describe a v1 set,
/// not even for an event with one predecessor.
#[test]
fn legacy_union_witness_refuses_v1_sets() {
    let one = (key(0xb2), set(&[(key(0xa1), 1)]));
    let two = (key(0xc3), set(&[(key(0xa1), 1)]));
    for predecessors in [vec![one.clone()], vec![one, two]] {
        assert_eq!(
            build_union_witness(&predecessors).err(),
            Some(UnionWitnessError::InconsistentBuild)
        );
    }
}
