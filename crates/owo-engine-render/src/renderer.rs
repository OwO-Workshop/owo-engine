//! Core `wgpu` v31.x renderer (`SIM -> GPU` firewall, 1 Mega-Buffer + 256 Palette LUT,
//! texel-snapped directional shadows, batched instanced draws, and `0 Hz` idle gating).

use std::collections::BTreeMap;

use bytemuck::{Pod, Zeroable};
use owo_engine_math::{FxQuat, WorldVec3};

use crate::error::RenderError;
use crate::mega_buffer::{MegaBuffer, MeshHandle, VertexLayoutKind};
use crate::palette::PaletteLut;
use crate::present::{
    FrameSignature, IdleTracker, InstanceHashInput, PresentationConfig, build_surface_config,
    compute_frame_signature,
};
use crate::rebase::{CameraState, compute_camera_matrices, model_matrix_camera_relative};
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
    mesh: MeshHandle,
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

/// Core `wgpu` v31.x low-poly renderer.
pub struct CoreRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    adapter_info: wgpu::AdapterInfo,
    color_format: wgpu::TextureFormat,
    config: RendererConfig,
    shadow_map_size: u32,
    shadow_view: wgpu::TextureView,
    frame_buffer: wgpu::Buffer,
    palette_buffer: wgpu::Buffer,
    frame_palette_bg: wgpu::BindGroup,
    shadow_bg: wgpu::BindGroup,
    shadow_pipeline_12: wgpu::RenderPipeline,
    shadow_pipeline_8: wgpu::RenderPipeline,
    main_pipeline_12: wgpu::RenderPipeline,
    main_pipeline_8: wgpu::RenderPipeline,
    instance_buffer: wgpu::Buffer,
    instance_capacity: usize,
    mega_buffer: MegaBuffer,
    palette: PaletteLut,
    palette_dirty: bool,
    idle_tracker: IdleTracker,
    offscreen: Option<OffscreenTargets>,
    surface_depth: Option<(u32, u32, wgpu::TextureView)>,
}

impl CoreRenderer {
    /// Initialize a headless `wgpu` v31.x renderer (works on Apple Silicon Metal, Linux Vulkan/Lavapipe, and WebGPU).
    pub async fn init_headless(config: RendererConfig) -> Result<Self, RenderError> {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: None,
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .map_err(|_| RenderError::NoAdapter)?;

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

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("owo-core-shader"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });

        let frame_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-frame-uniform"),
            size: core::mem::size_of::<FrameUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let palette = PaletteLut::default_retro();
        let palette_uniform = palette.to_gpu_uniform();
        let palette_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("owo-palette-lut-uniform"),
            size: core::mem::size_of_val(&palette_uniform) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&palette_buffer, 0, bytemuck::bytes_of(&palette_uniform));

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
            ],
        });

        let shadow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("owo-shadow-bgl"),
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
            ],
        });

        let shadow_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("owo-shadow-bg"),
            layout: &shadow_bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
            ],
        });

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

        let shadow_pipeline_12 = create_shadow_pipeline(
            &device,
            &shadow_pipeline_layout,
            &shader,
            "vs_shadow_12",
            PackedVertex12::layout(),
        );
        let shadow_pipeline_8 = create_shadow_pipeline(
            &device,
            &shadow_pipeline_layout,
            &shader,
            "vs_shadow_8",
            PackedVertex8::layout(),
        );
        let main_pipeline_12 = create_main_pipeline(
            &device,
            &main_pipeline_layout,
            &shader,
            "vs_main_12",
            PackedVertex12::layout(),
            color_format,
        );
        let main_pipeline_8 = create_main_pipeline(
            &device,
            &main_pipeline_layout,
            &shader,
            "vs_main_8",
            PackedVertex8::layout(),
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
            frame_buffer,
            palette_buffer,
            frame_palette_bg,
            shadow_bg,
            shadow_pipeline_12,
            shadow_pipeline_8,
            main_pipeline_12,
            main_pipeline_8,
            instance_buffer,
            instance_capacity: initial_instance_cap,
            mega_buffer,
            palette,
            palette_dirty: false,
            idle_tracker: IdleTracker::new(),
            offscreen: None,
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
            self.palette = palette;
            self.palette_dirty = true;
            self.idle_tracker.mark_dirty();
        }
    }

    /// Configure a `wgpu::Surface` for 120 Hz Metal / WebGPU presentation.
    ///
    /// Returns `Ok(false)` when `width == 0 || height == 0` (safe zero-viewport no-op).
    pub fn configure_surface(
        &mut self,
        surface: &wgpu::Surface<'_>,
        adapter: &wgpu::Adapter,
        width: u32,
        height: u32,
    ) -> Result<bool, RenderError> {
        let caps = surface.get_capabilities(adapter);
        let Some(cfg) = build_surface_config(&caps, width, height, self.config.presentation) else {
            return Ok(false);
        };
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

        self.ensure_offscreen_targets(width, height);
        let (batches, gpu_instances, total_tris) = self.prepare_batches(&clamped_frame)?;
        self.upload_frame_state(&clamped_frame, &gpu_instances);

        let color_view = self
            .offscreen
            .as_ref()
            .expect("offscreen targets initialized")
            .color_view
            .clone();
        let depth_view = self
            .offscreen
            .as_ref()
            .expect("offscreen targets initialized")
            .depth_view
            .clone();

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
        let color_view = output
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        self.ensure_surface_depth(width, height);
        let depth_view = self
            .surface_depth
            .as_ref()
            .expect("surface depth initialized")
            .2
            .clone();

        let (batches, gpu_instances, total_tris) = self.prepare_batches(frame)?;
        self.upload_frame_state(frame, &gpu_instances);

        let stats = self.encode_and_submit(
            &color_view,
            &depth_view,
            frame.clear_color,
            &batches,
            gpu_instances.len() as u32,
            total_tris,
            width,
            height,
            sig,
        );
        self.queue.present(output);
        self.idle_tracker.record_rendered(sig);
        Ok(FrameOutcome::Rendered(stats))
    }

    fn compute_signature(&self, frame: &SceneFrame<'_>) -> FrameSignature {
        let pal_hash = self.palette.content_hash();
        let inst_inputs: Vec<InstanceHashInput> = frame
            .instances
            .iter()
            .take(MAX_INSTANCES_PER_FRAME)
            .map(|inst| InstanceHashInput {
                mesh_id: inst.mesh.0,
                world_pos_bits: [
                    inst.world_pos.x.to_bits(),
                    inst.world_pos.y.to_bits(),
                    inst.world_pos.z.to_bits(),
                ],
                rotation_bits: [
                    inst.rotation.x().to_bits(),
                    inst.rotation.y().to_bits(),
                    inst.rotation.z().to_bits(),
                    inst.rotation.w().to_bits(),
                ],
                scale: inst.scale,
                palette_offset: inst.palette_offset,
            })
            .collect();
        compute_frame_signature(
            &frame.camera,
            &frame.light,
            frame.clear_color,
            &pal_hash,
            self.mega_buffer.generation(),
            &inst_inputs,
        )
    }

    fn prepare_batches(
        &self,
        frame: &SceneFrame<'_>,
    ) -> Result<(Vec<DrawBatch>, Vec<GpuInstance>, u32), RenderError> {
        // Group instances deterministically by MeshHandle so each unique mesh takes 1 instanced draw call.
        let mut grouped: BTreeMap<MeshHandle, Vec<&DrawInstance>> = BTreeMap::new();
        for inst in frame.instances.iter().take(MAX_INSTANCES_PER_FRAME) {
            if self.mega_buffer.get(inst.mesh).is_none() {
                return Err(RenderError::InvalidMeshHandle(inst.mesh.0));
            }
            grouped.entry(inst.mesh).or_default().push(inst);
        }

        let mut batches = Vec::with_capacity(grouped.len());
        let mut gpu_instances =
            Vec::with_capacity(frame.instances.len().min(MAX_INSTANCES_PER_FRAME));
        let mut total_tris = 0u32;

        for (mesh, list) in grouped {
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
                mesh,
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

    fn upload_frame_state(&mut self, frame: &SceneFrame<'_>, gpu_instances: &[GpuInstance]) {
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
        let uniform = FrameUniform {
            view_proj: cam_mats.view_proj,
            light_view_proj: shadow_proj.light_view_proj,
            light_dir_and_bias: [dir[0], dir[1], dir[2], bias],
            light_color_and_ambient: [
                frame.light.color[0].clamp(0.0, 4.0) * intensity,
                frame.light.color[1].clamp(0.0, 4.0) * intensity,
                frame.light.color[2].clamp(0.0, 4.0) * intensity,
                ambient,
            ],
            shadow_params: [1.0 / self.shadow_map_size as f32, 0.0, 0.0, 0.0],
        };
        self.queue
            .write_buffer(&self.frame_buffer, 0, bytemuck::bytes_of(&uniform));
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
                pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint16);
                pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

                let mut active_layout: Option<VertexLayoutKind> = None;
                for b in batches {
                    let _ = b.mesh;
                    if active_layout != Some(b.layout) {
                        match b.layout {
                            VertexLayoutKind::Packed12 => {
                                pass.set_pipeline(&self.shadow_pipeline_12)
                            }
                            VertexLayoutKind::Packed8 => pass.set_pipeline(&self.shadow_pipeline_8),
                        }
                        active_layout = Some(b.layout);
                    }
                    pass.set_vertex_buffer(0, vb.slice(b.vertex_byte_offset..));
                    pass.draw_indexed(
                        b.index_offset..(b.index_offset + b.index_count),
                        0,
                        b.instance_start..(b.instance_start + b.instance_count),
                    );
                    shadow_draws = shadow_draws.saturating_add(1);
                }
            }
        }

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
                    view: color_view,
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
                    view: depth_view,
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
                pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint16);
                pass.set_vertex_buffer(1, self.instance_buffer.slice(..));

                let mut active_layout: Option<VertexLayoutKind> = None;
                for b in batches {
                    if active_layout != Some(b.layout) {
                        match b.layout {
                            VertexLayoutKind::Packed12 => pass.set_pipeline(&self.main_pipeline_12),
                            VertexLayoutKind::Packed8 => pass.set_pipeline(&self.main_pipeline_8),
                        }
                        active_layout = Some(b.layout);
                    }
                    pass.set_vertex_buffer(0, vb.slice(b.vertex_byte_offset..));
                    pass.draw_indexed(
                        b.index_offset..(b.index_offset + b.index_count),
                        0,
                        b.instance_start..(b.instance_start + b.instance_count),
                    );
                    main_draws = main_draws.saturating_add(1);
                }
            }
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

    fn ensure_offscreen_targets(&mut self, width: u32, height: u32) {
        let needs_recreate = match &self.offscreen {
            Some(t) => t.width != width || t.height != height,
            None => true,
        };
        if !needs_recreate {
            return;
        }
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
        let depth_tex = create_depth_texture(&self.device, width, height, "owo-offscreen-depth");
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.offscreen = Some(OffscreenTargets {
            width,
            height,
            color_tex,
            color_view,
            depth_view,
        });
    }

    fn ensure_surface_depth(&mut self, width: u32, height: u32) {
        let needs_recreate = match &self.surface_depth {
            Some((w, h, _)) => *w != width || *h != height,
            None => true,
        };
        if !needs_recreate {
            return;
        }
        let depth_tex = create_depth_texture(&self.device, width, height, "owo-surface-depth");
        let depth_view = depth_tex.create_view(&wgpu::TextureViewDescriptor::default());
        self.surface_depth = Some((width, height, depth_view));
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
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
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

fn create_instance_buffer(device: &wgpu::Device, capacity: usize) -> wgpu::Buffer {
    let cap = capacity.max(1);
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("owo-instance-buffer"),
        size: (cap * core::mem::size_of::<GpuInstance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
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
