// Copyright 2026 Shane Jaroch
//
// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
//     http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! Measured BLAKE3 cost of the native MSC4511 depth-only window reference.
//!
//! This is a spike harness, not a protocol benchmark. It builds a synthetic
//! single-parent chain and reports the compression counters exposed by the
//! `checkpoint-cost` feature, then repeats it for 2- and 4-parent DAGs over
//! input accumulators of 2^16 and 2^20 keys. Counts are native: a circuit also
//! pays for padded parent slots and for base64url-encoding each parent ID.
//! The single-parent chain is a lower bound for this relation:
//! real windows have wider parent lists and a non-empty external-parent set.

use std::time::Instant;

use rezzy::merkle::{
    self, causal::CausalSet, CausalSetCommitment, EventRootFromBodyParts, Hash, PrevEventsHash,
    StatePredecessorsHash, StructuralBundle,
};
use rezzy::unstable::msc4511::checkpoint::{
    prove_window, verify_window, WindowConfig, WindowDescriptor,
};

fn bundle(depth: u64, parents: Vec<Hash>, causal_count: u64) -> StructuralBundle {
    StructuralBundle {
        depth,
        depth_state: 0,
        prev_events: parents,
        prev_state_events: Vec::new(),
        causal_set: CausalSetCommitment {
            root: [0x55; 32],
            count: causal_count,
        },
        body_root: [0xAA; 32],
        create_header_proof: None,
    }
}

fn event_root(bundle: &StructuralBundle) -> Hash {
    merkle::event_root_from_body_root(&EventRootFromBodyParts {
        depth: bundle.depth,
        depth_state: bundle.depth_state,
        prev_events_hash: PrevEventsHash(
            merkle::event_id_list_hash("prev_events", &bundle.prev_events).unwrap(),
        ),
        state_predecessors_hash: StatePredecessorsHash(
            merkle::event_id_list_hash("prev_state_events", &bundle.prev_state_events).unwrap(),
        ),
        causal_set: bundle.causal_set,
        body_root: bundle.body_root,
    })
}

fn chain(width: usize) -> (CausalSet, Vec<WindowDescriptor>, WindowDescriptor) {
    let external_bundle = bundle(2, vec![[0x10; 32]], 1);
    let external = WindowDescriptor {
        event_root: event_root(&external_bundle),
        bundle: external_bundle,
    };
    let input = CausalSet::empty().insert(external.event_root);
    let mut events = Vec::with_capacity(width);
    let mut parent = external.event_root;

    for index in 0..width {
        let depth = u64::try_from(index).unwrap().saturating_add(3);
        let causal_count = depth.saturating_sub(1);
        let next = bundle(depth, vec![parent], causal_count);
        let root = event_root(&next);
        events.push(WindowDescriptor {
            event_root: root,
            bundle: next,
        });
        parent = root;
    }

    (input, events, external)
}

/// A window where each event cites the `fan_in` most recent events (or the
/// external parents, at the start), over an input accumulator padded with
/// `filler` unrelated keys.
fn dag(
    width: usize,
    fan_in: usize,
    filler: usize,
) -> (CausalSet, Vec<WindowDescriptor>, Vec<WindowDescriptor>) {
    let externals: Vec<WindowDescriptor> = (0..fan_in)
        .map(|i| {
            let b = bundle(2, vec![[0x10 + u8::try_from(i).unwrap(); 32]], 1);
            WindowDescriptor {
                event_root: event_root(&b),
                bundle: b,
            }
        })
        .collect();
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let filler_keys = (0..filler).map(|_| {
        let mut key = [0_u8; 32];
        for chunk in key.as_chunks_mut::<8>().0 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *chunk = state.to_le_bytes();
        }
        key
    });
    let input = CausalSet::from_keys(externals.iter().map(|e| e.event_root).chain(filler_keys));

    let mut recent: Vec<(Hash, u64)> = externals.iter().map(|e| (e.event_root, 2)).collect();
    let mut events = Vec::with_capacity(width);
    for _ in 0..width {
        let parents = &recent[recent.len() - fan_in..];
        let depth = parents.iter().map(|p| p.1).max().unwrap() + 1;
        let next = bundle(depth, parents.iter().map(|p| p.0).collect(), depth - 1);
        let root = event_root(&next);
        events.push(WindowDescriptor {
            event_root: root,
            bundle: next,
        });
        recent.push((root, depth));
    }
    (input, events, externals)
}

fn report(width: usize, config: WindowConfig) {
    let (input, events, external) = chain(width);
    measure(
        "chain",
        &input,
        &events,
        core::slice::from_ref(&external),
        config,
    );
}

fn measure(
    label: &str,
    input: &CausalSet,
    events: &[WindowDescriptor],
    external: &[WindowDescriptor],
    config: WindowConfig,
) {
    let width = events.len();
    let pinned_create = [0xEE; 32];
    let started = Instant::now();
    let proof = prove_window(config, pinned_create, input, events, external)
        .expect("construct fixed-shape witness");
    let build_elapsed = started.elapsed();
    merkle::reset_checkpoint_hash_compressions();
    let started = Instant::now();
    let checked = verify_window(
        config,
        pinned_create,
        input.root(),
        input.count(),
        proof.window_digest,
        proof.output_root,
        proof.output_count,
        &proof,
    )
    .expect("synthetic chain must satisfy the depth-only relation");
    let elapsed = started.elapsed();
    let cost = checked.cost;
    let event_count = cost.events;
    let parent_checks = cost.parent_checks;
    let parent_authentication = cost.parent_authentication;
    let event_reconstruction = cost.event_reconstruction;
    let window_commitment = cost.window_commitment;
    let accumulator_update = cost.accumulator_update;
    let padding_slots = cost.padding_slots;
    let total = cost.total;
    let per_event = total.checked_div(event_count.max(1)).unwrap_or(0);
    // Parent IDs are hashed as "$" + base64url(root) JSON strings. Native
    // code encodes them outside BLAKE3, so the counter above cannot see it; a
    // circuit pays for these 43 base64 characters per parent. Count parent
    // IDs in both the window and the external-parent bundles, whose event
    // roots are reconstructed during authentication.
    let bundles = events
        .iter()
        .map(|event| &event.bundle)
        .chain(external.iter().map(|event| &event.bundle));
    let base64_chars = bundles
        .map(|bundle| {
            bundle
                .prev_events
                .len()
                .saturating_add(bundle.prev_state_events.len())
                .saturating_mul(43)
        })
        .fold(0_usize, usize::saturating_add);
    let acc = input.count();

    println!(
        "{label:<5} acc={acc:>8} width={width:>4} max_parents={:>2} events={event_count:>4} parents={parent_checks:>4} \
         external={parent_authentication:>4} padding={padding_slots:>4} \
         event_root={event_reconstruction:>8} window={window_commitment:>8} \
         accumulator={accumulator_update:>8} \
         total={total:>8} per_event={per_event:>6} base64url_chars={base64_chars:>7} build={build_elapsed:?} verify={elapsed:?}",
        config.max_parents
    );
}

fn main() {
    println!("MSC4511 depth-only checkpoint window cost (native reference)");
    println!("synthetic single-parent chains with one authenticated external parent");

    for width in [1, 16, 64, 256, 1024] {
        for max_parents in [1, 4, 16] {
            report(
                width,
                WindowConfig {
                    max_events: width,
                    max_parents,
                },
            );
        }
    }

    println!();
    println!("multi-parent DAGs over a large input accumulator");
    for filler in [1_usize << 16, 1 << 20] {
        for fan_in in [2, 4] {
            for width in [64, 1024] {
                let (input, events, externals) = dag(width, fan_in, filler);
                measure(
                    "dag",
                    &input,
                    &events,
                    &externals,
                    WindowConfig {
                        max_events: width,
                        max_parents: 4,
                    },
                );
            }
        }
    }
}
