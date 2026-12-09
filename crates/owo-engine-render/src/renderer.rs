//! Core `wgpu` v31.x renderer (`SIM -> GPU` firewall, 1 Mega-Buffer + 256 Palette LUT,
//! texel-snapped directional shadows, batched instanced draws, and `0 Hz` idle gating).

use std::collections::BTreeMap;

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{FxQuat, WorldVec3};

use crate::capture::HeadlessBackend;
#[cfg(not(target_arch = "wasm32"))]
use crate::capture::{MAX_CAPTURE_DIM, RgbaImage, ViewportCaptureResult};
use crate::clut::ClutTexture;
use crate::error::RenderError;
use crate::mega_buffer::{MegaBuffer, MeshHandle, VertexLayoutKind};
use crate::palette::PaletteLut;
use crate::present::{
    FrameSignature, IdleTracker, PresentationConfig, build_surface_config,
    compute_frame_signature_with_state,
};
use crate::rebase::{CameraState, compute_camera_matrices, model_matrix_camera_relative};
use crate::retro::{GpuRetroUniform, RetroStylizationConfig};
use crate::shader_registry::{ShaderRegistry, ShaderReloadReport, hash_wgsl_pair};
use crate::shadow::{DEFAULT_SHADOW_MAP_SIZE, DirectionalLight, compute_texel_snapped_light_vp};
use crate::vertex::{PackedVertex8, PackedVertex12};

/// Target per-frame draw-call ceiling (`< 50` draw calls for PS1/N64 low-poly scenes).
pub const MAX_DRAW_CALLS_BUDGET: u32 = 50;
/// Hard ceiling on instances per frame to prevent unbounded GPU allocations under fuzzing.
pub const MAX_INSTANCES_PER_FRAME: usize = 16_384;
/// Default offscreen render target format.
pub const OFFSCREEN_COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
/// Depth buffer format shared by main pass and directional shadow map.
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Configuration for initializing [`CoreRenderer`].
#[derive(Clone, Copy, Debug)]
pub struct RendererConfig {
    /// Directional shadow map width & height in texels (clamped to `[64, 4096]`).
    pub shadow_map_size: u32,
    /// Presentation policy (`120 Hz` Metal + `0 Hz` idle skip).
    pub presentation: PresentationConfig,
    /// Mega-Buffer vertex byte capacity.
    pub mega_vertex_capacity_bytes: usize,
    /// Mega-Buffer `u16` index capacity.
    pub mega_index_capacity: usize,
}

impl Default for RendererConfig {
    fn default() -> Self {
        Self {
            shadow_map_size: DEFAULT_SHADOW_MAP_SIZE,
            presentation: PresentationConfig::default(),
            mega_vertex_capacity_bytes: crate::mega_buffer::DEFAULT_MEGA_VERTEX_CAPACITY_BYTES,
            mega_index_capacity: crate::mega_buffer::DEFAULT_MEGA_INDEX_CAPACITY,
        }
    }
}

/// Immutable per-object draw instance crossing the `SIM -> GPU` firewall.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DrawInstance {
    pub mesh: MeshHandle,
    pub world_pos: WorldVec3,
    pub rotation: FxQuat,
    pub scale: [f32; 3],
    pub palette_offset: u8,
}

impl DrawInstance {
    /// Construct a draw instance at `world_pos` with identity rotation and unit scale.
    #[inline]
    pub const fn new(mesh: MeshHandle, world_pos: WorldVec3) -> Self {
        Self {
            mesh,
            world_pos,
            rotation: FxQuat::IDENTITY,
            scale: [1.0, 1.0, 1.0],
            palette_offset: 0,
        }
    }
}

/// Read-only scene snapshot submitted for a single frame.
#[derive(Clone, Copy, Debug)]
pub struct SceneFrame<'a> {
    pub camera: CameraState,
    pub light: DirectionalLight,
    pub clear_color: [f32; 4],
    pub instances: &'a [DrawInstance],
}

/// Telemetry for a rendered frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameStats {
    pub draw_calls: u32,
    pub shadow_draw_calls: u32,
    pub main_draw_calls: u32,
    pub instance_count: u32,
    pub triangle_count: u32,
    pub width: u32,
    pub height: u32,
    pub frame_hash: [u8; 32],
}

/// Outcome of a frame submission attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameOutcome {
    /// Frame was rendered and submitted to the GPU.
    Rendered(FrameStats),
    /// Frame matched the previous signature (`0 Hz` idle — zero GPU work submitted).
    SkippedIdle { frame_hash: [u8; 32] },
    /// Viewport had zero width or zero height — safely skipped with zero GPU work.
    SkippedZeroViewport,
}

/// Offscreen render result including optional tightly-packed RGBA8 pixel capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OffscreenCapture {
    pub outcome: FrameOutcome,
    /// Tightly packed `width * height * 4` RGBA8 pixels (`Some` when `outcome` is `Rendered`).
    pub rgba8: Option<Vec<u8>>,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct FrameUniform {
    view_proj: [[f32; 4]; 4],
    light_view_proj: [[f32; 4]; 4],
    light_dir_and_bias: [f32; 4],
    light_color_and_ambient: [f32; 4],
    shadow_params: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct GpuInstance {
    model_col0: [f32; 4],
    model_col1: [f32; 4],
    model_col2: [f32; 4],
    model_col3: [f32; 4],
    meta: [f32; 4], // [quant_scale, palette_offset, 0, 0]
}

const INSTANCE_ATTRS: [wgpu::VertexAttribute; 5] = wgpu::vertex_attr_array![
    1 => Float32x4,
    2 => Float32x4,
    3 => Float32x4,
    4 => Float32x4,
    5 => Float32x4,
];

impl GpuInstance {
    const fn layout() -> wgpu::VertexBufferLayout<'static> {
        wgpu::VertexBufferLayout {
            array_stride: core::mem::size_of::<Self>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &INSTANCE_ATTRS,
        }
    }
}

struct DrawBatch {
    layout: VertexLayoutKind,
    vertex_byte_offset: u64,
    index_offset: u32,
    index_count: u32,
    instance_start: u32,
    instance_count: u32,
}

struct OffscreenTargets {
    width: u32,
    height: u32,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    color_tex: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
}

struct RetroTargets {
    width: u32,
    height: u32,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    post_bg: wgpu::BindGroup,
}

/// Core `wgpu` v31.x low-poly renderer.
pub struct CoreRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    color_format: wgpu::TextureFormat,
    config: RendererConfig,
    shadow_map_size: u32,
    shadow_view: wgpu::TextureView,
    shadow_sampler: wgpu::Sampler,
    post_sampler: wgpu::Sampler,
    shadow_bgl: wgpu::BindGroupLayout,
    retro_post_bgl: wgpu::BindGroupLayout,
    shadow_pipeline_layout: wgpu::PipelineLayout,
    main_pipeline_layout: wgpu::PipelineLayout,
    retro_post_pipeline_layout: wgpu::PipelineLayout,
    frame_buffer: wgpu::Buffer,
    palette_buffer: wgpu::Buffer,
    retro_buffer: wgpu::Buffer,
    frame_palette_bg: wgpu::BindGroup,
    shadow_bg: wgpu::BindGroup,
    shadow_pipeline_12: wgpu::RenderPipeline,
    shadow_pipeline_8: wgpu::RenderPipeline,
    main_pipeline_12: wgpu::RenderPipeline,
    main_pipeline_8: wgpu::RenderPipeline,
    retro_post_pipeline: wgpu::RenderPipeline,
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    mega_buffer: MegaBuffer,
    palette: PaletteLut,
    palette_hash: [u8; 32],
    palette_dirty: bool,
    clut_texture: ClutTexture,
    clut_hash: [u8; 32],
    retro_config: RetroStylizationConfig,
    retro_hash: [u8; 32],
    shader_registry: ShaderRegistry,
    shader_generation: u64,
    hot_reload_failures: u64,
    idle_tracker: IdleTracker,
    offscreen: Option<OffscreenTargets>,
    retro_targets: Option<RetroTargets>,
    surface_depth: Option<(u32, u32, wgpu::TextureView)>,
}

impl CoreRenderer {
    /// Initialize a headless `wgpu` v31.x renderer (works on Apple Silicon Metal, Linux Vulkan/Lavapipe, and WebGPU).
    pub async fn init_headless(config: RendererConfig) -> Result<Self, RenderError> {
        Self::init_headless_with_backend(config, HeadlessBackend::Auto).await
    }

    /// Initialize a headless `wgpu` v31.x renderer (`compatible_surface: None`) with explicit
    /// backend preference and automatic software fallback (Linux Mesa Lavapipe) when appropriate.
    pub async fn init_headless_with_backend(
        config: RendererConfig,
        backend: HeadlessBackend,
    ) -> Result<Self, RenderError> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = backend.wgpu_backends();
        let instance = wgpu::Instance::new(desc);

        let adapter = if backend == HeadlessBackend::Fallback {
            instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::LowPower,
                    compatible_surface: None,
                    force_fallback_adapter: true,
                    apply_limit_buckets: false,
                })
                .await
                .map_err(|_| RenderError::NoAdapter)?
        } else {
            match instance
                .request_adapter(&wgpu::RequestAdapterOptions {
                    power_preference: wgpu::PowerPreference::HighPerformance,
                    compatible_surface: None,
                    force_fallback_adapter: false,
                    apply_limit_buckets: false,
                })
                .await
            {
                Ok(adapter) => adapter,
                Err(_) if matches!(backend, HeadlessBackend::Auto | HeadlessBackend::Vulkan) => {
                    instance
                        .request_adapter(&wgpu::RequestAdapterOptions {
                            power_preference: wgpu::PowerPreference::LowPower,
                            compatible_surface: None,
                            force_fallback_adapter: true,
                            apply_limit_buckets: false,
                        })
                        .await
                        .map_err(|_| RenderError::NoAdapter)?
                }
                Err(_) => return Err(RenderError::NoAdapter),
            }
        };

        let adapter_info = adapter.get_info();
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("owo-engine-render-device"),
                required_features: wgpu::Features::empty(),
                required_limits: wgpu::Limits::downlevel_defaults()
                    .using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::Performance,
                trace: wgpu::Trace::Off,
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                default_queue: wgpu::QueueDescriptor::default(),
            })
            .await
            .map_err(|e| RenderError::RequestDevice(e.to_string()))?;

        Ok(Self::from_device(
            device,
            queue,
            adapter_info,
            OFFSCREEN_COLOR_FORMAT,
            config,
        ))
    }

    /// Synchronous headless initializer for native host tools and tests.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn init_headless_sync(config: RendererConfig) -> Result<Self, RenderError> {
        pollster::block_on(Self::init_headless(config))
    }

    /// Synchronous headless initializer with explicit backend preference (Metal / Vulkan / Lavapipe fallback).
    #[cfg(not(target_arch = "wasm32"))]
    pub fn init_headless_with_backend_sync(
        config: RendererConfig,
        backend: HeadlessBackend,
    ) -> Result<Self, RenderError> {
        pollster::block_on(Self::init_headless_with_backend(config, backend))
    }

    /// Construct a [`CoreRenderer`] from an externally created `wgpu::Device` and `wgpu::Queue`.
    pub fn from_device(
        device: wgpu::Device,
        queue: wgpu::Queue,
        adapter_info: wgpu::AdapterInfo,
        color_format: wgpu::TextureFormat,
        config: RendererConfig,
    ) -> Self {
        let max_dim = device.limits().max_texture_dimension_2d.min(4096);
        let shadow_map_size = config.shadow_map_size.clamp(64, max_dim);

        let shader_registry = ShaderRegistry::builtin();
        let compiled = shader_registry
            .compile_bundle()
            .expect("built-in WESL shaders must compile");
        let main_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("owo-core-main-wesl"),
            source: wgpu::ShaderSource::Wgsl(compiled.main_wgsl.into()),
        });
        let retro_post_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("owo-retro-post-wesl"),
            source: wgpu::ShaderSource::Wgsl(compiled.retro_post_wgsl.into()),
        });

        let frame_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-frame-uniform"),
            size: core::mem::size_of::<FrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let palette = PaletteLut::default_retro();
        let palette_hash = palette.content_hash();
        let palette_uniform = palette.to_gpu_uniform();
        let palette_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-palette-lut-uniform"),
            size: core::mem::size_of_val(&palette_uniform) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&palette_buffer, 0, bytemuck::bytes_of(&palette_uniform));

        let retro_config = RetroStylizationConfig::default();
        let retro_hash = retro_config.content_hash();
        let clut_texture = ClutTexture::default_1x1();
        let clut_hash = clut_texture.content_hash();
        let retro_uniform =
            retro_config.to_gpu_uniform([clut_texture.width(), clut_texture.height()], [1, 1]);
        let retro_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-retro-uniform"),
            size: core::mem::size_of::<GpuRetroUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&retro_buffer, 0, bytemuck::bytes_of(&retro_uniform));

        let clut_view = upload_clut_texture(&device, &queue, &clut_texture);

        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("owo-directional-shadow-map"),
            size: wgpu::Extent3d {
                width: shadow_map_size,
                height: shadow_map_size,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let shadow_view = shadow_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("owo-shadow-comparison-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });

        let post_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("owo-retro-post-nearest-sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let frame_palette_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("owo-frame-palette-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });

        let shadow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("owo-shadow-clut-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Uint,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let retro_post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("owo-retro-post-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Depth,
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });

        let frame_palette_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("owo-frame-palette-bg"),
            layout: &frame_palette_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: frame_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: palette_buffer.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: retro_buffer.as_entire_binding(),
                },
            ],
        });

        let shadow_bg = create_shadow_clut_bg(
            &device,
            &shadow_bgl,
            &shadow_view,
            &shadow_sampler,
            &clut_view,
        );

        let shadow_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("owo-shadow-pipeline-layout"),
                bind_group_layouts: &[Some(&frame_palette_bgl)],
                immediate_size: 0,
            });

        let main_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("owo-main-pipeline-layout"),
            bind_group_layouts: &[Some(&frame_palette_bgl), Some(&shadow_bgl)],
            immediate_size: 0,
        });

        let retro_post_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("owo-retro-post-pipeline-layout"),
                bind_group_layouts: &[Some(&retro_post_bgl)],
                immediate_size: 0,
            });

        let shadow_pipeline_12 = create_shadow_pipeline(
            &device,
            &shadow_pipeline_layout,
            &main_shader,
            "vs_shadow_12",
            PackedVertex12::layout(),
        );
        let shadow_pipeline_8 = create_shadow_pipeline(
            &device,
            &shadow_pipeline_layout,
            &main_shader,
            "vs_shadow_8",
            PackedVertex8::layout(),
        );
        let main_pipeline_12 = create_main_pipeline(
            &device,
            &main_pipeline_layout,
            &main_shader,
            "vs_main_12",
            PackedVertex12::layout(),
            color_format,
        );
        let main_pipeline_8 = create_main_pipeline(
            &device,
            &main_pipeline_layout,
            &main_shader,
            "vs_main_8",
            PackedVertex8::layout(),
            color_format,
        );
        let retro_post_pipeline = create_retro_post_pipeline(
            &device,
            &retro_post_pipeline_layout,
            &retro_post_shader,
            color_format,
        );

        let initial_instance_cap = 256;
        let instance_buffer = create_instance_buffer(&device, initial_instance_cap);

        let mut mega_buffer = MegaBuffer::new(
            config.mega_vertex_capacity_bytes,
            config.mega_index_capacity,
        );
        mega_buffer.allocate_gpu(&device);

        Self {
            device,
            queue,
            adapter_info,
            color_format,
            config,
            shadow_map_size,
            shadow_view,
            shadow_sampler,
            post_sampler,
            shadow_bgl,
            retro_post_bgl,
            shadow_pipeline_layout,
            main_pipeline_layout,
            retro_post_pipeline_layout,
            frame_buffer,
            palette_buffer,
            retro_buffer,
            frame_palette_bg,
            shadow_bg,
            shadow_pipeline_12,
            shadow_pipeline_8,
            main_pipeline_12,
            main_pipeline_8,
            retro_post_pipeline,
            instance_buffer,
            instance_capacity: initial_instance_cap,
            mega_buffer,
            palette,
            palette_hash,
            palette_dirty: false,
            clut_texture,
            clut_hash,
            retro_config,
            retro_hash,
            shader_registry,
            shader_generation: 0,
            hot_reload_failures: 0,
            idle_tracker: IdleTracker::new(),
            offscreen: None,
            retro_targets: None,
            surface_depth: None,
        }
    }

    /// Adapter metadata (backend, device name, vendor).
    #[inline]
    pub fn adapter_info(&self) -> &wgpu::AdapterInfo {
        &self.adapter_info
    }

    /// Active `wgpu::Device`.
    #[inline]
    pub fn device(&self) -> &wgpu::Device {
        &self.device
    }

    /// Active `wgpu::Queue`.
    #[inline]
    pub fn queue(&self) -> &wgpu::Queue {
        &self.queue
    }

    /// Active presentation policy (`120 Hz` Metal + `0 Hz` idle).
    #[inline]
    pub const fn presentation_config(&self) -> PresentationConfig {
        self.config.presentation
    }

    /// Access the idle tracker metrics (`rendered_frames`, `skipped_frames`).
    #[inline]
    pub const fn idle_tracker(&self) -> &IdleTracker {
        &self.idle_tracker
    }

    /// Force the next frame to render even if inputs are unchanged.
    #[inline]
    pub fn mark_dirty(&mut self) {
        self.idle_tracker.mark_dirty();
    }

    /// Read-only access to the unified Mega-Buffer.
    #[inline]
    pub const fn mega_buffer(&self) -> &MegaBuffer {
        &self.mega_buffer
    }

    /// Mutable access to the unified Mega-Buffer (invalidates idle state on next render).
    #[inline]
    pub fn mega_buffer_mut(&mut self) -> &mut MegaBuffer {
        &mut self.mega_buffer
    }

    /// Active 256-entry Palette LUT.
    #[inline]
    pub const fn palette(&self) -> &PaletteLut {
        &self.palette
    }

    /// Swap the active 256-entry Palette LUT cleanly (marks GPU uniform dirty and invalidates idle).
    pub fn set_palette(&mut self, palette: PaletteLut) {
        if self.palette != palette {
            self.palette_hash = palette.content_hash();
            self.palette = palette;
            self.palette_dirty = true;
            self.idle_tracker.mark_dirty();
        }
    }

    /// Active Retro Stylization Suite configuration.
    #[inline]
    pub const fn retro_config(&self) -> RetroStylizationConfig {
        self.retro_config
    }

    /// Update the render-only Retro Stylization Suite configuration (wakes `0 Hz` idle immediately).
    pub fn set_retro_config(&mut self, config: RetroStylizationConfig) {
        let next_hash = config.content_hash();
        if self.retro_hash != next_hash {
            self.retro_config = config;
            self.retro_hash = next_hash;
            self.idle_tracker.mark_dirty();
        }
    }

    /// Active indexed CLUT texture (`R8Uint`, `Nearest` sampling only).
    #[inline]
    pub const fn clut_texture(&self) -> &ClutTexture {
        &self.clut_texture
    }

    /// Upload and bind a new validated 4-bit/8-bit CLUT texture (`Nearest` sampling only).
    pub fn set_clut_texture(&mut self, clut: ClutTexture) {
        let next_hash = clut.content_hash();
        if self.clut_hash != next_hash {
            let clut_view = upload_clut_texture(&self.device, &self.queue, &clut);
            self.shadow_bg = create_shadow_clut_bg(
                &self.device,
                &self.shadow_bgl,
                &self.shadow_view,
                &self.shadow_sampler,
                &clut_view,
            );
            self.clut_texture = clut;
            self.clut_hash = next_hash;
            self.idle_tracker.mark_dirty();
        }
    }

    /// Read-only access to the active modular `wesl` [`ShaderRegistry`].
    #[inline]
    pub const fn shader_registry(&self) -> &ShaderRegistry {
        &self.shader_registry
    }

    /// Monotonically incremented generation counter for successful shader hot-reloads.
    #[inline]
    pub const fn shader_generation(&self) -> u64 {
        self.shader_generation
    }

    /// Number of rejected shader hot-reload attempts (prior pipeline stayed active).
    #[inline]
    pub const fn hot_reload_failures(&self) -> u64 {
        self.hot_reload_failures
    }

    /// Crash-free atomic hot-reload of a modular `wesl` shader module (e.g. `"main"`, `"common"`,
    /// `"lighting"`, `"clut"`, `"retro_post"`), guarded by `device.push_error_scope`.
    ///
    /// On WESL compile error or `wgpu` validation/internal error, the prior pipelines and registry
    /// remain completely untouched and active.
    pub async fn hot_reload_shader_module_async(
        &mut self,
        module_name: &str,
        wesl_source: &str,
    ) -> Result<ShaderReloadReport, RenderError> {
        let candidate_registry = match self.shader_registry.with_module(module_name, wesl_source) {
            Ok(reg) => reg,
            Err(err) => {
                self.hot_reload_failures = self.hot_reload_failures.saturating_add(1);
                return Err(err);
            }
        };
        let bundle = match candidate_registry.compile_bundle() {
            Ok(b) => b,
            Err(err) => {
                self.hot_reload_failures = self.hot_reload_failures.saturating_add(1);
                return Err(err);
            }
        };
        self.hot_reload_wgsl_inner_async(
            &bundle.main_wgsl,
            Some(&bundle.retro_post_wgsl),
            Some(candidate_registry),
        )
        .await
    }

    /// Synchronous native wrapper for [`Self::hot_reload_shader_module_async`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn hot_reload_shader_module(
        &mut self,
        module_name: &str,
        wesl_source: &str,
    ) -> Result<ShaderReloadReport, RenderError> {
        pollster::block_on(self.hot_reload_shader_module_async(module_name, wesl_source))
    }

    /// Crash-free atomic hot-reload of raw WGSL directly against `device.push_error_scope`.
    ///
    /// Keeps prior pipelines active if WGSL syntax, entry points, or bind-group layouts fail validation.
    pub async fn hot_reload_raw_wgsl_async(
        &mut self,
        main_wgsl: &str,
        retro_post_wgsl: Option<&str>,
    ) -> Result<ShaderReloadReport, RenderError> {
        self.hot_reload_wgsl_inner_async(main_wgsl, retro_post_wgsl, None)
            .await
    }

    /// Synchronous native wrapper for [`Self::hot_reload_raw_wgsl_async`].
    #[cfg(not(target_arch = "wasm32"))]
    pub fn hot_reload_raw_wgsl(
        &mut self,
        main_wgsl: &str,
        retro_post_wgsl: Option<&str>,
    ) -> Result<ShaderReloadReport, RenderError> {
        pollster::block_on(self.hot_reload_raw_wgsl_async(main_wgsl, retro_post_wgsl))
    }

    async fn hot_reload_wgsl_inner_async(
        &mut self,
        main_wgsl: &str,
        retro_post_wgsl: Option<&str>,
        next_registry: Option<ShaderRegistry>,
    ) -> Result<ShaderReloadReport, RenderError> {
        let internal_scope = self.device.push_error_scope(wgpu::ErrorFilter::Internal);
        let validation_scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);

        let main_shader = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some("owo-hot-reload-main"),
                source: wgpu::ShaderSource::Wgsl(main_wgsl.into()),
            });
        let shadow_pipeline_12 = create_shadow_pipeline(
            &self.device,
            &self.shadow_pipeline_layout,
            &main_shader,
            "vs_shadow_12",
            PackedVertex12::layout(),
        );
        let shadow_pipeline_8 = create_shadow_pipeline(
            &self.device,
            &self.shadow_pipeline_layout,
            &main_shader,
            "vs_shadow_8",
            PackedVertex8::layout(),
        );
        let main_pipeline_12 = create_main_pipeline(
            &self.device,
            &self.main_pipeline_layout,
            &main_shader,
            "vs_main_12",
            PackedVertex12::layout(),
            self.color_format,
        );
        let main_pipeline_8 = create_main_pipeline(
            &self.device,
            &self.main_pipeline_layout,
            &main_shader,
            "vs_main_8",
            PackedVertex8::layout(),
            self.color_format,
        );
        let candidate_post = retro_post_wgsl.map(|post_src| {
            let post_shader = self
                .device
                .create_shader_module(wgpu::ShaderModuleDescriptor {
                    label: Some("owo-hot-reload-retro-post"),
                    source: wgpu::ShaderSource::Wgsl(post_src.into()),
                });
            create_retro_post_pipeline(
                &self.device,
                &self.retro_post_pipeline_layout,
                &post_shader,
                self.color_format,
            )
        });

        let validation_err = validation_scope.pop().await;
        let internal_err = internal_scope.pop().await;
        if let Some(err) = validation_err.or(internal_err) {
            self.hot_reload_failures = self.hot_reload_failures.saturating_add(1);
            return Err(RenderError::ShaderHotReload(err.to_string()));
        }

        // Atomic swap: only reached when every candidate module and pipeline validated cleanly.
        self.shadow_pipeline_12 = shadow_pipeline_12;
        self.shadow_pipeline_8 = shadow_pipeline_8;
        self.main_pipeline_12 = main_pipeline_12;
        self.main_pipeline_8 = main_pipeline_8;
        if let Some(post_pipe) = candidate_post {
            self.retro_post_pipeline = post_pipe;
        }
        let report_hash = next_registry
            .as_ref()
            .map(ShaderRegistry::source_hash)
            .unwrap_or_else(|| hash_wgsl_pair(main_wgsl, retro_post_wgsl.unwrap_or("")));
        if let Some(reg) = next_registry {
            self.shader_registry = reg;
        }
        self.shader_generation = self.shader_generation.saturating_add(1);
        self.idle_tracker.mark_dirty();

        Ok(ShaderReloadReport {
            generation: self.shader_generation,
            wgsl_hash: report_hash,
        })
    }

    /// Configure a `wgpu::Surface` for 120 Hz Metal / WebGPU presentation.
    ///
    /// Returns `Ok(false)` when `width == 0 || height == 0` (safe zero-viewport no-op).
    /// Returns `Err(RenderError::SurfaceError)` if the surface cannot match this renderer's `color_format`.
    pub fn configure_surface(
        &mut self,
        surface: &wgpu::Surface<'_>,
        adapter: &wgpu::Adapter,
        width: u32,
        height: u32,
    ) -> Result<bool, RenderError> {
        let max_dim = self.device.limits().max_texture_dimension_2d.min(4096);
        let clamped_w = width.min(max_dim);
        let clamped_h = height.min(max_dim);
        let caps = surface.get_capabilities(adapter);
        let Some(cfg) = build_surface_config(
            &caps,
            clamped_w,
            clamped_h,
            self.config.presentation,
            Some(self.color_format),
        ) else {
            return Ok(false);
        };
        if cfg.format != self.color_format {
            return Err(RenderError::SurfaceError(format!(
                "surface format {:?} does not match renderer pipeline format {:?}",
                cfg.format, self.color_format
            )));
        }
        surface.configure(&self.device, &cfg);
        self.idle_tracker.mark_dirty();
        Ok(true)
    }

    /// Render a frame into the internal offscreen `Rgba8UnormSrgb` target without readback.
    pub fn render_offscreen(
        &mut self,
        frame: &SceneFrame<'_>,
    ) -> Result<FrameOutcome, RenderError> {
        let [raw_w, raw_h] = frame.camera.viewport;
        if raw_w == 0 || raw_h == 0 {
            return Ok(FrameOutcome::SkippedZeroViewport);
        }
        let max_dim = self.device.limits().max_texture_dimension_2d.min(4096);
        let width = raw_w.min(max_dim);
        let height = raw_h.min(max_dim);

        let mut clamped_frame = *frame;
        clamped_frame.camera.viewport = [width, height];

        let sig = self.compute_signature(&clamped_frame);
        if !self
            .idle_tracker
            .should_render(sig, self.config.presentation.enable_idle_skip)
        {
            self.idle_tracker.record_skipped();
            return Ok(FrameOutcome::SkippedIdle { frame_hash: sig.0 });
        }

        let (batches, gpu_instances, total_tris) = self.prepare_batches(&clamped_frame)?;
        let internal_dims = self.resolve_internal_dims(width, height);
        self.upload_frame_state(&clamped_frame, &gpu_instances, internal_dims);

        let (color_view, depth_view) = {
            let targets = self.ensure_offscreen_targets(width, height);
            (targets.color_view.clone(), targets.depth_view.clone())
        };
        if self.retro_config.needs_post_pass() {
            self.ensure_retro_targets(internal_dims[0], internal_dims[1]);
        }

        let stats = self.encode_and_submit(
            &color_view,
            &depth_view,
            clamped_frame.clear_color,
            &batches,
            gpu_instances.len() as u32,
            total_tris,
            width,
            height,
            sig,
        );
        self.idle_tracker.record_rendered(sig);
        Ok(FrameOutcome::Rendered(stats))
    }

    /// Render offscreen on native, verify zero `wgpu` validation errors, and read back RGBA8 pixels.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn render_offscreen_rgba8(
        &mut self,
        frame: &SceneFrame<'_>,
    ) -> Result<OffscreenCapture, RenderError> {
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let outcome = self.render_offscreen(frame)?;
        let rgba8 = match outcome {
            FrameOutcome::Rendered(stats) => {
                Some(self.readback_offscreen_rgba8(stats.width, stats.height)?)
            }
            FrameOutcome::SkippedIdle { .. } | FrameOutcome::SkippedZeroViewport => None,
        };
        let validation_err = pollster::block_on(scope.pop());
        if let Some(err) = validation_err {
            return Err(RenderError::GpuValidation(err.to_string()));
        }
        Ok(OffscreenCapture { outcome, rgba8 })
    }

    /// Capture an offscreen viewport frame (`compatible_surface: None`) into a validated [`RgbaImage`].
    ///
    /// Rejects zero or oversized dimensions with [`RenderError::InvalidCaptureDimensions`] and
    /// bypasses `0 Hz` idle skipping so repeated captures of identical sim ticks always render.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn viewport_capture(
        &mut self,
        frame: &SceneFrame<'_>,
    ) -> Result<ViewportCaptureResult, RenderError> {
        let [width, height] = frame.camera.viewport;
        let max_dim = self
            .device
            .limits()
            .max_texture_dimension_2d
            .min(MAX_CAPTURE_DIM);
        if width == 0 || height == 0 || width > max_dim || height > max_dim {
            return Err(RenderError::InvalidCaptureDimensions {
                width,
                height,
                max_dim,
            });
        }
        self.idle_tracker.mark_dirty();
        let capture = self.render_offscreen_rgba8(frame)?;
        match (capture.outcome, capture.rgba8) {
            (FrameOutcome::Rendered(stats), Some(rgba)) => {
                let image = RgbaImage::new(stats.width, stats.height, rgba)?;
                Ok(ViewportCaptureResult {
                    image,
                    stats,
                    adapter_backend: self.adapter_info.backend,
                    adapter_name: self.adapter_info.name.clone(),
                })
            }
            _ => Err(RenderError::ReadbackFailed(
                "viewport_capture produced no RGBA8 frame".into(),
            )),
        }
    }

    /// Render a frame directly to a configured `wgpu::Surface`, respecting `0 Hz` idle skip.
    pub fn render_to_surface(
        &mut self,
        surface: &wgpu::Surface<'_>,
        frame: &SceneFrame<'_>,
    ) -> Result<FrameOutcome, RenderError> {
        let [width, height] = frame.camera.viewport;
        if width == 0 || height == 0 {
            return Ok(FrameOutcome::SkippedZeroViewport);
        }
        let sig = self.compute_signature(frame);
        if !self
            .idle_tracker
            .should_render(sig, self.config.presentation.enable_idle_skip)
        {
            self.idle_tracker.record_skipped();
            return Ok(FrameOutcome::SkippedIdle { frame_hash: sig.0 });
        }

        let output = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(tex)
            | wgpu::CurrentSurfaceTexture::Suboptimal(tex) => tex,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                self.idle_tracker.record_skipped();
                return Ok(FrameOutcome::SkippedIdle { frame_hash: sig.0 });
            }
            other => {
                return Err(RenderError::SurfaceError(format!(
                    "failed to acquire surface texture: {other:?}"
                )));
            }
        };
        let tex_w = output.texture.width();
        let tex_h = output.texture.height();
        if tex_w == 0 || tex_h == 0 {
            return Ok(FrameOutcome::SkippedZeroViewport);
        }
        let color_view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let depth_view = self.ensure_surface_depth(tex_w, tex_h).clone();

        let mut sized_frame = *frame;
        sized_frame.camera.viewport = [tex_w, tex_h];
        let (batches, gpu_instances, total_tris) = self.prepare_batches(&sized_frame)?;
        let internal_dims = self.resolve_internal_dims(tex_w, tex_h);
        self.upload_frame_state(&sized_frame, &gpu_instances, internal_dims);
        if self.retro_config.needs_post_pass() {
            self.ensure_retro_targets(internal_dims[0], internal_dims[1]);
        }

        let stats = self.encode_and_submit(
            &color_view,
            &depth_view,
            sized_frame.clear_color,
            &batches,
            gpu_instances.len() as u32,
            total_tris,
            tex_w,
            tex_h,
            sig,
        );
        self.queue.present(output);
        self.idle_tracker.record_rendered(sig);
        Ok(FrameOutcome::Rendered(stats))
    }

    fn compute_signature(&self, frame: &SceneFrame<'_>) -> FrameSignature {
        let cap = frame.instances.len().min(MAX_INSTANCES_PER_FRAME);
        compute_frame_signature_with_state(
            &frame.camera,
            &frame.light,
            frame.clear_color,
            &self.palette_hash,
            self.mega_buffer.generation(),
            &self.retro_hash,
            &self.clut_hash,
            self.shader_generation,
            &frame.instances[..cap],
        )
    }

    fn resolve_internal_dims(&self, output_w: u32, output_h: u32) -> [u32; 2] {
        let max_dim = self.device.limits().max_texture_dimension_2d.min(4096);
        let [w, h] = self.retro_config.internal_resolution([output_w, output_h]);
        [w.clamp(1, max_dim), h.clamp(1, max_dim)]
    }

    fn prepare_batches(
        &self,
        frame: &SceneFrame<'_>,
    ) -> Result<(Vec<DrawBatch>, Vec<GpuInstance>, u32), RenderError> {
        // Group deterministically by (VertexLayoutKind, MeshHandle) so pipeline switches happen at most once per pass.
        let mut grouped: BTreeMap<(VertexLayoutKind, MeshHandle), Vec<&DrawInstance>> =
            BTreeMap::new();
        for inst in frame.instances.iter().take(MAX_INSTANCES_PER_FRAME) {
            let slice = self
                .mega_buffer
                .get(inst.mesh)
                .ok_or(RenderError::InvalidMeshHandle(inst.mesh.0))?;
            grouped
                .entry((slice.layout, inst.mesh))
                .or_default()
                .push(inst);
        }

        let mut batches = Vec::with_capacity(grouped.len());
        let mut gpu_instances =
            Vec::with_capacity(frame.instances.len().min(MAX_INSTANCES_PER_FRAME));
        let mut total_tris = 0u32;

        for ((_layout, mesh), list) in grouped {
            let Some(slice) = self.mega_buffer.get(mesh) else {
                continue;
            };
            if slice.index_count == 0 || slice.vertex_count == 0 || list.is_empty() {
                continue;
            }
            let instance_start = gpu_instances.len() as u32;
            for inst in &list {
                let model = model_matrix_camera_relative(
                    inst.world_pos,
                    inst.rotation,
                    inst.scale,
                    frame.camera.world_pos,
                );
                gpu_instances.push(GpuInstance {
                    model_col0: model[0],
                    model_col1: model[1],
                    model_col2: model[2],
                    model_col3: model[3],
                    meta: [slice.quant_scale, f32::from(inst.palette_offset), 0.0, 0.0],
                });
            }
            let instance_count = list.len() as u32;
            total_tris =
                total_tris.saturating_add((slice.index_count / 3).saturating_mul(instance_count));
            batches.push(DrawBatch {
                layout: slice.layout,
                vertex_byte_offset: slice.vertex_byte_offset,
                index_offset: slice.index_offset,
                index_count: slice.index_count,
                instance_start,
                instance_count,
            });
        }

        Ok((batches, gpu_instances, total_tris))
    }

    fn upload_frame_state(
        &mut self,
        frame: &SceneFrame<'_>,
        gpu_instances: &[GpuInstance],
        internal_dims: [u32; 2],
    ) {
        self.mega_buffer.sync_to_gpu(&self.queue);
        if self.palette_dirty {
            let pal = self.palette.to_gpu_uniform();
            self.queue
                .write_buffer(&self.palette_buffer, 0, bytemuck::bytes_of(&pal));
            self.palette_dirty = false;
        }

        if gpu_instances.len() > self.instance_capacity {
            let new_cap = gpu_instances
                .len()
                .next_power_of_two()
                .min(MAX_INSTANCES_PER_FRAME);
            self.instance_buffer = create_instance_buffer(&self.device, new_cap);
            self.instance_capacity = new_cap;
        }
        if !gpu_instances.is_empty() {
            self.queue.write_buffer(
                &self.instance_buffer,
                0,
                bytemuck::cast_slice(gpu_instances),
            );
        }

        let cam_mats = compute_camera_matrices(&frame.camera);
        let shadow_proj = compute_texel_snapped_light_vp(
            &frame.light,
            frame.camera.world_pos,
            self.shadow_map_size,
        );
        let dir = frame.light.normalized_direction();
        let intensity = if frame.light.intensity.is_finite() {
            frame.light.intensity.clamp(0.0, 16.0)
        } else {
            1.0
        };
        let ambient = if frame.light.ambient.is_finite() {
            frame.light.ambient.clamp(0.0, 1.0)
        } else {
            0.25
        };
        let bias = if frame.light.shadow_bias.is_finite() {
            frame.light.shadow_bias.clamp(0.0, 0.05)
        } else {
            0.0025
        };
        let sanitize_color = |c: f32| {
            if c.is_finite() {
                c.clamp(0.0, 4.0)
            } else {
                1.0
            }
        };
        let uniform = FrameUniform {
            view_proj: cam_mats.view_proj,
            light_view_proj: shadow_proj.light_view_proj,
            light_dir_and_bias: [dir[0], dir[1], dir[2], bias],
            light_color_and_ambient: [
                sanitize_color(frame.light.color[0]) * intensity,
                sanitize_color(frame.light.color[1]) * intensity,
                sanitize_color(frame.light.color[2]) * intensity,
                ambient,
            ],
            shadow_params: [1.0 / self.shadow_map_size as f32, 0.0, 0.0, 0.0],
        };
        self.queue
            .write_buffer(&self.frame_buffer, 0, bytemuck::bytes_of(&uniform));
        let retro_uniform = self.retro_config.to_gpu_uniform(
            [self.clut_texture.width(), self.clut_texture.height()],
            internal_dims,
        );
        self.queue
            .write_buffer(&self.retro_buffer, 0, bytemuck::bytes_of(&retro_uniform));
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_and_submit(
        &self,
        color_view: &wgpu::TextureView,
        depth_view: &wgpu::TextureView,
        clear_color: [f32; 4],
        batches: &[DrawBatch],
        instance_count: u32,
        triangle_count: u32,
        width: u32,
        height: u32,
        sig: FrameSignature,
    ) -> FrameStats {
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("owo-frame-encoder"),
            });

        let mut shadow_draws = 0u32;
        let mut main_draws = 0u32;

        // Pass 1: Directional shadow map (depth-only).
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("owo-shadow-pass"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.shadow_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let (Some(vb), Some(ib)) = (
                self.mega_buffer.gpu_vertex_buffer(),
                self.mega_buffer.gpu_index_buffer(),
            ) && !batches.is_empty()
            {
                pass.set_bind_group(0, &self.frame_palette_bg, &[]);
                shadow_draws = draw_batches(
                    &mut pass,
                    vb,
                    ib,
                    &self.instance_buffer,
                    batches,
                    &self.shadow_pipeline_12,
                    &self.shadow_pipeline_8,
                );
            }
        }

        let use_post_pass = self.retro_config.needs_post_pass() && self.retro_targets.is_some();
        let (main_color_view, main_depth_view) = if let Some(rt) = self.retro_targets.as_ref()
            && use_post_pass
        {
            (&rt.color_view, &rt.depth_view)
        } else {
            (color_view, depth_view)
        };

        // Pass 2: Main camera-relative color + depth pass with shadow lookup.
        {
            let cc = [
                f64::from(if clear_color[0].is_finite() {
                    clear_color[0].clamp(0.0, 1.0)
                } else {
                    0.0
                }),
                f64::from(if clear_color[1].is_finite() {
                    clear_color[1].clamp(0.0, 1.0)
                } else {
                    0.0
                }),
                f64::from(if clear_color[2].is_finite() {
                    clear_color[2].clamp(0.0, 1.0)
                } else {
                    0.0
                }),
                f64::from(if clear_color[3].is_finite() {
                    clear_color[3].clamp(0.0, 1.0)
                } else {
                    1.0
                }),
            ];
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("owo-main-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: main_color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: cc[0],
                            g: cc[1],
                            b: cc[2],
                            a: cc[3],
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: main_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if let (Some(vb), Some(ib)) = (
                self.mega_buffer.gpu_vertex_buffer(),
                self.mega_buffer.gpu_index_buffer(),
            ) && !batches.is_empty()
            {
                pass.set_bind_group(0, &self.frame_palette_bg, &[]);
                pass.set_bind_group(1, &self.shadow_bg, &[]);
                main_draws = draw_batches(
                    &mut pass,
                    vb,
                    ib,
                    &self.instance_buffer,
                    batches,
                    &self.main_pipeline_12,
                    &self.main_pipeline_8,
                );
            }
        }

        // Pass 3 (optional): Retro Stylization fullscreen post-process (low-res Nearest upscale, outlines, 4x4 Bayer dither).
        if use_post_pass && let Some(rt) = self.retro_targets.as_ref() {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("owo-retro-post-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: color_view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.retro_post_pipeline);
            pass.set_bind_group(0, &rt.post_bg, &[]);
            pass.draw(0..3, 0..1);
            main_draws = main_draws.saturating_add(1);
        }

        self.queue.submit(core::iter::once(encoder.finish()));

        FrameStats {
            draw_calls: shadow_draws.saturating_add(main_draws),
            shadow_draw_calls: shadow_draws,
            main_draw_calls: main_draws,
            instance_count,
            triangle_count,
            width,
            height,
            frame_hash: sig.0,
        }
    }

    fn ensure_offscreen_targets(&mut self, width: u32, height: u32) -> &OffscreenTargets {
        let needs_recreate = match &self.offscreen {
            Some(t) => t.width != width || t.height != height,
            None => true,
        };
        if needs_recreate {
            let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("owo-offscreen-color"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.color_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let depth_tex =
                create_depth_texture(&self.device, width, height, "owo-offscreen-depth");
            let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
            self.offscreen = Some(OffscreenTargets {
                width,
                height,
                color_tex,
                color_view,
                depth_view,
            });
        }
        self.offscreen.as_ref().unwrap()
    }

    fn ensure_retro_targets(&mut self, width: u32, height: u32) {
        let needs_recreate = match &self.retro_targets {
            Some(t) => t.width != width || t.height != height,
            None => true,
        };
        if needs_recreate {
            let color_tex = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("owo-retro-internal-color"),
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: self.color_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
                texture_binding_view_dimension: None,
            });
            let color_view = color_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let depth_tex = create_sampled_depth_texture(
                &self.device,
                width,
                height,
                "owo-retro-internal-depth",
            );
            let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let post_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("owo-retro-post-bg"),
                layout: &self.retro_post_bgl,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.retro_buffer.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&color_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.post_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&depth_view),
                    },
                ],
            });
            self.retro_targets = Some(RetroTargets {
                width,
                height,
                color_view,
                depth_view,
                post_bg,
            });
        }
    }

    fn ensure_surface_depth(&mut self, width: u32, height: u32) -> &wgpu::TextureView {
        let needs_recreate = match &self.surface_depth {
            Some((w, h, _)) => *w != width || *h != height,
            None => true,
        };
        if needs_recreate {
            let depth_tex = create_depth_texture(&self.device, width, height, "owo-surface-depth");
            let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
            self.surface_depth = Some((width, height, depth_view));
        }
        &self.surface_depth.as_ref().unwrap().2
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn readback_offscreen_rgba8(&self, width: u32, height: u32) -> Result<Vec<u8>, RenderError> {
        let targets = self
            .offscreen
            .as_ref()
            .ok_or_else(|| RenderError::ReadbackFailed("offscreen target absent".into()))?;
        let unpadded_bpr = width * 4;
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded_bpr = unpadded_bpr.div_ceil(align) * align;
        let buffer_size = u64::from(padded_bpr) * u64::from(height);

        let readback_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-offscreen-readback"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("owo-readback-encoder"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &targets.color_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_bpr),
                    rows_per_image: Some(height),
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(core::iter::once(encoder.finish()));

        let slice = readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .map_err(|e| RenderError::ReadbackFailed(e.to_string()))?;
        rx.recv()
            .map_err(|e| RenderError::ReadbackFailed(e.to_string()))?
            .map_err(|e| RenderError::ReadbackFailed(e.to_string()))?;

        let mapped = slice
            .get_mapped_range()
            .map_err(|e| RenderError::ReadbackFailed(e.to_string()))?;
        let mut pixels = Vec::with_capacity((unpadded_bpr * height) as usize);
        for row in 0..height as usize {
            let start = row * padded_bpr as usize;
            pixels.extend_from_slice(&mapped[start..start + unpadded_bpr as usize]);
        }
        drop(mapped);
        readback_buf.unmap();
        Ok(pixels)
    }
}

fn draw_batches<'a>(
    pass: &mut wgpu::RenderPass<'a>,
    vb: &'a wgpu::Buffer,
    ib: &'a wgpu::Buffer,
    instance_buf: &'a wgpu::Buffer,
    batches: &[DrawBatch],
    pipeline_12: &'a wgpu::RenderPipeline,
    pipeline_8: &'a wgpu::RenderPipeline,
) -> u32 {
    pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint16);
    pass.set_vertex_buffer(1, instance_buf.slice(..));
    let mut active_layout: Option<VertexLayoutKind> = None;
    let mut draws = 0u32;
    for b in batches {
        if active_layout != Some(b.layout) {
            match b.layout {
                VertexLayoutKind::Packed12 => pass.set_pipeline(pipeline_12),
                VertexLayoutKind::Packed8 => pass.set_pipeline(pipeline_8),
            }
            active_layout = Some(b.layout);
        }
        pass.set_vertex_buffer(0, vb.slice(b.vertex_byte_offset..));
        pass.draw_indexed(
            b.index_offset..(b.index_offset + b.index_count),
            0,
            b.instance_start..(b.instance_start + b.instance_count),
        );
        draws = draws.saturating_add(1);
    }
    draws
}

fn create_instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    let cap = capacity.max(1);
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("owo-instance-buffer"),
        size: (cap * core::mem::size_of::<GpuInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn upload_clut_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    clut: &ClutTexture,
) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("owo-clut-indexed-texture"),
        size: wgpu::Extent3d {
            width: clut.width(),
            height: clut.height(),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::R8Uint,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
        texture_binding_view_dimension: None,
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        clut.indices(),
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(clut.width()),
            rows_per_image: Some(clut.height()),
        },
        wgpu::Extent3d {
            width: clut.width(),
            height: clut.height(),
            depth_or_array_layers: 1,
        },
    );
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

fn create_shadow_clut_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    shadow_view: &wgpu::TextureView,
    shadow_sampler: &wgpu::Sampler,
    clut_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("owo-shadow-clut-bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(shadow_view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(shadow_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(clut_view),
            },
        ],
    })
}

fn create_sampled_depth_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn create_retro_post_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    color_format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("owo-retro-post-pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_retro_post"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_retro_post"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: None,
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_depth_texture(
    device: &wgpu::Device,
    width: u32,
    height: u32,
    label: &str,
) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
        texture_binding_view_dimension: None,
    })
}

fn create_shadow_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs_entry: &str,
    vertex_layout: wgpu::VertexBufferLayout<'static>,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(vs_entry),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(vertex_layout), Some(GpuInstance::layout())],
        },
        fragment: None,
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: Some(wgpu::Face::Back),
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState {
                constant: 2,
                slope_scale: 2.0,
                clamp: 0.0,
            },
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}

fn create_main_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    vs_entry: &str,
    vertex_layout: wgpu::VertexBufferLayout<'static>,
    color_format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(vs_entry),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(vs_entry),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            buffers: &[Some(vertex_layout), Some(GpuInstance::layout())],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: wgpu::PipelineCompilationOptions::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: color_format,
                blend: Some(wgpu::BlendState::REPLACE),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Ccw,
            cull_mode: Some(wgpu::Face::Back),
            unclipped_depth: false,
            polygon_mode: wgpu::PolygonMode::Fill,
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState::default(),
        multiview_mask: None,
        cache: None,
    })
}
