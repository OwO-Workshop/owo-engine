//! `SIM -> GPU` firewall, `wgpu` v31.x renderer, camera-relative `I48F16` rebasing,
//! 12B/8B integer vertex Mega-Buffer + 256-entry Palette LUT, texel-snapped directional
//! shadows, and 120 Hz Metal / `0 Hz` idle presentation.

pub mod error;
pub mod mega_buffer;
pub mod palette;
pub mod present;
pub mod rebase;
pub mod renderer;
pub mod shadow;
pub mod vertex;

pub use error::RenderError;
pub use mega_buffer::{
    DEFAULT_MEGA_INDEX_CAPACITY, DEFAULT_MEGA_VERTEX_CAPACITY_BYTES, MegaBuffer, MeshHandle,
    SubmeshSlice, VertexLayoutKind,
};
pub use palette::{GpuPaletteUniform, PaletteLut};
pub use present::{
    FrameSignature, IdleTracker, InstanceHashInput, PresentationConfig, TARGET_METAL_REFRESH_HZ,
    build_surface_config, compute_frame_signature, select_present_mode,
};
pub use rebase::{
    CameraMatrices, CameraState, DEFAULT_FAR_PLANE, DEFAULT_FOV_Y_RAD, DEFAULT_NEAR_PLANE,
    FIXED_16_SCALE_F64, camera_relative_view_matrix, compute_camera_matrices, fx_quat_to_f32,
    mat4_mul, mat4_mul_point, mat4_ortho_rh, mat4_perspective_rh, model_matrix_camera_relative,
    quat_to_mat3_f32, rebase_world_to_camera_f32,
};
pub use renderer::{
    CoreRenderer, DEPTH_FORMAT, DrawInstance, FrameOutcome, FrameStats, MAX_DRAW_CALLS_BUDGET,
    MAX_INSTANCES_PER_FRAME, OFFSCREEN_COLOR_FORMAT, OffscreenCapture, RendererConfig, SceneFrame,
};
pub use shadow::{
    DEFAULT_SHADOW_MAP_SIZE, DirectionalLight, ShadowProjection, compute_texel_snapped_light_vp,
};
pub use vertex::{
    DEFAULT_QUANT_SCALE, PackedVertex8, PackedVertex12, VERTEX_8_ATTRS, VERTEX_12_ATTRS,
    decode_octahedral_i8, decode_octahedral_u8, dequantize_pos_i16, encode_octahedral_i8,
    encode_octahedral_u8, quantize_pos_i16,
};
