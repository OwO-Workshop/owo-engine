//! Tier 3 (Sim, 2–10 s) verification for CTRL-02 (`RULE-030`).
//!
//! Deterministic event-coalescing replay verifying that arbitrary filesystem watcher
//! bursts never exceed the `4 KiB` event payload cap, never drop final file state,
//! and produce byte-identical broadcasts across replays.

#![cfg(unix)]

use std::collections::BTreeMap;

use owo_engine_daemon::limits::MAX_EVENT_PAYLOAD_BYTES;
use owo_engine_daemon::watcher::{
    DebounceCoalescer, RawWatchEvent, WatchEventKind, build_bounded_broadcast,
};
use owo_engine_editor_ir::EditorEvent;

struct DeterministicRng(u64);

impl DeterministicRng {
    fn next_u64(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn run_replay(
    seed: u64,
    total_events: usize,
    file_count: usize,
) -> (BTreeMap<String, WatchEventKind>, Vec<String>) {
    let mut rng = DeterministicRng(seed);
    let mut coalescer = DebounceCoalescer::new(100).expect("create coalescer");

    let mut ground_truth: BTreeMap<String, WatchEventKind> = BTreeMap::new();
    let mut observed_final: BTreeMap<String, WatchEventKind> = BTreeMap::new();
    let mut broadcast_frames: Vec<String> = Vec::new();
    let mut now_ms: u64 = 0;
    let mut revision: u64 = 0;

    for idx in 0..total_events {
        // Alternate between dense bursts (0..15 ms apart) and quiet gaps (120 ms)
        // so both massive coalesced windows and multi-window transitions are exercised.
        let step_ms = if idx % 250 == 249 {
            150
        } else {
            rng.next_u64() % 16
        };
        now_ms = now_ms.saturating_add(step_ms);

        if let Some(batch) = coalescer.poll_ready(now_ms) {
            revision += 1;
            for (path, kind) in &batch.events {
                observed_final.insert(path.clone(), *kind);
            }
            let broadcast = build_bounded_broadcast(
                revision,
                batch.coalesced_raw_count,
                &batch.events,
                vec![EditorEvent::SceneMetaUpdated],
                None,
            )
            .expect("build bounded broadcast");
            let json = serde_json::to_string(&broadcast).expect("serialize broadcast");
            assert!(
                json.len() <= MAX_EVENT_PAYLOAD_BYTES,
                "sim broadcast exceeded 4 KiB: {} bytes",
                json.len()
            );
            assert!(broadcast.to_validated_json().is_ok());
            broadcast_frames.push(json);
        }

        let file_idx = (rng.next_u64() as usize) % file_count;
        let rel_path = format!("scenes/zone_{:02}/chunk_{:03}.ron", file_idx % 10, file_idx);
        let kind = match rng.next_u64() % 5 {
            0 => WatchEventKind::Created,
            4 => WatchEventKind::Removed,
            _ => WatchEventKind::Modified,
        };

        ground_truth.insert(rel_path.clone(), kind);

        coalescer.push(RawWatchEvent {
            timestamp_ms: now_ms,
            rel_path,
            kind,
        });
    }

    // Final settle flush after the burst ends
    now_ms = now_ms.saturating_add(200);
    if let Some(batch) = coalescer.poll_ready(now_ms) {
        revision += 1;
        for (path, kind) in &batch.events {
            observed_final.insert(path.clone(), *kind);
        }
        let broadcast = build_bounded_broadcast(
            revision,
            batch.coalesced_raw_count,
            &batch.events,
            vec![EditorEvent::SceneMetaUpdated],
            None,
        )
        .expect("build final bounded broadcast");
        let json = serde_json::to_string(&broadcast).expect("serialize final broadcast");
        assert!(json.len() <= MAX_EVENT_PAYLOAD_BYTES);
        assert!(broadcast.to_validated_json().is_ok());
        broadcast_frames.push(json);
    }

    assert_eq!(
        observed_final, ground_truth,
        "coalescing replay dropped or altered final file state"
    );
    assert_eq!(coalescer.pending_len(), 0);
    (observed_final, broadcast_frames)
}

#[test]
fn deterministic_event_coalescing_replay_never_exceeds_4kib_or_drops_final_state() {
    let (final_a, frames_a) = run_replay(0xC002_CAFE_BEEF_0001, 5_000, 200);
    let (final_b, frames_b) = run_replay(0xC002_CAFE_BEEF_0001, 5_000, 200);

    assert!(!frames_a.is_empty());
    assert_eq!(final_a.len(), 200);
    assert_eq!(final_a, final_b, "final file state must be deterministic");
    assert_eq!(
        frames_a, frames_b,
        "serialized <= 4 KiB broadcast frames must be byte-identical across replays"
    );
}
