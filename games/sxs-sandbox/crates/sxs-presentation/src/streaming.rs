//! Sim-safe progressive 4-biome chunk streamer and 1D Palette LUT selector (`GAME-03`).
//!
//! Wraps `owo-engine-asset` [`CoreBootBundle`] + [`AssetStreamer`] in a strictly read-only
//! presentation shell: visual chunk streaming, LRU eviction (`64–256 MiB`), rapid teleports,
//! and fetch faults can never mutate `SxsWorld` or alter `SIM` hashes.

use owo_engine_asset::{
    AssetStreamer, ChunkFetcher, ChunkRenderState, CoreBootBundle, FrameReport, GpuUploadSink,
    StreamerConfig, StreamerError,
};
use owo_engine_math::WorldVec3;
use owo_engine_render::PaletteLut;
use sxs_sandbox::{
    BIOME_COUNT, BiomeChunkMap, BiomeId, GameConfig, biome_at_world_pos, biome_palette,
    chunk_priorities_for_pos,
};

/// Default camera visibility radius in meters for prioritizing streaming biome chunks.
pub const DEFAULT_BIOME_VISIBLE_RADIUS_M: u32 = 300;

/// Progressive 4-biome streaming manager backed by `RNDR-05` [`AssetStreamer`].
pub struct BiomeStreamer {
    core: CoreBootBundle,
    streamer: AssetStreamer,
    biome_chunks: BiomeChunkMap,
    base_palette: PaletteLut,
    biome_palettes: [PaletteLut; BIOME_COUNT],
}

impl BiomeStreamer {
    /// Boot from `core.lpak` bytes and configure [`AssetStreamer`] from `game.toml` memory budgets.
    ///
    /// Fails closed via [`StreamerError::InvalidVramBudget`] if `config.memory.lru_cache_mb` lies
    /// outside the `64..=256 MiB` `RNDR-05` ceiling.
    pub fn boot(
        core_lpak_bytes: &[u8],
        biome_chunks: BiomeChunkMap,
        config: &GameConfig,
    ) -> Result<Self, StreamerError> {
        let vram_budget_bytes = (config.memory.lru_cache_mb as usize).saturating_mul(1024 * 1024);
        let frame_upload_budget_us = u64::from(config.memory.frame_decode_budget_ms) * 1_000;
        let streamer_cfg = StreamerConfig {
            vram_budget_bytes,
            frame_upload_budget_us,
            ..StreamerConfig::default()
        };

        let core = CoreBootBundle::from_core_lpak(core_lpak_bytes)?;
        let streamer = AssetStreamer::new(streamer_cfg)?;

        let base_palette = match core.palette.as_ref() {
            Some(pal) => PaletteLut::from_lpak_palette(pal),
            None => PaletteLut::default_retro(),
        };
        let biome_palettes = [
            PaletteLut::new(biome_palette(BiomeId::RedRockCanyon)),
            PaletteLut::new(biome_palette(BiomeId::DesertDunes)),
            PaletteLut::new(biome_palette(BiomeId::AlpineMudForest)),
            PaletteLut::new(biome_palette(BiomeId::GlacierRidge)),
        ];

        Ok(Self {
            core,
            streamer,
            biome_chunks,
            base_palette,
            biome_palettes,
        })
    }

    /// Immutable `core.lpak` boot bundle (`SIM` + base palette + fallback placeholders).
    #[inline]
    pub fn core_bundle(&self) -> &CoreBootBundle {
        &self.core
    }

    /// Immutable `SIM` section hash from `core.lpak`.
    #[inline]
    pub fn sim_hash(&self) -> [u8; 32] {
        self.core.sim_hash
    }

    /// Current committed VRAM bytes tracked by the `64–256 MiB` LRU cache.
    #[inline]
    pub fn resident_vram_bytes(&self) -> usize {
        self.streamer.resident_bytes()
    }

    /// Configured LRU VRAM budget ceiling in bytes.
    #[inline]
    pub fn vram_budget_bytes(&self) -> usize {
        self.streamer.config().vram_budget_bytes
    }

    /// Number of currently resident biome chunks.
    #[inline]
    pub fn resident_chunk_count(&self) -> usize {
        self.streamer.resident_count()
    }

    /// Resolve which biome the camera/vehicle currently occupies.
    #[inline]
    pub const fn active_biome(cam_pos: WorldVec3) -> BiomeId {
        biome_at_world_pos(cam_pos)
    }

    /// Query the renderable state of a biome chunk (`Resident` or `Placeholder` fallback).
    #[inline]
    pub fn biome_render_state(&self, biome: BiomeId) -> ChunkRenderState<'_> {
        self.streamer
            .chunk_render_state(self.biome_chunks.get(biome))
    }

    /// Return the active 1D [`PaletteLut`] for `biome` when resident, or the `core.lpak`
    /// base palette while falling back to placeholders.
    #[inline]
    pub fn active_palette_for(&self, biome: BiomeId) -> &PaletteLut {
        match self.biome_render_state(biome) {
            ChunkRenderState::Resident(_) => &self.biome_palettes[biome.index()],
            ChunkRenderState::Placeholder => &self.base_palette,
        }
    }

    /// Cancel any in-flight work or failed/backoff state for `biome` so a future frame can
    /// re-fetch it cleanly (does not evict an already-resident biome chunk).
    pub fn retry_biome<F: ChunkFetcher, S: GpuUploadSink>(
        &mut self,
        biome: BiomeId,
        fetcher: &mut F,
        sink: &mut S,
    ) {
        self.streamer
            .cancel_chunk(self.biome_chunks.get(biome), fetcher, sink);
    }

    /// Update desired biome priorities from the read-only camera/chassis position and advance
    /// streaming by one frame (`<= 2 ms/frame` decode + GPU upload budget).
    pub fn step_for_camera<F: ChunkFetcher, S: GpuUploadSink>(
        &mut self,
        cam_pos: WorldVec3,
        now_us: u64,
        fetcher: &mut F,
        sink: &mut S,
    ) -> FrameReport {
        let desired =
            chunk_priorities_for_pos(cam_pos, &self.biome_chunks, DEFAULT_BIOME_VISIBLE_RADIUS_M);
        self.streamer.set_desired_chunks(&desired);
        self.streamer.step_frame(now_us, fetcher, sink)
    }
}
