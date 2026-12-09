//! 4-Tier verification suite (`RULE-030`) for `RNDR-05`:
//! Sim-safe progressive asset streamer, `<= 2 ms/frame` GPU upload slicer,
//! `64–256 MiB` LRU eviction, exponential backoff, and placeholder fallback.

use std::collections::{BTreeMap, BTreeSet};

use owo_engine_asset::{
    AssetStreamer, ChunkFetcher, ChunkId, ChunkPriority, ChunkRenderState, ChunkRequestHandle,
    Compression, CoreBootBundle, DEFAULT_FRAME_UPLOAD_BUDGET_US, DEFAULT_LRU_BUDGET_BYTES,
    FetchError, FetchPoll, GpuUploadError, GpuUploadSink, MAX_LRU_BUDGET_BYTES,
    MIN_LRU_BUDGET_BYTES, MeshClass, PackKind, RenderMeshDesc, RenderSectionHeader, RenderVertex,
    SectionPayload, SectionTag, SimBvhNode, SimColliderTri, StreamerConfig, StreamerError,
    UploadSlice, encode_lpak, encode_palette_section, encode_render_section, encode_sim_section,
};
use owo_engine_math::{Fixed, FxVec3};
use owo_engine_sim::{ReferenceInput, ReferenceWorld, SimDriver, SurfaceTag, Triangle};

// ---------------------------------------------------------------------------
// Deterministic .lpak fixture builders (works on both native & wasm32)
// ---------------------------------------------------------------------------

fn build_test_core_lpak(world_seed: u64) -> Vec<u8> {
    let tri = SimColliderTri::from_sim_triangle(Triangle::new(
        FxVec3::new(Fixed::from_int(-20), Fixed::ZERO, Fixed::from_int(-20)),
        FxVec3::new(Fixed::from_int(20), Fixed::ZERO, Fixed::from_int(-20)),
        FxVec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(20)),
        SurfaceTag::Rock,
    ));
    let bvh = vec![SimBvhNode {
        min: [
            Fixed::from_int(-20).to_bits(),
            0,
            Fixed::from_int(-20).to_bits(),
        ],
        max: [
            Fixed::from_int(20).to_bits(),
            0,
            Fixed::from_int(20).to_bits(),
        ],
        left_or_first: 0,
        count: 1,
    }];
    let sim_raw =
        encode_sim_section(world_seed, &[tri], &bvh, &[], "fn on_tick(t) { t + 1 }").expect("sim");
    let palette_raw = encode_palette_section(&[[128, 128, 128, 255]; 256]);
    let fallback_verts = vec![
        RenderVertex {
            pos: [0, 0, 0],
            normal: [0, 32767, 0, 0],
            uv: [0, 0],
            color_rgba: [255, 255, 255, 255],
        },
        RenderVertex {
            pos: [Fixed::from_int(1).to_bits(), 0, 0],
            normal: [0, 32767, 0, 0],
            uv: [65535, 0],
            color_rgba: [255, 255, 255, 255],
        },
        RenderVertex {
            pos: [0, 0, Fixed::from_int(1).to_bits()],
            normal: [0, 32767, 0, 0],
            uv: [0, 65535],
            color_rgba: [255, 255, 255, 255],
        },
    ];
    let fallback_mesh = RenderMeshDesc {
        name_hash: 0x1111_2222_3333_4444,
        vertex_offset: 0,
        vertex_count: 3,
        index_offset: 0,
        index_count: 3,
        mesh_class: MeshClass::Prop as u16,
        texture_index: u16::MAX,
        palette_offset: 0,
        flags: 0,
    };
    let fallback_render =
        encode_render_section(&[fallback_mesh], &fallback_verts, &[0, 1, 2], &[], &[], 256)
            .expect("fallback render");

    let (bytes, _hdr) = encode_lpak(
        PackKind::Core,
        &[
            SectionPayload {
                tag: SectionTag::Sim,
                compression: Compression::Lz4,
                raw_bytes: &sim_raw,
            },
            SectionPayload {
                tag: SectionTag::Palette,
                compression: Compression::None,
                raw_bytes: &palette_raw,
            },
            SectionPayload {
                tag: SectionTag::Render,
                compression: Compression::Lz4,
                raw_bytes: &fallback_render,
            },
        ],
    )
    .expect("encode core.lpak");
    bytes
}

fn build_test_chunk_lpak(
    tag_seed: u32,
    vertex_count: usize,
    declared_vram_bytes: u32,
) -> (ChunkId, Vec<u8>) {
    let vcount = vertex_count.max(3);
    let mut vertices = Vec::with_capacity(vcount);
    for i in 0..vcount {
        let coord = i32::try_from((i % 256) + 1).expect("coord") * 64;
        let shade = u8::try_from((tag_seed.wrapping_add(i as u32)) & 0xFF).unwrap_or(0);
        vertices.push(RenderVertex {
            pos: [coord, 0, coord],
            normal: [0, 32767, 0, 0],
            uv: [0, 0],
            color_rgba: [shade, 128, 64, 255],
        });
    }
    let indices = vec![0u16, 1, 2];
    let mesh = RenderMeshDesc {
        name_hash: u64::from(tag_seed).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        vertex_offset: 0,
        vertex_count: u32::try_from(vertices.len()).expect("vcount u32"),
        index_offset: 0,
        index_count: 3,
        mesh_class: MeshClass::Prop as u16,
        texture_index: u16::MAX,
        palette_offset: 0,
        flags: 0,
    };
    let render_raw =
        encode_render_section(&[mesh], &vertices, &indices, &[], &[], declared_vram_bytes)
            .expect("encode render section");
    let (bytes, hdr) = encode_lpak(
        PackKind::Chunk,
        &[SectionPayload {
            tag: SectionTag::Render,
            compression: Compression::Lz4,
            raw_bytes: &render_raw,
        }],
    )
    .expect("encode chunk.lpak");
    let _ = size_of::<RenderSectionHeader>();
    (ChunkId(hdr.content_hash), bytes)
}

// ---------------------------------------------------------------------------
// Deterministic Mock ChunkFetcher & Mock GpuUploadSink
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
enum MockResponse {
    ReadyAfterPolls { remaining: u32, payload: Vec<u8> },
    FailAfterPolls { remaining: u32, err: FetchError },
}

struct MockFetcher {
    next_handle: u64,
    /// Per-chunk scripted response queue (pops from front on each `start_fetch`;
    /// falls back to `default_payloads` if queue is empty).
    scripts: BTreeMap<ChunkId, Vec<MockResponse>>,
    default_payloads: BTreeMap<ChunkId, Vec<u8>>,
    always_fail: Option<FetchError>,
    in_flight: BTreeMap<ChunkRequestHandle, (ChunkId, MockResponse)>,
    started_order: Vec<ChunkId>,
    cancelled: Vec<ChunkId>,
}

impl MockFetcher {
    fn new() -> Self {
        Self {
            next_handle: 1,
            scripts: BTreeMap::new(),
            default_payloads: BTreeMap::new(),
            always_fail: None,
            in_flight: BTreeMap::new(),
            started_order: Vec::new(),
            cancelled: Vec::new(),
        }
    }

    fn insert_instant(&mut self, id: ChunkId, payload: Vec<u8>) {
        self.default_payloads.insert(id, payload);
    }

    fn push_script(&mut self, id: ChunkId, response: MockResponse) {
        self.scripts.entry(id).or_default().push(response);
    }

    fn active_handles(&self) -> usize {
        self.in_flight.len()
    }
}

impl ChunkFetcher for MockFetcher {
    fn start_fetch(&mut self, chunk_id: ChunkId, filename: &str) -> ChunkRequestHandle {
        assert_eq!(filename, chunk_id.filename());
        let handle = ChunkRequestHandle(self.next_handle);
        self.next_handle += 1;
        self.started_order.push(chunk_id);

        let resp = if let Some(err) = self.always_fail {
            MockResponse::FailAfterPolls { remaining: 0, err }
        } else if let Some(queue) = self.scripts.get_mut(&chunk_id)
            && !queue.is_empty()
        {
            queue.remove(0)
        } else if let Some(payload) = self.default_payloads.get(&chunk_id) {
            MockResponse::ReadyAfterPolls {
                remaining: 0,
                payload: payload.clone(),
            }
        } else {
            MockResponse::FailAfterPolls {
                remaining: 0,
                err: FetchError::NotFound,
            }
        };

        self.in_flight.insert(handle, (chunk_id, resp));
        handle
    }

    fn poll_fetch(&mut self, handle: ChunkRequestHandle) -> FetchPoll {
        let Some((_id, resp)) = self.in_flight.get_mut(&handle) else {
            return FetchPoll::Failed(FetchError::Cancelled);
        };
        match resp {
            MockResponse::ReadyAfterPolls { remaining, payload } => {
                if *remaining > 0 {
                    *remaining -= 1;
                    FetchPoll::Pending
                } else {
                    let bytes = core::mem::take(payload);
                    self.in_flight.remove(&handle);
                    FetchPoll::Ready(bytes)
                }
            }
            MockResponse::FailAfterPolls { remaining, err } => {
                if *remaining > 0 {
                    *remaining -= 1;
                    FetchPoll::Pending
                } else {
                    let e = *err;
                    self.in_flight.remove(&handle);
                    FetchPoll::Failed(e)
                }
            }
        }
    }

    fn cancel_fetch(&mut self, handle: ChunkRequestHandle) {
        if let Some((id, _)) = self.in_flight.remove(&handle) {
            self.cancelled.push(id);
        }
    }
}

struct MockGpuSink {
    us_per_slice: u64,
    slices_uploaded: usize,
    committed: BTreeSet<ChunkId>,
    evicted: Vec<ChunkId>,
    partial_bytes: BTreeMap<ChunkId, usize>,
}

impl MockGpuSink {
    fn new(us_per_slice: u64) -> Self {
        Self {
            us_per_slice,
            slices_uploaded: 0,
            committed: BTreeSet::new(),
            evicted: Vec::new(),
            partial_bytes: BTreeMap::new(),
        }
    }
}

impl GpuUploadSink for MockGpuSink {
    fn upload_slice(&mut self, slice: UploadSlice<'_>) -> Result<u64, GpuUploadError> {
        self.slices_uploaded += 1;
        match slice {
            UploadSlice::Vertices { chunk_id, data, .. }
            | UploadSlice::Indices { chunk_id, data, .. }
            | UploadSlice::TextureBlob { chunk_id, data, .. } => {
                *self.partial_bytes.entry(chunk_id).or_insert(0) += data.len();
                Ok(self.us_per_slice)
            }
            UploadSlice::Commit { chunk_id, .. } => {
                self.committed.insert(chunk_id);
                Ok(self.us_per_slice / 4)
            }
        }
    }

    fn evict_chunk(&mut self, chunk_id: ChunkId) {
        self.committed.remove(&chunk_id);
        self.partial_bytes.remove(&chunk_id);
        self.evicted.push(chunk_id);
    }
}

// ---------------------------------------------------------------------------
// Tier 1: Unit Tests (< 1 s)
// ---------------------------------------------------------------------------

#[test]
fn tier1_core_lpak_instant_boot_and_rejects_chunk_as_core() {
    let core_bytes = build_test_core_lpak(0xCAFE_BABE);
    let bundle = CoreBootBundle::from_core_lpak(&core_bytes).expect("boot core.lpak");
    assert_eq!(bundle.sim.header.world_seed, 0xCAFE_BABE);
    assert_eq!(bundle.sim_hash, bundle.sim.sim_hash);
    assert!(bundle.palette.is_some());
    assert!(bundle.fallback_render.is_some());

    let (_chunk_id, chunk_bytes) = build_test_chunk_lpak(1, 3, 1024);
    let err = CoreBootBundle::from_core_lpak(&chunk_bytes).expect_err("chunk is not core");
    assert_eq!(err, StreamerError::ExpectedCorePack);
}

#[test]
fn tier1_priority_queue_orders_visible_before_occluded_and_nearest_first() {
    let (id_far_vis, bytes_far_vis) = build_test_chunk_lpak(1, 3, 1024);
    let (id_near_occ, bytes_near_occ) = build_test_chunk_lpak(2, 3, 1024);
    let (id_near_vis, bytes_near_vis) = build_test_chunk_lpak(3, 3, 1024);

    let mut fetcher = MockFetcher::new();
    // Hold responses pending for 1 poll so we can observe exact start_fetch order under max_in_flight=1.
    fetcher.push_script(
        id_far_vis,
        MockResponse::ReadyAfterPolls {
            remaining: 1,
            payload: bytes_far_vis,
        },
    );
    fetcher.push_script(
        id_near_occ,
        MockResponse::ReadyAfterPolls {
            remaining: 1,
            payload: bytes_near_occ,
        },
    );
    fetcher.push_script(
        id_near_vis,
        MockResponse::ReadyAfterPolls {
            remaining: 1,
            payload: bytes_near_vis,
        },
    );

    let cfg = StreamerConfig {
        max_in_flight: 1,
        ..StreamerConfig::default()
    };
    let mut streamer = AssetStreamer::new(cfg).expect("valid config");
    let mut sink = MockGpuSink::new(100);

    streamer.set_desired_chunks(&[
        ChunkPriority {
            id: id_far_vis,
            distance_sq: 100,
            visible: true,
        },
        ChunkPriority {
            id: id_near_occ,
            distance_sq: 1,
            visible: false,
        },
        ChunkPriority {
            id: id_near_vis,
            distance_sq: 10,
            visible: true,
        },
    ]);

    for frame in 0..8 {
        streamer.step_frame(frame * 16_667, &mut fetcher, &mut sink);
    }

    assert_eq!(
        fetcher.started_order,
        vec![id_near_vis, id_far_vis, id_near_occ],
        "visible nearest must start before visible far, which must start before occluded near"
    );
}

#[test]
fn tier1_cancellation_aborts_in_flight_and_clears_partial_upload() {
    let (id_a, bytes_a) = build_test_chunk_lpak(10, 4000, 1024 * 1024);
    let mut fetcher = MockFetcher::new();
    // Stays pending for 10 polls so we can cancel mid-flight.
    fetcher.push_script(
        id_a,
        MockResponse::ReadyAfterPolls {
            remaining: 10,
            payload: bytes_a.clone(),
        },
    );

    let mut streamer = AssetStreamer::new(StreamerConfig::default()).expect("config");
    let mut sink = MockGpuSink::new(800);

    streamer.set_desired_chunks(&[ChunkPriority {
        id: id_a,
        distance_sq: 5,
        visible: true,
    }]);
    streamer.step_frame(0, &mut fetcher, &mut sink);
    assert_eq!(fetcher.active_handles(), 1);

    // Cancel via explicit cancel_chunk.
    streamer.cancel_chunk(id_a, &mut fetcher, &mut sink);
    assert_eq!(fetcher.active_handles(), 0);
    assert_eq!(fetcher.cancelled, vec![id_a]);
    assert!(matches!(
        streamer.chunk_render_state(id_a),
        ChunkRenderState::Placeholder
    ));

    // Now test cancelling mid-upload (after partial GPU slice uploaded, before Commit).
    let cfg = StreamerConfig {
        frame_upload_budget_us: 1_000,
        upload_slice_bytes: 4_096,
        decode_cost_us: 100,
        ..StreamerConfig::default()
    };
    let mut streamer2 = AssetStreamer::new(cfg).expect("config");
    let mut fetcher2 = MockFetcher::new();
    fetcher2.insert_instant(id_a, bytes_a);
    let mut sink2 = MockGpuSink::new(500);

    streamer2.set_desired_chunks(&[ChunkPriority {
        id: id_a,
        distance_sq: 5,
        visible: true,
    }]);
    let report = streamer2.step_frame(0, &mut fetcher2, &mut sink2);
    assert!(report.slices_uploaded > 0);
    assert_eq!(report.chunks_committed, 0, "should pause mid-upload");

    // Remove from desired set -> cancels partial upload and evicts partial GPU state.
    streamer2.set_desired_chunks(&[]);
    streamer2.step_frame(16_667, &mut fetcher2, &mut sink2);
    assert!(sink2.evicted.contains(&id_a));
    assert!(matches!(
        streamer2.chunk_render_state(id_a),
        ChunkRenderState::Placeholder
    ));
}

#[test]
fn tier1_upload_budget_slicer_enforces_2ms_per_frame() {
    // 4000 vertices * 28 bytes = 112,000 bytes -> ~18 slices of 6,400 bytes.
    let (id_big, bytes_big) = build_test_chunk_lpak(42, 4_000, 1024 * 1024);
    let mut fetcher = MockFetcher::new();
    fetcher.insert_instant(id_big, bytes_big);

    let cfg = StreamerConfig {
        frame_upload_budget_us: DEFAULT_FRAME_UPLOAD_BUDGET_US, // 2_000 us = 2 ms
        upload_slice_bytes: 6_400,
        decode_cost_us: 200,
        ..StreamerConfig::default()
    };
    let mut streamer = AssetStreamer::new(cfg).expect("config");
    // Each slice costs 400 us -> at most 4-5 slices per 2_000 us frame.
    let mut sink = MockGpuSink::new(400);

    streamer.set_desired_chunks(&[ChunkPriority {
        id: id_big,
        distance_sq: 1,
        visible: true,
    }]);

    let mut frames = 0u64;
    while matches!(
        streamer.chunk_render_state(id_big),
        ChunkRenderState::Placeholder
    ) {
        let rep = streamer.step_frame(frames * 16_667, &mut fetcher, &mut sink);
        assert!(
            rep.spent_us <= DEFAULT_FRAME_UPLOAD_BUDGET_US,
            "frame {frames} exceeded 2ms budget: {} us",
            rep.spent_us
        );
        frames += 1;
        assert!(frames < 50, "upload did not converge within 50 frames");
    }
    assert!(
        frames >= 3,
        "large chunk should span multiple <=2ms frames (took {frames})"
    );
    assert!(sink.committed.contains(&id_big));
    assert!(matches!(
        streamer.chunk_render_state(id_big),
        ChunkRenderState::Resident(_)
    ));
}

#[test]
fn tier1_lru_eviction_enforces_64_to_256_mb_budget() {
    // Config validation: < 64 MiB or > 256 MiB rejected.
    let too_small = StreamerConfig {
        vram_budget_bytes: MIN_LRU_BUDGET_BYTES - 1,
        ..StreamerConfig::default()
    };
    assert_eq!(
        AssetStreamer::new(too_small).unwrap_err(),
        StreamerError::InvalidVramBudget {
            bytes: MIN_LRU_BUDGET_BYTES - 1,
            min: MIN_LRU_BUDGET_BYTES,
            max: MAX_LRU_BUDGET_BYTES,
        }
    );

    let too_large = StreamerConfig {
        vram_budget_bytes: MAX_LRU_BUDGET_BYTES + 1,
        ..StreamerConfig::default()
    };
    assert_eq!(
        AssetStreamer::new(too_large).unwrap_err(),
        StreamerError::InvalidVramBudget {
            bytes: MAX_LRU_BUDGET_BYTES + 1,
            min: MIN_LRU_BUDGET_BYTES,
            max: MAX_LRU_BUDGET_BYTES,
        }
    );

    // 64 MiB budget with three 32 MiB chunks -> third chunk must evict LRU chunk.
    let chunk_size = 32 * 1024 * 1024u32;
    let (id1, b1) = build_test_chunk_lpak(101, 3, chunk_size);
    let (id2, b2) = build_test_chunk_lpak(102, 3, chunk_size);
    let (id3, b3) = build_test_chunk_lpak(103, 3, chunk_size);

    let mut fetcher = MockFetcher::new();
    fetcher.insert_instant(id1, b1);
    fetcher.insert_instant(id2, b2);
    fetcher.insert_instant(id3, b3);

    let cfg = StreamerConfig {
        vram_budget_bytes: MIN_LRU_BUDGET_BYTES, // 64 MiB
        ..StreamerConfig::default()
    };
    let mut streamer = AssetStreamer::new(cfg).expect("64 MiB config");
    let mut sink = MockGpuSink::new(50);

    // Frame 0: load id1.
    streamer.set_desired_chunks(&[ChunkPriority {
        id: id1,
        distance_sq: 1,
        visible: true,
    }]);
    streamer.step_frame(0, &mut fetcher, &mut sink);
    assert!(matches!(
        streamer.chunk_render_state(id1),
        ChunkRenderState::Resident(_)
    ));

    // Frame 1: load id2 (id1 not in desired -> older LRU).
    streamer.set_desired_chunks(&[ChunkPriority {
        id: id2,
        distance_sq: 1,
        visible: true,
    }]);
    streamer.step_frame(16_667, &mut fetcher, &mut sink);
    assert!(matches!(
        streamer.chunk_render_state(id2),
        ChunkRenderState::Resident(_)
    ));
    assert_eq!(streamer.resident_bytes(), 64 * 1024 * 1024);

    // Frame 2: touch id2 (still visible) and load id3 -> must evict id1, keep id2 & id3.
    streamer.set_desired_chunks(&[
        ChunkPriority {
            id: id2,
            distance_sq: 1,
            visible: true,
        },
        ChunkPriority {
            id: id3,
            distance_sq: 2,
            visible: true,
        },
    ]);
    let rep = streamer.step_frame(33_334, &mut fetcher, &mut sink);
    assert_eq!(rep.chunks_evicted, 1);
    assert!(sink.evicted.contains(&id1));
    assert!(matches!(
        streamer.chunk_render_state(id1),
        ChunkRenderState::Placeholder
    ));
    assert!(matches!(
        streamer.chunk_render_state(id2),
        ChunkRenderState::Resident(_)
    ));
    assert!(matches!(
        streamer.chunk_render_state(id3),
        ChunkRenderState::Resident(_)
    ));
    assert!(streamer.resident_bytes() <= MIN_LRU_BUDGET_BYTES);
}

#[test]
fn tier1_exponential_backoff_and_placeholder_fallback() {
    let (id, bytes) = build_test_chunk_lpak(77, 3, 4096);
    let mut fetcher = MockFetcher::new();
    // Fail 3 times, then succeed on 4th attempt.
    fetcher.push_script(
        id,
        MockResponse::FailAfterPolls {
            remaining: 0,
            err: FetchError::Network,
        },
    );
    fetcher.push_script(
        id,
        MockResponse::FailAfterPolls {
            remaining: 0,
            err: FetchError::Timeout,
        },
    );
    fetcher.push_script(
        id,
        MockResponse::FailAfterPolls {
            remaining: 0,
            err: FetchError::Network,
        },
    );
    fetcher.push_script(
        id,
        MockResponse::ReadyAfterPolls {
            remaining: 0,
            payload: bytes,
        },
    );

    let cfg = StreamerConfig {
        backoff_base_us: 100_000, // 100 ms
        backoff_max_us: 1_000_000,
        max_retries: 4,
        ..StreamerConfig::default()
    };
    let mut streamer = AssetStreamer::new(cfg).expect("config");
    let mut sink = MockGpuSink::new(50);

    streamer.set_desired_chunks(&[ChunkPriority {
        id,
        distance_sq: 1,
        visible: true,
    }]);

    // t = 0: attempt 1 fails -> next retry at t = 100_000 us.
    let r0 = streamer.step_frame(0, &mut fetcher, &mut sink);
    assert_eq!(r0.fetch_failures, 1);
    assert_eq!(fetcher.started_order.len(), 1);
    assert!(matches!(
        streamer.chunk_render_state(id),
        ChunkRenderState::Placeholder
    ));

    // t = 99_999: still in backoff -> no fetch started.
    streamer.step_frame(99_999, &mut fetcher, &mut sink);
    assert_eq!(fetcher.started_order.len(), 1);

    // t = 100_000: attempt 2 fails -> next retry at t = 100_000 + 200_000 = 300_000 us.
    let r1 = streamer.step_frame(100_000, &mut fetcher, &mut sink);
    assert_eq!(r1.fetch_failures, 1);
    assert_eq!(fetcher.started_order.len(), 2);

    // t = 299_999: still in backoff.
    streamer.step_frame(299_999, &mut fetcher, &mut sink);
    assert_eq!(fetcher.started_order.len(), 2);

    // t = 300_000: attempt 3 fails -> next retry at t = 300_000 + 400_000 = 700_000 us.
    let r2 = streamer.step_frame(300_000, &mut fetcher, &mut sink);
    assert_eq!(r2.fetch_failures, 1);
    assert_eq!(fetcher.started_order.len(), 3);

    // t = 700_000: attempt 4 succeeds -> Resident!
    let r3 = streamer.step_frame(700_000, &mut fetcher, &mut sink);
    assert_eq!(r3.chunks_committed, 1);
    assert!(matches!(
        streamer.chunk_render_state(id),
        ChunkRenderState::Resident(_)
    ));
}

#[test]
fn tier1_corrupt_or_mismatched_hash_chunk_fails_closed() {
    let (id, mut bytes) = build_test_chunk_lpak(88, 3, 4096);
    // Flip a byte in the payload -> content hash mismatch.
    let last = bytes.len() - 1;
    bytes[last] ^= 0xFF;

    let mut fetcher = MockFetcher::new();
    fetcher.insert_instant(id, bytes);

    let cfg = StreamerConfig {
        max_retries: 2,
        backoff_base_us: 10_000,
        ..StreamerConfig::default()
    };
    let mut streamer = AssetStreamer::new(cfg).expect("config");
    let mut sink = MockGpuSink::new(50);

    streamer.set_desired_chunks(&[ChunkPriority {
        id,
        distance_sq: 1,
        visible: true,
    }]);

    let rep = streamer.step_frame(0, &mut fetcher, &mut sink);
    assert_eq!(rep.corrupt_payloads, 1);
    assert_eq!(rep.chunks_committed, 0);
    assert!(matches!(
        streamer.chunk_render_state(id),
        ChunkRenderState::Placeholder
    ));

    // Also verify a valid Core pack returned for a ChunkId is rejected fail-closed.
    let core_bytes = build_test_core_lpak(123);
    let (id2, _good) = build_test_chunk_lpak(89, 3, 4096);
    fetcher.insert_instant(id2, core_bytes);
    streamer.set_desired_chunks(&[ChunkPriority {
        id: id2,
        distance_sq: 1,
        visible: true,
    }]);
    let rep2 = streamer.step_frame(20_000, &mut fetcher, &mut sink);
    assert_eq!(rep2.corrupt_payloads, 1);
    assert!(matches!(
        streamer.chunk_render_state(id2),
        ChunkRenderState::Placeholder
    ));
}

#[test]
fn tier1_ratchet_cold_start_budget_exhaustion_and_config_bounds() {
    // Reject decode_cost_us > frame_upload_budget_us fail-closed.
    let bad_cfg = StreamerConfig {
        frame_upload_budget_us: 2_000,
        decode_cost_us: 2_001,
        ..StreamerConfig::default()
    };
    assert_eq!(
        AssetStreamer::new(bad_cfg).unwrap_err(),
        StreamerError::DecodeCostExceedsFrameBudget {
            decode_cost_us: 2_001,
            frame_upload_budget_us: 2_000,
        }
    );

    // Cold-start decode exhausting exact 2_000 us budget must NOT run any Step 5 upload slice.
    let (id, bytes) = build_test_chunk_lpak(91, 64, 4096);
    let mut fetcher = MockFetcher::new();
    fetcher.insert_instant(id, bytes);

    let cfg = StreamerConfig {
        frame_upload_budget_us: 2_000,
        decode_cost_us: 2_000,
        ..StreamerConfig::default()
    };
    let mut streamer = AssetStreamer::new(cfg).expect("valid config");
    let mut sink = MockGpuSink::new(500);

    streamer.set_desired_chunks(&[ChunkPriority {
        id,
        distance_sq: 1,
        visible: true,
    }]);

    // Frame 0: decode consumes exact 2_000 us -> 0 upload slices must run this frame.
    let r0 = streamer.step_frame(100_000, &mut fetcher, &mut sink);
    assert_eq!(r0.spent_us, 2_000);
    assert_eq!(r0.slices_uploaded, 0);
    assert!(matches!(
        streamer.chunk_render_state(id),
        ChunkRenderState::Placeholder
    ));

    // Frame 1 (with non-monotonic now_us rollback): uploads cleanly and commits within 2_000 us.
    let r1 = streamer.step_frame(50_000, &mut fetcher, &mut sink);
    assert!(r1.spent_us <= 2_000);
    assert_eq!(r1.chunks_committed, 1);
    assert!(matches!(
        streamer.chunk_render_state(id),
        ChunkRenderState::Resident(_)
    ));
}

// ---------------------------------------------------------------------------
// Tier 2: Integration Tests (1–5 s)
// ---------------------------------------------------------------------------

#[test]
fn tier2_fault_injection_dropped_chunks_500ms_jitter_and_eviction_thrash() {
    // 8 chunks of 16 MiB each against a 64 MiB VRAM budget -> guaranteed eviction thrash.
    let mut chunks = Vec::new();
    let mut fetcher = MockFetcher::new();
    for i in 0..8u32 {
        let (id, bytes) = build_test_chunk_lpak(200 + i, 1_200, 16 * 1024 * 1024);
        match i {
            // Chunks 0, 1: 500 ms jitter (~30 frames at 60 Hz) then ready.
            0 | 1 => fetcher.push_script(
                id,
                MockResponse::ReadyAfterPolls {
                    remaining: 30,
                    payload: bytes.clone(),
                },
            ),
            // Chunks 2, 3: drop twice, then arrive.
            2 | 3 => {
                fetcher.push_script(
                    id,
                    MockResponse::FailAfterPolls {
                        remaining: 2,
                        err: FetchError::Network,
                    },
                );
                fetcher.push_script(
                    id,
                    MockResponse::FailAfterPolls {
                        remaining: 1,
                        err: FetchError::Timeout,
                    },
                );
                fetcher.push_script(
                    id,
                    MockResponse::ReadyAfterPolls {
                        remaining: 5,
                        payload: bytes.clone(),
                    },
                );
            }
            // Chunk 4: always dropped (permanently placeholder).
            4 => {
                for _ in 0..10 {
                    fetcher.push_script(
                        id,
                        MockResponse::FailAfterPolls {
                            remaining: 1,
                            err: FetchError::NotFound,
                        },
                    );
                }
            }
            // Chunks 5, 6, 7: fast arrival to force eviction thrash.
            _ => {}
        }
        if i != 4 {
            fetcher.insert_instant(id, bytes);
        }
        chunks.push(id);
    }

    let cfg = StreamerConfig {
        vram_budget_bytes: MIN_LRU_BUDGET_BYTES, // 64 MiB
        frame_upload_budget_us: DEFAULT_FRAME_UPLOAD_BUDGET_US, // 2 ms
        upload_slice_bytes: 8_192,
        decode_cost_us: 150,
        backoff_base_us: 50_000,
        backoff_max_us: 500_000,
        max_retries: 5,
        max_in_flight: 4,
    };
    let mut streamer = AssetStreamer::new(cfg).expect("config");
    let mut sink = MockGpuSink::new(350);

    let mut total_evictions = 0usize;
    let mut total_commits = 0usize;

    for frame in 0..200u64 {
        // Rotate camera window across chunks to trigger eviction thrash.
        let base = usize::try_from((frame / 15) % 8).expect("idx");
        let desired: Vec<ChunkPriority> = (0..5)
            .map(|offset| {
                let idx = (base + offset) % 8;
                ChunkPriority {
                    id: chunks[idx],
                    distance_sq: u64::try_from(offset * 10 + 1).expect("dist"),
                    visible: offset < 3,
                }
            })
            .collect();
        streamer.set_desired_chunks(&desired);

        let rep = streamer.step_frame(frame * 16_667, &mut fetcher, &mut sink);
        assert!(
            rep.spent_us <= DEFAULT_FRAME_UPLOAD_BUDGET_US,
            "frame {frame} hitched: {} us > 2000 us",
            rep.spent_us
        );
        assert!(
            streamer.resident_bytes() <= MIN_LRU_BUDGET_BYTES,
            "VRAM budget exceeded: {} > {}",
            streamer.resident_bytes(),
            MIN_LRU_BUDGET_BYTES
        );
        // Permanently dropped chunk 4 must always safely render as Placeholder.
        assert!(matches!(
            streamer.chunk_render_state(chunks[4]),
            ChunkRenderState::Placeholder
        ));
        total_evictions += rep.chunks_evicted;
        total_commits += rep.chunks_committed;
    }

    assert!(total_commits >= 4, "expected healthy chunks to commit");
    assert!(
        total_evictions >= 1,
        "expected LRU eviction under 64 MiB thrash"
    );
}

// ---------------------------------------------------------------------------
// Tier 3: Sim Determinism (2–10 s)
// ---------------------------------------------------------------------------

fn run_sim_with_streamer_scenario(
    core_bytes: &[u8],
    chunks: &[(ChunkId, Vec<u8>)],
    mut fetcher: MockFetcher,
) -> ([u8; 32], [u8; 32]) {
    let bundle = CoreBootBundle::from_core_lpak(core_bytes).expect("boot core.lpak");
    let seed = bundle.sim.header.world_seed;
    let world = ReferenceWorld::new(seed, bundle.sim_hash);
    let mut driver = SimDriver::new(world, ReferenceInput::default()).expect("sim driver");

    let mut streamer = AssetStreamer::new(StreamerConfig {
        vram_budget_bytes: DEFAULT_LRU_BUDGET_BYTES,
        ..StreamerConfig::default()
    })
    .expect("streamer");
    let mut sink = MockGpuSink::new(250);

    for tick in 0..500u64 {
        // Drive streaming concurrently with sim ticks.
        let desired: Vec<ChunkPriority> = chunks
            .iter()
            .enumerate()
            .map(|(i, (id, _))| ChunkPriority {
                id: *id,
                distance_sq: ((tick + i as u64) % 7) * 25,
                visible: (tick + i as u64).is_multiple_of(2),
            })
            .collect();
        streamer.set_desired_chunks(&desired);
        let _ = streamer.step_frame(tick * 16_667, &mut fetcher, &mut sink);

        // Step deterministic simulation using canonical input only.
        let input = ReferenceInput {
            move_x: i16::try_from((tick % 5) as i32 - 2).unwrap_or(0),
            move_y: i16::try_from((tick % 3) as i32 - 1).unwrap_or(0),
            buttons: u32::try_from(tick & 0xF).unwrap_or(0),
        };
        driver.set_input(input);
        let _ = driver.tick();
    }

    (driver.state_hash(), driver.chain_hash())
}

#[test]
fn tier3_sim_chain_hash_invariant_under_100pct_failure_vs_100pct_instant_load() {
    let core_bytes = build_test_core_lpak(0xDEAD_BEEF_1234_5678);
    let chunks: Vec<(ChunkId, Vec<u8>)> = (0..6u32)
        .map(|i| build_test_chunk_lpak(300 + i, 500, 32 * 1024 * 1024))
        .collect();

    // Scenario A: 100% instant chunk loads.
    let mut fetcher_instant = MockFetcher::new();
    for (id, bytes) in &chunks {
        fetcher_instant.insert_instant(*id, bytes.clone());
    }
    let (state_instant, chain_instant) =
        run_sim_with_streamer_scenario(&core_bytes, &chunks, fetcher_instant);

    // Scenario B: 100% chunk fetch failures.
    let mut fetcher_fail = MockFetcher::new();
    fetcher_fail.always_fail = Some(FetchError::Network);
    let (state_fail, chain_fail) =
        run_sim_with_streamer_scenario(&core_bytes, &chunks, fetcher_fail);

    // Scenario C: chaotic jitter + corrupt payloads.
    let mut fetcher_chaos = MockFetcher::new();
    for (idx, (id, bytes)) in chunks.iter().enumerate() {
        let mut corrupt = bytes.clone();
        if idx % 2 == 0 {
            let last = corrupt.len() - 1;
            corrupt[last] ^= 0x5A;
        }
        fetcher_chaos.push_script(
            *id,
            MockResponse::ReadyAfterPolls {
                remaining: u32::try_from(idx * 7).unwrap_or(0),
                payload: corrupt,
            },
        );
    }
    let (state_chaos, chain_chaos) =
        run_sim_with_streamer_scenario(&core_bytes, &chunks, fetcher_chaos);

    assert_eq!(
        state_instant, state_fail,
        "state_hash drifted on 100% fetch failure"
    );
    assert_eq!(
        chain_instant, chain_fail,
        "chain_hash drifted on 100% fetch failure"
    );
    assert_eq!(
        state_instant, state_chaos,
        "state_hash drifted under chaotic streaming"
    );
    assert_eq!(
        chain_instant, chain_chaos,
        "chain_hash drifted under chaotic streaming"
    );
}

// ---------------------------------------------------------------------------
// Tier 4: Agent Fuzzing (chaotic arrivals, corrupt payloads, camera teleports)
// ---------------------------------------------------------------------------

struct SplitMix64(u64);

impl SplitMix64 {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

#[test]
fn tier4_fuzz_chaotic_arrivals_corrupt_payloads_and_camera_teleports() {
    let core_bytes = build_test_core_lpak(0xF00D_F00D);
    let bundle = CoreBootBundle::from_core_lpak(&core_bytes).expect("boot core");

    // Baseline sim without any streamer.
    let mut baseline_driver = SimDriver::new(
        ReferenceWorld::new(bundle.sim.header.world_seed, bundle.sim_hash),
        ReferenceInput::default(),
    )
    .expect("baseline driver");

    // Sim running alongside chaotic fuzzed streamer.
    let mut fuzzed_driver = SimDriver::new(
        ReferenceWorld::new(bundle.sim.header.world_seed, bundle.sim_hash),
        ReferenceInput::default(),
    )
    .expect("fuzzed driver");

    let chunks: Vec<(ChunkId, Vec<u8>)> = (0..24u32)
        .map(|i| build_test_chunk_lpak(500 + i, 300, 16 * 1024 * 1024))
        .collect();

    let mut rng = SplitMix64(0x1337_C0DE_CAFE_BABE);
    let mut fetcher = MockFetcher::new();
    for (id, bytes) in &chunks {
        fetcher.insert_instant(*id, bytes.clone());
    }

    let cfg = StreamerConfig {
        vram_budget_bytes: MIN_LRU_BUDGET_BYTES, // 64 MiB
        frame_upload_budget_us: DEFAULT_FRAME_UPLOAD_BUDGET_US,
        upload_slice_bytes: 4_096,
        decode_cost_us: 100,
        backoff_base_us: 16_000,
        backoff_max_us: 256_000,
        max_retries: 3,
        max_in_flight: 6,
    };
    let mut streamer = AssetStreamer::new(cfg).expect("streamer");
    let mut sink = MockGpuSink::new(200);

    for frame in 0..2_000u64 {
        // Inject chaotic scripts (out-of-order delays, corrupt bytes, truncations, drops).
        let target_idx = usize::try_from(rng.next_u64() % chunks.len() as u64).expect("idx");
        let (target_id, ref target_bytes) = chunks[target_idx];
        match rng.next_u64() % 5 {
            0 => {
                // Corrupt random byte.
                let mut bad = target_bytes.clone();
                let pos = usize::try_from(rng.next_u64() % bad.len() as u64).expect("pos");
                bad[pos] ^= 0xAA;
                fetcher.push_script(
                    target_id,
                    MockResponse::ReadyAfterPolls {
                        remaining: u32::try_from(rng.next_u64() % 4).unwrap_or(0),
                        payload: bad,
                    },
                );
            }
            1 => {
                // Truncated payload.
                let cut = usize::try_from(rng.next_u64() % target_bytes.len() as u64).expect("cut");
                fetcher.push_script(
                    target_id,
                    MockResponse::ReadyAfterPolls {
                        remaining: 0,
                        payload: target_bytes[..cut].to_vec(),
                    },
                );
            }
            2 => {
                // Network drop.
                fetcher.push_script(
                    target_id,
                    MockResponse::FailAfterPolls {
                        remaining: u32::try_from(rng.next_u64() % 3).unwrap_or(0),
                        err: FetchError::Network,
                    },
                );
            }
            _ => {
                // Chaotic delayed valid arrival.
                fetcher.push_script(
                    target_id,
                    MockResponse::ReadyAfterPolls {
                        remaining: u32::try_from(rng.next_u64() % 8).unwrap_or(0),
                        payload: target_bytes.clone(),
                    },
                );
            }
        }

        // Continuous camera teleport: pick 6 random chunks with random distances/visibility.
        let mut desired = Vec::with_capacity(6);
        for _ in 0..6 {
            let idx = usize::try_from(rng.next_u64() % chunks.len() as u64).expect("idx");
            desired.push(ChunkPriority {
                id: chunks[idx].0,
                distance_sq: rng.next_u64() % 10_000,
                visible: (rng.next_u64() & 1) == 0,
            });
        }
        streamer.set_desired_chunks(&desired);

        // Occasional explicit cancel.
        if frame.is_multiple_of(17) {
            let cancel_idx = usize::try_from(rng.next_u64() % chunks.len() as u64).expect("idx");
            streamer.cancel_chunk(chunks[cancel_idx].0, &mut fetcher, &mut sink);
        }

        let rep = streamer.step_frame(frame * 16_667, &mut fetcher, &mut sink);
        assert!(rep.spent_us <= DEFAULT_FRAME_UPLOAD_BUDGET_US);
        assert!(streamer.resident_bytes() <= MIN_LRU_BUDGET_BYTES);
        assert!(fetcher.active_handles() <= cfg.max_in_flight);

        // Step both sims identically.
        let input = ReferenceInput {
            move_x: i16::try_from((rng.next_u64() % 5) as i32 - 2).unwrap_or(0),
            move_y: i16::try_from((rng.next_u64() % 5) as i32 - 2).unwrap_or(0),
            buttons: u32::try_from(rng.next_u64() & 0xFF).unwrap_or(0),
        };
        baseline_driver.set_input(input);
        let _ = baseline_driver.tick();
        fuzzed_driver.set_input(input);
        let _ = fuzzed_driver.tick();
    }

    // Drain/cancel everything -> verify zero leaked in-flight handles.
    streamer.set_desired_chunks(&[]);
    streamer.step_frame(2_000 * 16_667, &mut fetcher, &mut sink);
    assert_eq!(
        fetcher.active_handles(),
        0,
        "leaked in-flight fetch handles"
    );

    assert_eq!(
        baseline_driver.state_hash(),
        fuzzed_driver.state_hash(),
        "fuzzed streaming perturbed SIM state_hash"
    );
    assert_eq!(
        baseline_driver.chain_hash(),
        fuzzed_driver.chain_hash(),
        "fuzzed streaming perturbed SIM chain_hash"
    );
}
