//! Shared `#[repr(C)]` `.lpak` schema, `SIM`/`RENDER` split, PS1/N64 offline baker,
//! bounded zero-panic decoder, and sim-safe progressive chunk streamer for OwO Engine.

#[cfg(not(target_arch = "wasm32"))]
pub mod baker;
pub mod budget;
pub mod codec;
pub mod error;
pub mod schema;
pub mod sim_bvh;
pub mod streamer;

#[cfg(not(target_arch = "wasm32"))]
pub use baker::{
    BakeOutput, BakedChunk, BakerInput, ChunkInput, GlbMeshInput, RawTextureInput, bake_project,
    extract_sim_colliders_from_glb,
};
pub use budget::{
    BakeBudgets, DEFAULT_MAX_CHUNK_VRAM_BYTES, DEFAULT_MAX_CORE_PACK_BYTES, DEFAULT_MAX_HERO_TRIS,
    DEFAULT_MAX_LOCAL_COORD, DEFAULT_MAX_PROP_TRIS, DEFAULT_MAX_SCENE_TRIS,
    DEFAULT_MAX_TEXTURE_DIM, MeshClass, PbrChannel, TextureFilter, is_valid_local_coord_bits,
};
pub use codec::{
    DecodedPaletteSection, DecodedRenderSection, DecodedSimSection, LpakArchive, SectionPayload,
    chunk_filename, encode_lpak, encode_palette_section, encode_render_section, encode_sim_section,
};
pub use error::{BakeError, LpakError};
pub use schema::{
    Compression, LPAK_MAGIC, LPAK_VERSION, LpakHeader, MAX_SECTION_RAW_BYTES, MAX_SECTIONS,
    PALETTE_BYTES, PALETTE_ENTRIES, PackKind, RENDER_SECTION_VERSION, RenderMeshDesc,
    RenderSectionHeader, RenderTextureDesc, RenderVertex, SIM_SECTION_VERSION, SectionEntry,
    SectionTag, SimBvhNode, SimColliderTri, SimSectionHeader, SimTrigger, hash_asset_name,
};
pub use sim_bvh::build_static_bvh;
pub use streamer::{
    AssetStreamer, ChunkFetcher, ChunkId, ChunkPriority, ChunkRenderState, ChunkRequestHandle,
    CoreBootBundle, DEFAULT_BACKOFF_BASE_US, DEFAULT_BACKOFF_MAX_US, DEFAULT_DECODE_COST_US,
    DEFAULT_FRAME_UPLOAD_BUDGET_US, DEFAULT_LRU_BUDGET_BYTES, DEFAULT_MAX_IN_FLIGHT,
    DEFAULT_MAX_RETRIES, DEFAULT_UPLOAD_SLICE_BYTES, FetchError, FetchPoll, FrameReport,
    GpuUploadError, GpuUploadSink, MAX_LRU_BUDGET_BYTES, MIN_LRU_BUDGET_BYTES, StreamerConfig,
    StreamerError, UploadSlice,
};
