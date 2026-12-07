use std::{
    array,
    cell::OnceCell,
    collections::HashMap,
    num::NonZeroU64,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use profiler::{Allocated, GpuMarker, OsBudget, Vram};
use thiserror::Error;
use tracing::{error, info};

#[cfg(debug_assertions)]
use crate::frame::ShaderCheckError;
#[cfg(debug_assertions)]
use crate::shader::{Reload, Reloader};
#[cfg(debug_assertions)]
use crate::thread::WakeMain;
use crate::{
    budget,
    camera::Camera,
    capture::{CaptureError, CaptureRequest, CaptureResult, CaptureSlot},
    device::{ErrorScope, Gpu},
    frame::{FrameId, SurfaceSize, UploadProgress},
    graph::{
        ColorLoad, ColorTarget, ComputePassDesc, DepthLoad, DepthTarget, Graph, GraphError,
        GraphLimits, PoolError, PooledTextureId, PooledView, RenderPassDesc, TextureDesc,
        TexturePool,
    },
    memory::{GpuMemory, GpuSerial, MIB, MemoryCategory, MemoryError, Reservation, Submissions},
    pass::PassEncoder,
    passes::{
        camera_jumped,
        culling::{HIZ_WORKGROUP_SIZE, IndirectList, hiz_mip_count, hiz_mip_size},
        gtao::{
            GTAO_DENOISE_TILE_WIDTH, GTAO_PREFILTER_TILE_SIZE, GTAO_WORKGROUP_SIZE, GtaoError,
            GtaoResources, GtaoUniforms,
            taa::{
                GTAO_TAA_WORKGROUP_SIZE, GtaoTaaHistory, GtaoTaaHistoryError, GtaoTaaParams,
                GtaoTaaResetState, should_reset_gtao_taa,
            },
        },
        ibl::{
            BRDF_LUT_SIZE, ENV_CUBE_FACES, ENV_CUBE_SIZE, EnvironmentMap, IBL_WORKGROUP_SIZE,
            IblDirty, IblEnsureOutcome, IblError, IblOpaqueBindings, SkyIblResources,
            env_cube_mip_size,
        },
        shadows::{
            CACHED_CASCADE_COUNT, CACHED_CASCADE_START, CascadeCullMode, ContactShadowParams,
            MAX_BEND_DISPATCHES, SHADOW_CASCADES, SHADOW_RESOLUTION, ShadowCache,
            ShadowCascadeUniform, ShadowFrame, ShadowFrameInput, ShadowUniforms,
            build_bend_dispatches,
            taa::{
                SHADOW_TAA_WORKGROUP_SIZE, ShadowMaskParams, ShadowTaaHistory,
                ShadowTaaHistoryError, ShadowTaaParams, subtexel_jitter,
            },
        },
        sky::{
            AERIAL_SIZE, AERIAL_WORKGROUP_SIZE, AtmosphereDirty, AtmosphereError,
            AtmosphereResources, AtmosphereUniforms, MULTISCATTER_SIZE, SKY_MODE_EQUIRECTANGULAR,
            SKY_MODE_PROCEDURAL, SKY_VIEW_SIZE, SKY_WORKGROUP_SIZE, SOLAR_EXPOSURE_SCALE,
            SkyParams, TRANSMITTANCE_SIZE, camera_altitude_km, sun_transmittance,
        },
    },
    pipeline_cache::PipelineCache,
    pipelines::{
        self, BRIGHTNESS, CONTACT_SHADOWS, DEPTH, DISPLAY, DrawPipelines, HIZ, Layouts, Pipelines,
        SCENE_COLOR, SHADOW_MASK,
    },
    resources::{CategoryUsage, GraphSnapshot, MemorySnapshot, ResourcesSnapshot},
    scene::{GpuScene, SceneError, SceneUpdate, TextureDefaults},
    settings::{DebugView, RENDER_SIDE, RenderSettings, RenderSize},
    shader::{ShaderError, Sources},
    timing::FrameQueries,
};

const VRAM_INTERVAL: Duration = Duration::from_millis(500);
const FALLBACK_CLEAR: wgpu::Color = wgpu::Color { r: 0.012, g: 0.013, b: 0.016, a: 1.0 };
const FULLSCREEN_VERTICES: u32 = 3;
const VIEWER_LOOP: &str = "ViewerLoop";
const SHADOW_MAP_NAME: &str = "cached shadow map";
const SUN_DIR_CHANGE_EPSILON_SQ: f32 = 1e-8;
const SUN_SHADOW_DYNAMIC_MARKERS: [GpuMarker; CACHED_CASCADE_START] = [
    profiler::marker!("SunShadowCascade0", shadows_and_depth),
    profiler::marker!("SunShadowCascade1", shadows_and_depth),
];
const SUN_SHADOW_STATIC_MARKERS: [GpuMarker; CACHED_CASCADE_COUNT] = [
    profiler::marker!("SunShadowCascade2Static", shadows_and_depth),
    profiler::marker!("SunShadowCascade3Static", shadows_and_depth),
];
const SUN_SHADOW_OVERLAY_MARKERS: [GpuMarker; CACHED_CASCADE_COUNT] = [
    profiler::marker!("SunShadowCascade2Dynamic", shadows_and_depth),
    profiler::marker!("SunShadowCascade3Dynamic", shadows_and_depth),
];

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
struct FrameUniforms {
    view_projection: [[f32; 4]; 4],
    camera_position: [f32; 3],
    exposure: f32,
    to_light: [f32; 3],
    debug_view: u32,
    light: [f32; 3],
    tone_mapper: u32,
}

#[derive(Debug, Error)]
enum ShadowMapError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {SHADOW_MAP_NAME} failed: {0}")]
    Create(String),
}

#[derive(Debug, Error)]
enum DrawError {
    #[error(transparent)]
    Shaders(#[from] ShaderError),
    #[error("the frame's render graph is invalid: {0}")]
    Graph(#[from] GraphError),
    #[error(transparent)]
    Targets(#[from] PoolError),
    #[error(transparent)]
    ShadowTaaHistory(#[from] ShadowTaaHistoryError),
    #[error(transparent)]
    ShadowMap(#[from] ShadowMapError),
    #[error(transparent)]
    Atmosphere(#[from] AtmosphereError),
    #[error(transparent)]
    Ibl(#[from] IblError),
    #[error(transparent)]
    Gtao(#[from] GtaoError),
    #[error(transparent)]
    GtaoTaaHistory(#[from] GtaoTaaHistoryError),
}

struct ShadowMapTargets {
    active: wgpu::Texture,
    array_view: wgpu::TextureView,
    active_layers: [wgpu::TextureView; SHADOW_CASCADES],
    static_cache: wgpu::Texture,
    static_layers: [wgpu::TextureView; CACHED_CASCADE_COUNT],
    reservation: Reservation,
}

#[derive(Default)]
struct CachedShadowMap {
    targets: Option<ShadowMapTargets>,
}

impl CachedShadowMap {
    fn ensure(&mut self, gpu: &Gpu, memory: &mut GpuMemory) -> Result<bool, ShadowMapError> {
        if self.targets.is_some() {
            return Ok(false);
        }
        let texel =
            u64::from(DEPTH.block_copy_size(Some(wgpu::TextureAspect::DepthOnly)).unwrap_or(4));
        let layer_bytes = u64::from(SHADOW_RESOLUTION) * u64::from(SHADOW_RESOLUTION) * texel;
        let total_bytes = layer_bytes * (SHADOW_CASCADES + CACHED_CASCADE_COUNT) as u64;
        let reservation =
            memory.reserve(SHADOW_MAP_NAME, MemoryCategory::RenderTargets, total_bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let active = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow active"),
            size: wgpu::Extent3d {
                width: SHADOW_RESOLUTION,
                height: SHADOW_RESOLUTION,
                depth_or_array_layers: SHADOW_CASCADES as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let static_cache = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow static cache"),
            size: wgpu::Extent3d {
                width: SHADOW_RESOLUTION,
                height: SHADOW_RESOLUTION,
                depth_or_array_layers: CACHED_CASCADE_COUNT as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let array_view = active.create_view(&wgpu::TextureViewDescriptor {
            label: Some("sun shadow active array"),
            format: Some(DEPTH),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(SHADOW_CASCADES as u32),
            ..wgpu::TextureViewDescriptor::default()
        });
        let layer_view = |texture: &wgpu::Texture, layer: u32, label| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some(label),
                format: Some(DEPTH),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_mip_level: 0,
                mip_level_count: Some(1),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        };
        let active_layers: [wgpu::TextureView; SHADOW_CASCADES] =
            array::from_fn(|layer| layer_view(&active, layer as u32, "sun shadow active layer"));
        let static_layers: [wgpu::TextureView; CACHED_CASCADE_COUNT] = array::from_fn(|layer| {
            layer_view(&static_cache, layer as u32, "sun shadow static layer")
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(ShadowMapError::Create(error.to_string()));
        }
        self.targets = Some(ShadowMapTargets {
            active,
            array_view,
            active_layers,
            static_cache,
            static_layers,
            reservation,
        });
        Ok(true)
    }

    fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
    }

    fn targets(&self) -> Option<&ShadowMapTargets> {
        self.targets.as_ref()
    }
}

struct ShadowRecordContext<'a> {
    scene: Option<&'a GpuScene>,
    pipelines: &'a Pipelines,
    cascade_groups: &'a [wgpu::BindGroup; SHADOW_CASCADES],
    targets: &'a ShadowMapTargets,
    frame: &'a ShadowFrame,
    show_ground: bool,
    multi_draw_count: bool,
}

struct ShadowDepthTarget<'a> {
    marker: GpuMarker,
    view: &'a wgpu::TextureView,
    load: wgpu::LoadOp<f32>,
    cascade: usize,
}

pub(crate) struct DrawTarget<'t> {
    pub(crate) texture: &'t wgpu::Texture,
    pub(crate) camera: &'t Camera,
    pub(crate) settings: &'t RenderSettings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GraphKey {
    render_size: SurfaceSize,
    window_size: SurfaceSize,
    window_format: wgpu::TextureFormat,
    debug_view: DebugView,
    wireframe: bool,
    shadows_enabled: bool,
    contact_shadows_enabled: bool,
    gtao_enabled: bool,
}

#[derive(Clone)]
struct HiZBuildGroups {
    copy: wgpu::BindGroup,
    downsample: Vec<(wgpu::BindGroup, u32, u32)>,
    width: u32,
    height: u32,
}

struct ShadowMaskBindings<'a> {
    frame_uniforms: &'a wgpu::Buffer,
    shadow_uniforms: &'a wgpu::Buffer,
    mask_uniforms: &'a wgpu::Buffer,
    shadow_sampler: &'a wgpu::Sampler,
    depth: &'a PooledView,
    shadow_array: &'a wgpu::TextureView,
    contact_id: Option<PooledTextureId>,
    contact_view: &'a wgpu::TextureView,
    raw_shadow: &'a PooledView,
}

struct ShadowTaaViews<'a> {
    raw_shadow: &'a PooledView,
    depth: &'a PooledView,
    prev_shadow: &'a wgpu::TextureView,
    prev_depth: &'a wgpu::TextureView,
    curr_shadow: &'a wgpu::TextureView,
    curr_depth: &'a wgpu::TextureView,
    write_index: usize,
}

struct GtaoTaaViews<'a> {
    current_ao: &'a wgpu::TextureView,
    depth: &'a PooledView,
    prev_ao: &'a wgpu::TextureView,
    prev_depth: &'a wgpu::TextureView,
    curr_ao: &'a wgpu::TextureView,
    curr_depth: &'a wgpu::TextureView,
    write_index: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ShadowGroupKey {
    shadow_mask: Option<usize>,
    contact: Option<PooledTextureId>,
    gtao: Option<usize>,
}

struct ShadowGroupBindings<'a> {
    shadow_uniforms: &'a wgpu::Buffer,
    shadow_mask_key: Option<usize>,
    shadow_mask_view: &'a wgpu::TextureView,
    contact_id: Option<PooledTextureId>,
    contact_view: &'a wgpu::TextureView,
    ibl: IblOpaqueBindings<'a>,
    aerial_view: &'a wgpu::TextureView,
    atmosphere_uniforms: &'a wgpu::Buffer,
    gtao_key: Option<usize>,
    gtao_view: &'a wgpu::TextureView,
}

#[derive(Clone, Copy)]
struct VramSample {
    read_at: Instant,
    os: Option<OsBudget>,
    allocated: Option<Allocated>,
}

pub(crate) struct Renderer {
    layouts: Layouts,
    pipeline_cache: Option<PipelineCache>,
    pipelines: Result<Pipelines, ShaderError>,
    uniforms: wgpu::Buffer,
    frame_group: wgpu::BindGroup,
    shadow_uniforms: wgpu::Buffer,
    contact_shadow_uniforms: wgpu::Buffer,
    contact_shadow_uniform_stride: u32,
    shadow_mask_uniforms: wgpu::Buffer,
    shadow_taa_uniforms: wgpu::Buffer,
    shadow_cascade_uniforms: [wgpu::Buffer; SHADOW_CASCADES],
    shadow_cascade_groups: [wgpu::BindGroup; SHADOW_CASCADES],
    atmosphere_uniforms: wgpu::Buffer,
    atmosphere: AtmosphereResources,
    ibl: SkyIblResources,
    gtao_uniforms: wgpu::Buffer,
    gtao_taa_uniforms: wgpu::Buffer,
    gtao: GtaoResources,
    shadow_sampler: wgpu::Sampler,
    sampler: wgpu::Sampler,
    texture_defaults: TextureDefaults,
    pool: TexturePool,
    tone_map_groups: HashMap<PooledTextureId, wgpu::BindGroup>,
    copy_groups: HashMap<PooledTextureId, wgpu::BindGroup>,
    hiz_build_groups: HashMap<(PooledTextureId, PooledTextureId), HiZBuildGroups>,
    hiz_read_groups: HashMap<PooledTextureId, wgpu::BindGroup>,
    gtao_prefilter_groups: HashMap<PooledTextureId, wgpu::BindGroup>,
    gtao_taa_groups: HashMap<(PooledTextureId, usize), wgpu::BindGroup>,
    contact_shadow_build_groups: HashMap<(PooledTextureId, PooledTextureId), wgpu::BindGroup>,
    shadow_mask_groups:
        HashMap<(PooledTextureId, Option<PooledTextureId>, PooledTextureId), wgpu::BindGroup>,
    shadow_taa_groups: HashMap<(PooledTextureId, PooledTextureId, usize), wgpu::BindGroup>,
    shadow_groups: HashMap<ShadowGroupKey, wgpu::BindGroup>,
    cached_shadow_map: CachedShadowMap,
    shadow_cache: ShadowCache,
    shadow_taa_history: ShadowTaaHistory,
    gtao_taa_history: GtaoTaaHistory,
    shadow_frame_index: u32,
    gtao_frame_index: u32,
    prev_view_projection: Option<Mat4>,
    prev_camera: Option<Camera>,
    prev_sun_dir: Option<Vec3>,
    prev_shadows_active: bool,
    prev_contact_active: bool,
    prev_gtao_active: bool,
    prev_show_ground: bool,
    memory: GpuMemory,
    submissions: Submissions,
    scene: Option<GpuScene>,
    vram: Option<VramSample>,
    graph_cache: Option<(GraphKey, Arc<GraphSnapshot>)>,
    capture: CaptureSlot,
    draw_error: Option<String>,
    shader_error: Option<String>,
    #[cfg(debug_assertions)]
    working_sources: Option<Sources>,
    #[cfg(debug_assertions)]
    reloader: Reloader,
    #[cfg(debug_assertions)]
    shader_reload_paused: bool,
}

impl Renderer {
    pub(crate) fn new(
        gpu: &Gpu,
        pipeline_cache_dir: Option<&Path>,
        #[cfg(debug_assertions)] last_working: Option<Sources>,
        #[cfg(debug_assertions)] wake: WakeMain,
    ) -> Self {
        let layouts = Layouts::new(&gpu.device);
        let wireframe = gpu.capabilities.wireframe;
        let pipeline_cache = pipeline_cache_dir.and_then(|dir| PipelineCache::open(gpu, dir));
        #[cfg(debug_assertions)]
        let sources = match last_working {
            Some(sources) => Ok(sources),
            None => Sources::load(),
        };
        #[cfg(not(debug_assertions))]
        let sources = Sources::load();
        let pipelines = sources.as_ref().map_err(Clone::clone).and_then(|sources| {
            pipelines::build(
                &gpu.device,
                &layouts,
                wireframe,
                sources,
                pipeline_cache.as_ref().map(PipelineCache::wgpu),
            )
        });
        #[cfg(debug_assertions)]
        let working_sources = if pipelines.is_ok() { sources.as_ref().ok().cloned() } else { None };
        #[cfg(debug_assertions)]
        let reloader = Reloader::spawn(
            gpu.device.clone(),
            layouts.clone(),
            wireframe,
            pipeline_cache.as_ref().map(|cache| cache.wgpu().clone()),
            sources.ok().map(|sources| (sources, pipelines.as_ref().err().cloned())),
            wake,
        );
        let uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("frame uniforms"),
            size: size_of::<FrameUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let frame_group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("frame"),
            layout: &layouts.frame,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() }],
        });
        let shadow_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow uniforms"),
            size: size_of::<ShadowUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_align = gpu.device.limits().min_uniform_buffer_offset_alignment.max(1);
        let contact_shadow_uniform_stride =
            (size_of::<ContactShadowParams>() as u32).div_ceil(uniform_align) * uniform_align;
        let contact_shadow_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("contact shadow uniforms"),
            size: u64::from(contact_shadow_uniform_stride) * MAX_BEND_DISPATCHES as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_mask_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow mask uniforms"),
            size: size_of::<ShadowMaskParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_taa_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow taa uniforms"),
            size: size_of::<ShadowTaaParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_cascade_uniforms: [wgpu::Buffer; SHADOW_CASCADES] = array::from_fn(|_| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shadow cascade uniforms"),
                size: size_of::<ShadowCascadeUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let shadow_cascade_groups: [wgpu::BindGroup; SHADOW_CASCADES] = array::from_fn(|index| {
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shadow cascade"),
                layout: &layouts.shadow_cascade,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: shadow_cascade_uniforms[index].as_entire_binding(),
                }],
            })
        });
        let atmosphere_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("atmosphere uniforms"),
            size: size_of::<AtmosphereUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let gtao_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gtao uniforms"),
            size: size_of::<GtaoUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let gtao_taa_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gtao taa uniforms"),
            size: size_of::<GtaoTaaParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("shadow comparison"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..wgpu::SamplerDescriptor::default()
        });
        let sampler = gpu.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("copy"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..wgpu::SamplerDescriptor::default()
        });
        let mut memory = GpuMemory::default();
        let texture_defaults = TextureDefaults::new(gpu, &mut memory);
        let gtao = GtaoResources::new(gpu, &mut memory);
        let mut renderer = Self {
            layouts,
            pipeline_cache,
            pipelines,
            uniforms,
            frame_group,
            shadow_uniforms,
            contact_shadow_uniforms,
            contact_shadow_uniform_stride,
            shadow_mask_uniforms,
            shadow_taa_uniforms,
            shadow_cascade_uniforms,
            shadow_cascade_groups,
            atmosphere_uniforms,
            atmosphere: AtmosphereResources::default(),
            ibl: SkyIblResources::default(),
            gtao_uniforms,
            gtao_taa_uniforms,
            gtao,
            shadow_sampler,
            sampler,
            texture_defaults,
            pool: TexturePool::default(),
            tone_map_groups: HashMap::new(),
            copy_groups: HashMap::new(),
            hiz_build_groups: HashMap::new(),
            hiz_read_groups: HashMap::new(),
            gtao_prefilter_groups: HashMap::new(),
            gtao_taa_groups: HashMap::new(),
            contact_shadow_build_groups: HashMap::new(),
            shadow_mask_groups: HashMap::new(),
            shadow_taa_groups: HashMap::new(),
            shadow_groups: HashMap::new(),
            cached_shadow_map: CachedShadowMap::default(),
            shadow_cache: ShadowCache::default(),
            shadow_taa_history: ShadowTaaHistory::default(),
            gtao_taa_history: GtaoTaaHistory::default(),
            shadow_frame_index: 0,
            gtao_frame_index: 0,
            prev_view_projection: None,
            prev_camera: None,
            prev_sun_dir: None,
            prev_shadows_active: false,
            prev_contact_active: false,
            prev_gtao_active: false,
            prev_show_ground: false,
            memory,
            submissions: Submissions::default(),
            scene: None,
            vram: None,
            graph_cache: None,
            capture: CaptureSlot::default(),
            draw_error: None,
            shader_error: None,
            #[cfg(debug_assertions)]
            working_sources,
            #[cfg(debug_assertions)]
            reloader,
            #[cfg(debug_assertions)]
            shader_reload_paused: false,
        };
        if let Err(error) = &renderer.pipelines {
            report(&mut renderer.shader_error, error.to_string());
        }
        renderer
    }

    #[cfg(debug_assertions)]
    pub(crate) fn working_sources(&self) -> Option<Sources> {
        self.working_sources.clone()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn set_shader_reload_paused(&mut self, paused: bool) {
        self.shader_reload_paused = paused;
        self.reloader.set_paused(paused);
    }

    #[cfg(debug_assertions)]
    pub(crate) fn start_shader_check(&mut self) -> Option<Result<(), ShaderCheckError>> {
        self.reloader.start_check()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn has_pending_shader_check(&self) -> bool {
        self.reloader.has_pending_check()
    }

    #[cfg(debug_assertions)]
    pub(crate) fn poll_shader_check(&mut self) -> Option<Result<(), ShaderCheckError>> {
        let result = self.reloader.poll_check()?;
        self.take_reloads();
        Some(result)
    }

    pub(crate) fn set_environment(&mut self, environment: Option<Arc<EnvironmentMap>>) {
        self.ibl.set_environment(environment);
    }

    pub(crate) fn error(&self) -> Option<&str> {
        self.draw_error.as_deref().or(self.shader_error.as_deref())
    }

    pub(crate) fn memory_mut(&mut self) -> (&mut GpuMemory, GpuSerial) {
        (&mut self.memory, self.submissions.last_submitted())
    }

    pub(crate) fn update_scene(
        &mut self,
        gpu: &Gpu,
        frame: FrameId,
        update: Option<SceneUpdate>,
    ) -> (Option<Result<(), SceneError>>, UploadProgress) {
        profiler::scope!("Renderer.UpdateScene");
        self.memory.completed(self.submissions.completed());
        let result = update.map(|update| {
            let changes = match update {
                SceneUpdate::Replace(changes) => {
                    if let Some(old) = self.scene.take() {
                        old.release(&mut self.memory, self.submissions.last_submitted());
                    }
                    self.shadow_taa_history.mark_reset();
                    self.gtao_taa_history.mark_reset();
                    self.shadow_cache.invalidate();
                    changes
                }
                SceneUpdate::Add(changes) => changes,
            };
            let scene = match &mut self.scene {
                Some(scene) => scene,
                None => {
                    let created = GpuScene::new(
                        gpu,
                        &mut self.memory,
                        &self.layouts,
                        &self.texture_defaults,
                    )?;
                    self.scene.insert(created)
                }
            };
            scene.apply(
                gpu,
                &mut self.memory,
                &mut self.submissions,
                &self.layouts,
                &self.texture_defaults,
                frame,
                changes,
            )
        });
        let progress = self.scene.as_mut().map_or_else(UploadProgress::default, |scene| {
            scene.upload(gpu, &mut self.memory, &mut self.submissions)
        });
        (result, progress)
    }

    pub(crate) fn prepare(&mut self, gpu: &Gpu) {
        self.memory.completed(self.submissions.completed());
        self.read_vram(gpu);
        #[cfg(debug_assertions)]
        if !self.shader_reload_paused {
            self.take_reloads();
        }
    }

    pub(crate) fn vram(&self) -> Vram {
        let (allocator, os) =
            self.vram.map_or((None, None), |sample| (sample.allocated, sample.os));
        Vram { estimated: self.memory.total(), allocator, os }
    }

    pub(crate) fn resources(&self) -> ResourcesSnapshot {
        let graph = self
            .graph_cache
            .as_ref()
            .filter(|_| self.pipelines.is_ok())
            .map(|(_, snapshot)| Arc::clone(snapshot))
            .unwrap_or_default();
        let categories = MemoryCategory::ALL.map(|category| CategoryUsage {
            category,
            used_bytes: self.memory.used(category),
            limit_bytes: category.limit(),
        });
        let memory = MemorySnapshot {
            total_bytes: self.memory.total(),
            limit_bytes: self.memory.limit(),
            categories,
            pooled_textures: self.pool.count(),
            vram: self.vram(),
        };
        ResourcesSnapshot { graph, memory }
    }

    pub(crate) fn has_pending_capture(&self) -> bool {
        self.capture.is_busy()
    }

    pub(crate) fn poll_capture(&mut self) -> Option<CaptureResult> {
        self.capture.poll(&mut self.memory, self.submissions.last_submitted())
    }

    pub(crate) fn cancel_capture_on_loss(&mut self) -> Option<CaptureResult> {
        let last_submitted = self.submissions.last_submitted();
        self.cached_shadow_map.release(&mut self.memory, last_submitted);
        self.shadow_taa_history.release(&mut self.memory, last_submitted);
        self.gtao_taa_history.release(&mut self.memory, last_submitted);
        self.atmosphere.release(&mut self.memory, last_submitted);
        self.ibl.release(&mut self.memory, last_submitted);
        self.gtao.release(&mut self.memory, last_submitted);
        self.shadow_cache.invalidate();
        self.gtao_prefilter_groups.clear();
        self.gtao_taa_groups.clear();
        self.shadow_mask_groups.clear();
        self.shadow_taa_groups.clear();
        self.shadow_groups.clear();
        self.prev_view_projection = None;
        self.prev_camera = None;
        self.prev_sun_dir = None;
        self.prev_shadows_active = false;
        self.prev_gtao_active = false;
        self.capture.cancel_on_loss(&mut self.memory)
    }

    pub(crate) fn discard_prepared_capture(&mut self) -> bool {
        self.capture.discard_prepared(&mut self.memory)
    }

    pub(crate) fn record(
        &mut self,
        gpu: &Gpu,
        target: &DrawTarget<'_>,
        frame: FrameId,
        queries: Option<&mut FrameQueries>,
        capture: Option<&CaptureRequest>,
    ) -> (wgpu::CommandEncoder, Option<CaptureResult>) {
        profiler::scope!("Renderer.Record");
        let view = target.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        let (encode_capture, mut immediate_capture) = match capture {
            Some(request) if self.capture.is_busy() => {
                (None, Some(CaptureResult { id: request.id, result: Err(CaptureError::Busy) }))
            }
            Some(request) if cfg!(debug_assertions) && self.pipelines.is_err() => {
                let error = if request.allow_stale_shaders {
                    CaptureError::NoWorkingShaders
                } else if let Some(message) = &self.shader_error {
                    CaptureError::ShaderError(message.clone())
                } else {
                    CaptureError::NoWorkingShaders
                };
                (None, Some(CaptureResult { id: request.id, result: Err(error) }))
            }
            Some(request)
                if cfg!(debug_assertions)
                    && !request.allow_stale_shaders
                    && self.shader_error.is_some() =>
            {
                let message = self.shader_error.clone().unwrap_or_default();
                (
                    None,
                    Some(CaptureResult {
                        id: request.id,
                        result: Err(CaptureError::ShaderError(message)),
                    }),
                )
            }
            other => (other, None),
        };
        match self.encode(gpu, &mut encoder, &view, target, frame, queries, encode_capture) {
            Ok(capture_result) => {
                self.draw_error = None;
                if capture_result.is_some() {
                    immediate_capture = capture_result;
                }
            }
            Err(DrawError::Shaders(error)) => {
                self.draw_error = None;
                report(&mut self.shader_error, error.to_string());
                clear(&mut encoder, &view);
                if let Some(request) = encode_capture {
                    immediate_capture = Some(CaptureResult {
                        id: request.id,
                        result: Err(CaptureError::NoWorkingShaders),
                    });
                }
            }
            Err(error) => {
                report(&mut self.draw_error, error.to_string());
                clear(&mut encoder, &view);
                if let Some(request) = encode_capture {
                    let capture_error = match error {
                        DrawError::Targets(PoolError::Memory(memory))
                        | DrawError::ShadowTaaHistory(ShadowTaaHistoryError::Memory(memory))
                        | DrawError::ShadowMap(ShadowMapError::Memory(memory))
                        | DrawError::Atmosphere(AtmosphereError::Memory(memory))
                        | DrawError::Ibl(IblError::Memory(memory))
                        | DrawError::Gtao(GtaoError::Memory(memory))
                        | DrawError::GtaoTaaHistory(GtaoTaaHistoryError::Memory(memory)) => {
                            CaptureError::Memory(memory)
                        }
                        other => CaptureError::BufferCreate(other.to_string()),
                    };
                    immediate_capture =
                        Some(CaptureResult { id: request.id, result: Err(capture_error) });
                }
            }
        }
        (encoder, immediate_capture)
    }

    pub(crate) fn submit(
        &mut self,
        gpu: &Gpu,
        encoders: impl IntoIterator<Item = wgpu::CommandEncoder>,
    ) -> wgpu::SubmissionIndex {
        let commands = encoders.into_iter().map(wgpu::CommandEncoder::finish);
        let (_, index) = self.submissions.submit(&gpu.queue, commands);
        self.capture.begin_map();
        index
    }

    pub(crate) fn save_pipeline_cache_after_frame(&mut self) {
        if self.pipelines.is_ok()
            && let Some(cache) = &mut self.pipeline_cache
        {
            cache.save_after_first_frame();
        }
    }

    pub(crate) fn save_pipeline_cache_on_exit(&mut self) {
        if let Some(cache) = &mut self.pipeline_cache {
            cache.save_if_changed();
        }
    }

    fn encode(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        output_view: &wgpu::TextureView,
        target: &DrawTarget<'_>,
        frame: FrameId,
        queries: Option<&mut FrameQueries>,
        capture: Option<&CaptureRequest>,
    ) -> Result<Option<CaptureResult>, DrawError> {
        let pipelines = self.pipelines.as_ref().map_err(Clone::clone)?;
        let settings = target.settings;
        let window = SurfaceSize::new(target.texture.width(), target.texture.height())
            .ok_or(GraphError::Unsupported { texture: "window" })?;
        let size = render_size(settings.render_size, window);
        let requested_view =
            capture.and_then(|request| request.debug_view).unwrap_or(settings.debug_view);
        let debug_view = match (requested_view, &pipelines.wireframe) {
            (DebugView::Wireframe, None) => DebugView::Lit,
            (view, _) => view,
        };
        let aspect = size.width.get() as f32 / size.height.get() as f32;
        let (width, height) = (size.width.get(), size.height.get());
        let prepass = debug_view != DebugView::Wireframe;
        let shadows_active = prepass && settings.shadows && settings.light.illuminance > 0.0;
        let contact_active = shadows_active && settings.contact_shadows;
        let gtao_active = prepass
            && settings.ambient_occlusion
            && matches!(debug_view, DebugView::Lit | DebugView::AmbientOcclusion);
        let view_projection = target.camera.view_projection(aspect);
        let inv_view_projection = view_projection.inverse();
        let sun_dir = settings.light.to_light.normalize_or(Vec3::Y);
        let altitude_km = camera_altitude_km(target.camera.position.y);
        let solar_irradiance =
            settings.light.color * settings.light.illuminance * SOLAR_EXPOSURE_SCALE;
        let atmosphere_created = self.atmosphere.ensure(
            gpu,
            &mut self.memory,
            &self.layouts,
            &self.atmosphere_uniforms,
        )?;
        let ibl_outcome = if let Some(sky_view) = self.atmosphere.sky_view_view() {
            self.ibl.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                &self.layouts,
                &self.atmosphere_uniforms,
                sky_view,
                atmosphere_created,
            )?
        } else {
            IblEnsureOutcome { targets_created: false, equirect_changed: false }
        };
        if (atmosphere_created || ibl_outcome.targets_created || ibl_outcome.equirect_changed)
            && let Some((equirect_view, equirect_sampler)) = self.ibl.equirect_binding()
        {
            self.atmosphere.update_sky_pass(
                &gpu.device,
                &self.layouts.sky_pass,
                &self.atmosphere_uniforms,
                equirect_view,
                equirect_sampler,
            );
        }
        if atmosphere_created || ibl_outcome.targets_created {
            self.shadow_groups.clear();
        }
        let equirect = self.ibl.is_equirectangular();
        let uniforms = frame_uniforms(
            target.camera,
            settings,
            debug_view,
            view_projection,
            altitude_km,
            equirect,
        );
        gpu.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));
        let atmosphere_uniforms = AtmosphereUniforms::new(
            inv_view_projection,
            target.camera.position,
            sun_dir,
            solar_irradiance,
            SkyParams {
                mode: if equirect { SKY_MODE_EQUIRECTANGULAR } else { SKY_MODE_PROCEDURAL },
                intensity: settings.sky_intensity,
                rotation_radians: settings.sky_rotation_degrees.to_radians(),
            },
        );
        gpu.queue.write_buffer(
            &self.atmosphere_uniforms,
            0,
            bytemuck::bytes_of(&atmosphere_uniforms),
        );
        let atmosphere_dirty = if equirect {
            AtmosphereDirty { transmittance: false, sky_view: false, aerial: false }
        } else {
            self.atmosphere.prepare(sun_dir, solar_irradiance, altitude_km, view_projection)
        };
        let ibl_dirty = self.ibl.prepare(
            atmosphere_dirty.sky_view,
            settings.sky_intensity,
            settings.sky_rotation_degrees,
        );
        let temporal_frame = self.shadow_frame_index % 64;
        if shadows_active {
            if self.cached_shadow_map.ensure(gpu, &mut self.memory)? {
                self.shadow_mask_groups.clear();
                self.shadow_cache.invalidate();
            }
            let history_recreated = self.shadow_taa_history.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                width,
                height,
            )?;
            if history_recreated {
                self.shadow_taa_groups.clear();
                self.shadow_groups.clear();
            }
            let sun_changed = self
                .prev_sun_dir
                .is_none_or(|prev| (sun_dir - prev).length_squared() > SUN_DIR_CHANGE_EPSILON_SQ);
            let shadow_taa_reset = history_recreated
                || self.shadow_taa_history.take_reset()
                || !self.prev_shadows_active
                || self.prev_contact_active != contact_active
                || self.prev_show_ground != settings.show_ground
                || sun_changed
                || self.prev_camera.is_none_or(|prev| camera_jumped(&prev, target.camera));
            let prev_view_projection = if shadow_taa_reset {
                view_projection
            } else {
                self.prev_view_projection.unwrap_or(view_projection)
            };
            let mask_params = ShadowMaskParams::new(
                inv_view_projection,
                target.camera.position,
                width,
                height,
                subtexel_jitter(self.shadow_frame_index),
            );
            let taa_params = ShadowTaaParams::new(
                inv_view_projection,
                prev_view_projection,
                width,
                height,
                shadow_taa_reset,
            );
            gpu.queue.write_buffer(&self.shadow_mask_uniforms, 0, bytemuck::bytes_of(&mask_params));
            gpu.queue.write_buffer(&self.shadow_taa_uniforms, 0, bytemuck::bytes_of(&taa_params));
        }
        let (static_revision, has_dynamic) = self.scene.as_ref().map_or((0, false), |scene| {
            (scene.static_shadow_revision(), scene.has_dynamic_objects())
        });
        let shadow_frame = self.shadow_cache.compute(&ShadowFrameInput {
            camera: target.camera,
            aspect,
            to_sun: settings.light.to_light,
            enabled: shadows_active,
            contact_enabled: contact_active,
            temporal_frame,
            static_revision,
            show_ground: settings.show_ground,
            has_dynamic,
        });
        gpu.queue.write_buffer(
            &self.shadow_uniforms,
            0,
            bytemuck::bytes_of(&shadow_frame.uniforms),
        );
        if shadows_active {
            for (buffer, cascade) in self.shadow_cascade_uniforms.iter().zip(&shadow_frame.cascades)
            {
                gpu.queue.write_buffer(buffer, 0, bytemuck::bytes_of(cascade));
            }
        }
        let bend_dispatches = contact_active.then(|| {
            build_bend_dispatches(view_projection, settings.light.to_light, width, height)
        });
        if let Some(list) = &bend_dispatches {
            for (index, dispatch) in list.as_slice().iter().enumerate() {
                let contact_params =
                    ContactShadowParams::for_dispatch(list, dispatch, width, height);
                let offset = u64::from(self.contact_shadow_uniform_stride) * index as u64;
                gpu.queue.write_buffer(
                    &self.contact_shadow_uniforms,
                    offset,
                    bytemuck::bytes_of(&contact_params),
                );
            }
        }

        if gtao_active {
            let gtao_recreated = self.gtao.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                &self.layouts,
                &self.gtao_uniforms,
                size,
            )?;
            let gtao_history_recreated = self.gtao_taa_history.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                width,
                height,
            )?;
            if gtao_recreated {
                self.gtao_prefilter_groups.clear();
            }
            if gtao_recreated || gtao_history_recreated {
                self.gtao_taa_groups.clear();
                self.shadow_groups.clear();
            }
            let gtao_taa_reset = should_reset_gtao_taa(&GtaoTaaResetState {
                history_recreated: gtao_history_recreated,
                history_needs_reset: self.gtao_taa_history.take_reset(),
                prev_active: self.prev_gtao_active,
                prev_show_ground: self.prev_show_ground,
                show_ground: settings.show_ground,
                prev_camera: self.prev_camera.as_ref(),
                camera: target.camera,
            });
            let prev_view_projection = if gtao_taa_reset {
                view_projection
            } else {
                self.prev_view_projection.unwrap_or(view_projection)
            };
            let gtao_params =
                GtaoUniforms::new(target.camera, width, height, self.gtao_frame_index);
            let gtao_taa_params = GtaoTaaParams::new(
                inv_view_projection,
                prev_view_projection,
                width,
                height,
                gtao_taa_reset,
            );
            gpu.queue.write_buffer(&self.gtao_uniforms, 0, bytemuck::bytes_of(&gtao_params));
            gpu.queue.write_buffer(
                &self.gtao_taa_uniforms,
                0,
                bytemuck::bytes_of(&gtao_taa_params),
            );
        }

        let tone_map_group = OnceCell::new();
        let copy_group = OnceCell::new();
        let hiz_build_group: OnceCell<HiZBuildGroups> = OnceCell::new();
        let hiz_read_group = OnceCell::new();
        let gtao_prefilter_group = OnceCell::new();
        let gtao_taa_group = OnceCell::new();
        let contact_shadow_build_group = OnceCell::new();
        let shadow_mask_group = OnceCell::new();
        let shadow_taa_group = OnceCell::new();
        let shadow_group = OnceCell::new();
        let limits = GraphLimits {
            max_dimension: gpu.device.limits().max_texture_dimension_2d,
            max_array_layers: gpu.device.limits().max_texture_array_layers,
        };
        let mut graph = Graph::new(limits);
        let desc = |format, width, height| TextureDesc {
            width,
            height,
            format,
            samples: 1,
            mips: 1,
            layers: 1,
        };
        let hiz_mips = hiz_mip_count(width, height);
        let scene_format =
            if debug_view == DebugView::Brightness { BRIGHTNESS } else { SCENE_COLOR };
        let scene_color = graph.texture("scene color", desc(scene_format, width, height));
        let depth = graph.texture("depth", desc(DEPTH, width, height));
        let hiz = prepass.then(|| {
            graph.texture(
                "hiz",
                TextureDesc { width, height, format: HIZ, samples: 1, mips: hiz_mips, layers: 1 },
            )
        });
        let contact_shadows = contact_active
            .then(|| graph.texture("contact_shadows", desc(CONTACT_SHADOWS, width, height)));
        let raw_shadow_mask = shadows_active
            .then(|| graph.texture("raw_shadow_mask", desc(SHADOW_MASK, width, height)));
        let display = graph.texture("display", desc(DISPLAY, width, height));
        let output = graph.output(
            "window",
            desc(target.texture.format(), window.width.get(), window.height.get()),
        );
        let copy = pipelines
            .copy_for(target.texture.format())
            .ok_or(GraphError::WrongUse { pass: "OutputPass", texture: "window" })?;

        let scene = self.scene.as_ref();
        let frame_group = &self.frame_group;
        let sky_pass_group = self.atmosphere.sky_pass_group();
        let gtao_targets = gtao_active.then(|| self.gtao.targets()).flatten();
        let scene_pipelines = match (debug_view, &pipelines.wireframe) {
            (DebugView::Brightness, _) => pipelines.brightness.as_draw(),
            (DebugView::Wireframe, Some(wireframe)) => DrawPipelines::uniform(wireframe),
            _ => pipelines.lit.as_draw(),
        };
        let depth_pipelines = pipelines.depth.as_draw();
        let multi_draw_count = gpu.capabilities.multi_draw_indirect_count;
        let opaque_depth_load = if prepass { DepthLoad::Load } else { DepthLoad::Clear(0.0) };
        let tone_map_cell = &tone_map_group;
        let copy_cell = &copy_group;
        let hiz_build_cell = &hiz_build_group;
        let hiz_read_cell = &hiz_read_group;
        let gtao_prefilter_cell = &gtao_prefilter_group;
        let gtao_taa_cell = &gtao_taa_group;
        let contact_shadow_build_cell = &contact_shadow_build_group;
        let shadow_mask_cell = &shadow_mask_group;
        let shadow_taa_cell = &shadow_taa_group;
        let shadow_cell = &shadow_group;
        let viewport = letterbox(size, window);
        let opaque_reads: Vec<_> = contact_shadows.into_iter().collect();
        let opaque_colors =
            [ColorTarget { texture: scene_color, load: ColorLoad::Clear(wgpu::Color::BLACK) }];
        graph.group(VIEWER_LOOP, |graph| {
            if let Some(hiz) = hiz {
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("FrustumCull", shadows_and_depth),
                        reads: &[],
                        writes: &[],
                    },
                    move |pass, _| {
                        if let Some(scene) = scene {
                            scene.encode_cull_phase1(pass, &pipelines.cull_phase1);
                        }
                    },
                );
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("OccluderDepthPrepass", shadows_and_depth),
                        color: &[],
                        depth: Some(DepthTarget {
                            texture: depth,
                            load: DepthLoad::Clear(0.0),
                            layer: 0,
                        }),
                        reads: &[],
                    },
                    move |pass, _| {
                        if let Some(scene) = scene {
                            pass.set_bind_group(0, frame_group);
                            scene.draw_depth_indirect(
                                pass,
                                depth_pipelines,
                                IndirectList::P1Normal,
                                IndirectList::P1Mirrored,
                                multi_draw_count,
                            );
                        }
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("HiZBuild", shadows_and_depth),
                        reads: &[depth],
                        writes: &[hiz],
                    },
                    move |pass, _| {
                        let Some(groups) = hiz_build_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.hiz_copy);
                        pass.set_bind_group(0, &groups.copy, &[]);
                        pass.dispatch_workgroups(
                            groups.width.div_ceil(HIZ_WORKGROUP_SIZE),
                            groups.height.div_ceil(HIZ_WORKGROUP_SIZE),
                            1,
                        );
                        if !groups.downsample.is_empty() {
                            pass.set_pipeline(&pipelines.hiz_downsample);
                            for (group, mip_width, mip_height) in &groups.downsample {
                                pass.set_bind_group(0, group, &[]);
                                pass.dispatch_workgroups(
                                    mip_width.div_ceil(HIZ_WORKGROUP_SIZE),
                                    mip_height.div_ceil(HIZ_WORKGROUP_SIZE),
                                    1,
                                );
                            }
                        }
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("OcclusionCull", shadows_and_depth),
                        reads: &[hiz],
                        writes: &[],
                    },
                    move |pass, _| {
                        if let Some(scene) = scene
                            && let Some(hiz_group) = hiz_read_cell.get()
                        {
                            scene.encode_cull_phase2(pass, &pipelines.cull_phase2, hiz_group);
                        }
                    },
                );
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("VisibleDepthPrepass", shadows_and_depth),
                        color: &[],
                        depth: Some(DepthTarget {
                            texture: depth,
                            load: DepthLoad::Load,
                            layer: 0,
                        }),
                        reads: &[],
                    },
                    move |pass, _| {
                        if let Some(scene) = scene {
                            pass.set_bind_group(0, frame_group);
                            scene.draw_depth_indirect(
                                pass,
                                depth_pipelines,
                                IndirectList::P2Normal,
                                IndirectList::P2Mirrored,
                                multi_draw_count,
                            );
                        }
                    },
                );
            }
            if let Some(targets) = gtao_targets {
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("GtaoPrefilterDepth", global_illumination),
                        reads: &[depth],
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(prefilter_group) = gtao_prefilter_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.gtao_prefilter_0_to_3);
                        pass.set_bind_group(0, prefilter_group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(GTAO_PREFILTER_TILE_SIZE),
                            height.div_ceil(GTAO_PREFILTER_TILE_SIZE),
                            1,
                        );
                        if let Some((mip4_group, mip4_w, mip4_h)) = targets.mip4_group() {
                            pass.set_pipeline(&pipelines.gtao_prefilter_mip4);
                            pass.set_bind_group(0, mip4_group, &[]);
                            pass.dispatch_workgroups(
                                mip4_w.div_ceil(GTAO_WORKGROUP_SIZE),
                                mip4_h.div_ceil(GTAO_WORKGROUP_SIZE),
                                1,
                            );
                        }
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("GtaoMain", global_illumination),
                        reads: &[],
                        writes: &[],
                    },
                    move |pass, _| {
                        pass.set_pipeline(&pipelines.gtao_main);
                        pass.set_bind_group(0, targets.main_group(), &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(GTAO_WORKGROUP_SIZE),
                            height.div_ceil(GTAO_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("GtaoDenoise", global_illumination),
                        reads: &[],
                        writes: &[],
                    },
                    move |pass, _| {
                        let groups_x = width.div_ceil(GTAO_DENOISE_TILE_WIDTH);
                        let groups_y = height.div_ceil(GTAO_WORKGROUP_SIZE);
                        pass.set_pipeline(&pipelines.gtao_denoise_final);
                        pass.set_bind_group(0, targets.denoise_group(), &[]);
                        pass.dispatch_workgroups(groups_x, groups_y, 1);
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("GtaoTaa", global_illumination),
                        reads: &[depth],
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(group) = gtao_taa_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.gtao_taa);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(GTAO_TAA_WORKGROUP_SIZE),
                            height.div_ceil(GTAO_TAA_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
            }
            if let Some(contact_shadows) = contact_shadows
                && let Some(list) = bend_dispatches
            {
                let contact_uniform_stride = self.contact_shadow_uniform_stride;
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("ScreenSpaceShadows", shadows_and_depth),
                        reads: &[depth],
                        writes: &[contact_shadows],
                    },
                    move |pass, _| {
                        let Some(group) = contact_shadow_build_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.contact_shadows);
                        for (index, dispatch) in list.as_slice().iter().enumerate() {
                            let offset = contact_uniform_stride * index as u32;
                            pass.set_bind_group(0, group, &[offset]);
                            pass.dispatch_workgroups(
                                dispatch.wave_count[0],
                                dispatch.wave_count[1],
                                dispatch.wave_count[2],
                            );
                        }
                    },
                );
            }
            if let Some(raw_shadow_mask) = raw_shadow_mask {
                let mut mask_reads = vec![depth];
                if let Some(contact_shadows) = contact_shadows {
                    mask_reads.push(contact_shadows);
                }
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("SunShadowMask", shadows_and_depth),
                        reads: &mask_reads,
                        writes: &[raw_shadow_mask],
                    },
                    move |pass, _| {
                        let Some(group) = shadow_mask_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.shadow_mask);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(SHADOW_TAA_WORKGROUP_SIZE),
                            height.div_ceil(SHADOW_TAA_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("ShadowTaa", shadows_and_depth),
                        reads: &[raw_shadow_mask, depth],
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(group) = shadow_taa_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.shadow_taa);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(SHADOW_TAA_WORKGROUP_SIZE),
                            height.div_ceil(SHADOW_TAA_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
            }
            graph.render(
                RenderPassDesc {
                    marker: profiler::marker!("OpaquePass", opaque),
                    color: &opaque_colors,
                    depth: Some(DepthTarget { texture: depth, load: opaque_depth_load, layer: 0 }),
                    reads: &opaque_reads,
                },
                move |pass, _| {
                    if let Some(scene) = scene
                        && let Some(group) = shadow_cell.get()
                    {
                        pass.set_bind_group(0, frame_group);
                        pass.set_bind_group(3, group);
                        if prepass {
                            scene.draw_opaque_indirect(pass, scene_pipelines, multi_draw_count);
                        } else {
                            scene.draw(pass, scene_pipelines, settings.show_ground);
                        }
                    }
                },
            );
            if debug_view == DebugView::Lit {
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("SkyPass", other),
                        color: &[ColorTarget { texture: scene_color, load: ColorLoad::Load }],
                        depth: Some(DepthTarget {
                            texture: depth,
                            load: DepthLoad::Load,
                            layer: 0,
                        }),
                        reads: &[],
                    },
                    move |pass, _| {
                        let Some(group) = sky_pass_group else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.sky_pass);
                        pass.set_bind_group(0, frame_group);
                        pass.set_bind_group(1, group);
                        pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                    },
                );
            }
            graph.render(
                RenderPassDesc {
                    marker: profiler::marker!("ToneMappingPass", post_processing),
                    color: &[ColorTarget {
                        texture: display,
                        load: ColorLoad::Clear(wgpu::Color::BLACK),
                    }],
                    depth: None,
                    reads: &[scene_color],
                },
                move |pass, _| {
                    let Some(group) = tone_map_cell.get() else {
                        return;
                    };
                    pass.set_pipeline(&pipelines.tone_map);
                    pass.set_bind_group(0, frame_group);
                    pass.set_bind_group(1, group);
                    pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                },
            );
            graph.render(
                RenderPassDesc {
                    marker: profiler::marker!("OutputPass", other),
                    color: &[ColorTarget {
                        texture: output,
                        load: ColorLoad::Clear(wgpu::Color::BLACK),
                    }],
                    depth: None,
                    reads: &[display],
                },
                move |pass, _| {
                    let Some(group) = copy_cell.get() else {
                        return;
                    };
                    pass.set_viewport(viewport);
                    pass.set_pipeline(copy);
                    pass.set_bind_group(0, group);
                    pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                },
            );
        });

        let plan = graph.plan()?;
        let acquired = self.pool.acquire(gpu, &mut self.memory, &self.submissions, plan.slots());
        for id in self.pool.drain_freed() {
            self.tone_map_groups.remove(&id);
            self.copy_groups.remove(&id);
            self.hiz_build_groups.retain(|&(depth_id, hiz_id), _| depth_id != id && hiz_id != id);
            self.hiz_read_groups.remove(&id);
            self.gtao_prefilter_groups.remove(&id);
            self.gtao_taa_groups.retain(|&(depth_id, _), _| depth_id != id);
            self.contact_shadow_build_groups
                .retain(|&(depth_id, contact_id), _| depth_id != id && contact_id != id);
            self.shadow_mask_groups.retain(|&(depth_id, contact_id, raw_id), _| {
                depth_id != id && contact_id != Some(id) && raw_id != id
            });
            self.shadow_taa_groups
                .retain(|&(raw_id, depth_id, _), _| raw_id != id && depth_id != id);
            self.shadow_groups.retain(|key, _| key.contact != Some(id));
        }
        let views = acquired?;
        let depth_pooled = plan.slot(depth).and_then(|slot| views.get(slot));
        let mut gtao_key = None;
        let mut gtao_view = self.gtao.fallback_view();
        if let Some(depth_pooled) = depth_pooled
            && let Some(targets) = gtao_targets
        {
            let group = cached_gtao_prefilter_group(
                &mut self.gtao_prefilter_groups,
                &gpu.device,
                &self.layouts.gtao_prefilter_0_to_3,
                &self.gtao_uniforms,
                self.gtao.point_sampler(),
                depth_pooled,
                targets.prefilter_mip_views(),
            );
            gtao_prefilter_group.get_or_init(|| group);

            if let (Some(prev_ao), Some(prev_depth), Some(curr_ao), Some(curr_depth)) = (
                self.gtao_taa_history.prev_ao_view(),
                self.gtao_taa_history.prev_depth_view(),
                self.gtao_taa_history.curr_ao_view(),
                self.gtao_taa_history.curr_depth_view(),
            ) {
                let write_index = self.gtao_taa_history.write_index();
                let taa_group = cached_gtao_taa_group(
                    &mut self.gtao_taa_groups,
                    &gpu.device,
                    &self.layouts.gtao_taa,
                    &self.gtao_taa_uniforms,
                    GtaoTaaViews {
                        current_ao: targets.ao_denoised_view(),
                        depth: depth_pooled,
                        prev_ao,
                        prev_depth,
                        curr_ao,
                        curr_depth,
                        write_index,
                    },
                );
                gtao_taa_group.get_or_init(|| taa_group);
                gtao_key = Some(write_index);
                gtao_view = curr_ao;
            }
        }
        let contact_pooled =
            contact_shadows.and_then(|texture| plan.slot(texture)).and_then(|slot| views.get(slot));
        if let Some(depth_pooled) = depth_pooled
            && let Some(contact_pooled) = contact_pooled
        {
            let group = cached_contact_shadow_build_group(
                &mut self.contact_shadow_build_groups,
                &gpu.device,
                &self.layouts.contact_shadows,
                &self.contact_shadow_uniforms,
                depth_pooled,
                contact_pooled,
            );
            contact_shadow_build_group.get_or_init(|| group);
        }
        let mut shadow_mask_key = None;
        let mut shadow_mask_view = self.texture_defaults.white_view();
        let mut shadow_contact_id = None;
        let mut shadow_contact_view = self.texture_defaults.white_view();
        if shadows_active
            && let Some(shadow_targets) = self.cached_shadow_map.targets()
            && let Some(raw_shadow_pooled) = raw_shadow_mask
                .and_then(|texture| plan.slot(texture))
                .and_then(|slot| views.get(slot))
            && let Some(depth_pooled) = depth_pooled
            && let (Some(prev_shadow), Some(prev_depth), Some(curr_shadow), Some(curr_depth)) = (
                self.shadow_taa_history.prev_shadow_view(),
                self.shadow_taa_history.prev_depth_view(),
                self.shadow_taa_history.curr_shadow_view(),
                self.shadow_taa_history.curr_depth_view(),
            )
        {
            let contact_id = contact_pooled.map(|view| view.id);
            let contact_view =
                contact_pooled.map_or(self.texture_defaults.white_view(), |view| &view.view);
            let mask_group = cached_shadow_mask_group(
                &mut self.shadow_mask_groups,
                &gpu.device,
                &self.layouts.shadow_mask,
                ShadowMaskBindings {
                    frame_uniforms: &self.uniforms,
                    shadow_uniforms: &self.shadow_uniforms,
                    mask_uniforms: &self.shadow_mask_uniforms,
                    shadow_sampler: &self.shadow_sampler,
                    depth: depth_pooled,
                    shadow_array: &shadow_targets.array_view,
                    contact_id,
                    contact_view,
                    raw_shadow: raw_shadow_pooled,
                },
            );
            shadow_mask_group.get_or_init(|| mask_group);

            let write_index = self.shadow_taa_history.write_index();
            let taa_group = cached_shadow_taa_group(
                &mut self.shadow_taa_groups,
                &gpu.device,
                &self.layouts.shadow_taa,
                &self.shadow_taa_uniforms,
                ShadowTaaViews {
                    raw_shadow: raw_shadow_pooled,
                    depth: depth_pooled,
                    prev_shadow,
                    prev_depth,
                    curr_shadow,
                    curr_depth,
                    write_index,
                },
            );
            shadow_taa_group.get_or_init(|| taa_group);

            shadow_mask_key = Some(write_index);
            shadow_mask_view = curr_shadow;
            shadow_contact_id = contact_id;
            shadow_contact_view = contact_view;
        }
        if let Some(ibl) = self.ibl.opaque_bindings()
            && let Some(aerial_view) = self.atmosphere.aerial_view()
        {
            let group = cached_shadow_group(
                &mut self.shadow_groups,
                &gpu.device,
                &self.layouts.shadows,
                ShadowGroupBindings {
                    shadow_uniforms: &self.shadow_uniforms,
                    shadow_mask_key,
                    shadow_mask_view,
                    contact_id: shadow_contact_id,
                    contact_view: shadow_contact_view,
                    ibl,
                    aerial_view,
                    atmosphere_uniforms: &self.atmosphere_uniforms,
                    gtao_key,
                    gtao_view,
                },
            );
            shadow_group.get_or_init(|| group);
        }
        if let Some(hiz) = hiz
            && let Some(depth_pooled) = plan.slot(depth).and_then(|slot| views.get(slot))
            && let Some(hiz_pooled) = plan.slot(hiz).and_then(|slot| views.get(slot))
        {
            let build_groups = cached_hiz_build_groups(
                &mut self.hiz_build_groups,
                &gpu.device,
                &self.layouts,
                depth_pooled,
                hiz_pooled,
                width,
                height,
                hiz_mips,
            );
            hiz_build_group.get_or_init(|| build_groups);
            let read_group = cached_hiz_read_group(
                &mut self.hiz_read_groups,
                &gpu.device,
                &self.layouts.cull_hiz,
                hiz_pooled,
            );
            hiz_read_group.get_or_init(|| read_group);
        }
        if prepass && let Some(scene) = self.scene.as_ref() {
            scene.prepare_cull(
                gpu,
                encoder,
                target.camera,
                aspect,
                width,
                height,
                hiz_mips,
                settings.show_ground,
            );
        }
        if let Some(pooled) = plan.slot(scene_color).and_then(|slot| views.get(slot)) {
            let group = cached_tone_map_group(
                &mut self.tone_map_groups,
                &gpu.device,
                &self.layouts.tone_map,
                pooled,
            );
            tone_map_group.get_or_init(|| group);
        }
        if let Some(pooled) = plan.slot(display).and_then(|slot| views.get(slot)) {
            let group = cached_copy_group(
                &mut self.copy_groups,
                &gpu.device,
                &self.layouts.copy,
                &self.sampler,
                pooled,
            );
            copy_group.get_or_init(|| group);
        }
        let key = GraphKey {
            render_size: size,
            window_size: window,
            window_format: target.texture.format(),
            debug_view,
            wireframe: pipelines.wireframe.is_some(),
            shadows_enabled: shadows_active,
            contact_shadows_enabled: contact_active,
            gtao_enabled: gtao_targets.is_some(),
        };
        if self.graph_cache.as_ref().is_none_or(|(cached, _)| *cached != key) {
            let (textures, passes) = graph.describe(&plan);
            let snapshot =
                Arc::new(GraphSnapshot { textures, passes, pipelines: pipelines.names() });
            self.graph_cache = Some((key, snapshot));
        }
        let mut capture_result = None;
        let (stale_shaders, shader_error) = if cfg!(debug_assertions) {
            (self.shader_error.is_some(), self.shader_error.clone())
        } else {
            (false, None)
        };
        let capture_copy = match capture {
            Some(request) => match graph.capture_target(&plan, request.target.texture_name()) {
                Ok(info) => {
                    match self.capture.prepare(
                        gpu,
                        &mut self.memory,
                        request.id,
                        frame,
                        info,
                        stale_shaders,
                        shader_error,
                    ) {
                        Ok(copy) => Some(copy),
                        Err(error) => {
                            capture_result =
                                Some(CaptureResult { id: request.id, result: Err(error) });
                            None
                        }
                    }
                }
                Err(error) => {
                    capture_result = Some(CaptureResult { id: request.id, result: Err(error) });
                    None
                }
            },
            None => None,
        };
        let mut queries = queries;
        if atmosphere_dirty.any() {
            record_atmosphere_passes(
                encoder,
                queries.as_deref_mut(),
                pipelines,
                &self.atmosphere,
                atmosphere_dirty,
            );
        }
        if ibl_dirty.any() {
            record_ibl_passes(encoder, queries.as_deref_mut(), pipelines, &self.ibl, ibl_dirty);
        }
        if shadows_active && let Some(shadow_targets) = self.cached_shadow_map.targets() {
            record_shadow_passes(
                gpu,
                encoder,
                queries.as_deref_mut(),
                ShadowRecordContext {
                    scene: self.scene.as_ref(),
                    pipelines,
                    cascade_groups: &self.shadow_cascade_groups,
                    targets: shadow_targets,
                    frame: &shadow_frame,
                    show_ground: settings.show_ground,
                    multi_draw_count,
                },
            );
        }
        graph.record(&plan, &gpu.device, encoder, &views, output_view, queries, capture_copy);
        if prepass && let Some(scene) = self.scene.as_mut() {
            scene.swap_visibility();
        }
        self.prev_view_projection = Some(view_projection);
        self.prev_camera = Some(*target.camera);
        self.prev_sun_dir = Some(sun_dir);
        self.prev_shadows_active = shadows_active;
        self.prev_contact_active = contact_active;
        self.prev_gtao_active = gtao_active;
        self.prev_show_ground = settings.show_ground;
        if shadows_active {
            self.shadow_taa_history.advance();
            self.shadow_frame_index = self.shadow_frame_index.wrapping_add(1);
        }
        if gtao_active {
            self.gtao_taa_history.advance();
            self.gtao_frame_index = self.gtao_frame_index.wrapping_add(1);
        }
        Ok(capture_result)
    }

    fn read_vram(&mut self, gpu: &Gpu) {
        let now = Instant::now();
        if self.vram.is_some_and(|sample| now.duration_since(sample.read_at) < VRAM_INTERVAL) {
            return;
        }
        let first = self.vram.is_none();
        let os = budget::device_local(&gpu.device);
        let allocated = gpu.device.generate_allocator_report().map(|report| Allocated {
            allocated: report.total_allocated_bytes,
            reserved: report.total_reserved_bytes,
        });
        self.vram = Some(VramSample { read_at: now, os, allocated });
        self.memory.set_device_limit(os.map(|budget| budget.budget));
        if first {
            match os {
                Some(budget) => info!(
                    usage_mib = budget.usage / MIB,
                    budget_mib = budget.budget / MIB,
                    limit_mib = self.memory.limit() / MIB,
                    "GPU memory"
                ),
                None => {
                    info!(limit_mib = self.memory.limit() / MIB, "GPU memory available is unknown")
                }
            }
        }
    }

    #[cfg(debug_assertions)]
    fn take_reloads(&mut self) {
        if let Some(reload) = self.reloader.take() {
            match reload {
                Reload::Built(pipelines, sources) => {
                    self.pipelines = Ok(pipelines);
                    self.working_sources = Some(sources);
                    self.shader_error = None;
                    self.atmosphere.invalidate();
                    self.ibl.invalidate_all();
                    self.gtao_taa_history.mark_reset();
                    info!("shaders reloaded");
                }
                Reload::Failed(error) => {
                    report(&mut self.shader_error, error.to_string());
                    if self.pipelines.is_err() {
                        self.pipelines = Err(error);
                    }
                }
                Reload::Cleared => self.shader_error = None,
            }
        }
    }
}

impl Drop for Renderer {
    fn drop(&mut self) {
        let last_submitted = self.submissions.last_submitted();
        self.atmosphere.release(&mut self.memory, last_submitted);
        self.ibl.release(&mut self.memory, last_submitted);
        self.gtao.release(&mut self.memory, last_submitted);
        self.gtao_taa_history.release(&mut self.memory, last_submitted);
    }
}

fn record_atmosphere_passes(
    encoder: &mut wgpu::CommandEncoder,
    mut queries: Option<&mut FrameQueries>,
    pipelines: &Pipelines,
    atmosphere: &AtmosphereResources,
    dirty: AtmosphereDirty,
) {
    let Some(groups) = atmosphere.groups() else {
        return;
    };
    let mut dispatch = |marker: GpuMarker,
                        pipeline: &wgpu::ComputePipeline,
                        group: &wgpu::BindGroup,
                        workgroups: [u32; 3]| {
        let timestamp_writes =
            queries.as_deref_mut().and_then(|q| q.pass(marker, 0)).map(|writes| {
                wgpu::ComputePassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
                    end_of_pass_write_index: writes.end_of_pass_write_index,
                }
            });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some(marker.name),
            timestamp_writes,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, group, &[]);
        pass.dispatch_workgroups(workgroups[0], workgroups[1], workgroups[2]);
    };

    if dirty.transmittance {
        dispatch(
            profiler::marker!("SkyTransmittance", other),
            &pipelines.sky_transmittance,
            &groups.transmittance,
            [
                TRANSMITTANCE_SIZE[0].div_ceil(SKY_WORKGROUP_SIZE),
                TRANSMITTANCE_SIZE[1].div_ceil(SKY_WORKGROUP_SIZE),
                1,
            ],
        );
        dispatch(
            profiler::marker!("SkyMultiScatter", other),
            &pipelines.sky_multiscatter,
            &groups.multiscatter,
            [
                MULTISCATTER_SIZE[0].div_ceil(SKY_WORKGROUP_SIZE),
                MULTISCATTER_SIZE[1].div_ceil(SKY_WORKGROUP_SIZE),
                1,
            ],
        );
    }
    if dirty.sky_view {
        dispatch(
            profiler::marker!("SkyView", other),
            &pipelines.sky_view,
            &groups.sky_view,
            [
                SKY_VIEW_SIZE[0].div_ceil(SKY_WORKGROUP_SIZE),
                SKY_VIEW_SIZE[1].div_ceil(SKY_WORKGROUP_SIZE),
                1,
            ],
        );
    }
    if dirty.aerial {
        dispatch(
            profiler::marker!("SkyAerialPerspective", other),
            &pipelines.sky_aerial,
            &groups.aerial,
            [
                AERIAL_SIZE[0].div_ceil(AERIAL_WORKGROUP_SIZE),
                AERIAL_SIZE[1].div_ceil(AERIAL_WORKGROUP_SIZE),
                AERIAL_SIZE[2].div_ceil(AERIAL_WORKGROUP_SIZE),
            ],
        );
    }
}

fn record_ibl_passes(
    encoder: &mut wgpu::CommandEncoder,
    mut queries: Option<&mut FrameQueries>,
    pipelines: &Pipelines,
    ibl: &SkyIblResources,
    dirty: IblDirty,
) {
    let Some(groups) = ibl.groups() else {
        return;
    };

    if dirty.brdf_lut {
        dispatch_compute_pass(
            encoder,
            queries.as_deref_mut(),
            profiler::marker!("IblBrdfLut", other),
            &pipelines.ibl_brdf_lut,
            &groups.brdf_lut,
            [
                BRDF_LUT_SIZE.div_ceil(IBL_WORKGROUP_SIZE),
                BRDF_LUT_SIZE.div_ceil(IBL_WORKGROUP_SIZE),
                1,
            ],
        );
    }
    if dirty.env {
        let (capture_pipeline, capture_group) = if ibl.is_equirectangular() {
            (&pipelines.ibl_env_capture_equirect, &groups.env_capture_equirect)
        } else {
            (&pipelines.ibl_env_capture, &groups.env_capture)
        };
        dispatch_compute_pass(
            encoder,
            queries.as_deref_mut(),
            profiler::marker!("IblEnvCapture", other),
            capture_pipeline,
            capture_group,
            [
                ENV_CUBE_SIZE.div_ceil(IBL_WORKGROUP_SIZE),
                ENV_CUBE_SIZE.div_ceil(IBL_WORKGROUP_SIZE),
                ENV_CUBE_FACES,
            ],
        );
        {
            let marker = profiler::marker!("IblPrefilter", other);
            let timestamp_writes =
                queries.as_deref_mut().and_then(|q| q.pass(marker, 0)).map(|writes| {
                    wgpu::ComputePassTimestampWrites {
                        query_set: writes.query_set,
                        beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
                        end_of_pass_write_index: writes.end_of_pass_write_index,
                    }
                });
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(marker.name),
                timestamp_writes,
            });
            pass.set_pipeline(&pipelines.ibl_prefilter);
            for (slot, group) in groups.prefilter.iter().enumerate() {
                let side = env_cube_mip_size((slot + 1) as u32);
                pass.set_bind_group(0, group, &[]);
                pass.dispatch_workgroups(
                    side.div_ceil(IBL_WORKGROUP_SIZE),
                    side.div_ceil(IBL_WORKGROUP_SIZE),
                    ENV_CUBE_FACES,
                );
            }
        }
        dispatch_compute_pass(
            encoder,
            queries,
            profiler::marker!("IblIrradianceSh", other),
            &pipelines.ibl_irradiance_sh,
            &groups.irradiance_sh,
            [1, 1, 1],
        );
    }
}

fn dispatch_compute_pass(
    encoder: &mut wgpu::CommandEncoder,
    queries: Option<&mut FrameQueries>,
    marker: GpuMarker,
    pipeline: &wgpu::ComputePipeline,
    group: &wgpu::BindGroup,
    workgroups: [u32; 3],
) {
    let timestamp_writes =
        queries.and_then(|q| q.pass(marker, 0)).map(|writes| wgpu::ComputePassTimestampWrites {
            query_set: writes.query_set,
            beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
            end_of_pass_write_index: writes.end_of_pass_write_index,
        });
    let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
        label: Some(marker.name),
        timestamp_writes,
    });
    pass.set_pipeline(pipeline);
    pass.set_bind_group(0, group, &[]);
    pass.dispatch_workgroups(workgroups[0], workgroups[1], workgroups[2]);
}

fn record_shadow_passes(
    gpu: &Gpu,
    encoder: &mut wgpu::CommandEncoder,
    mut queries: Option<&mut FrameQueries>,
    ctx: ShadowRecordContext<'_>,
) {
    if let Some(scene) = ctx.scene {
        scene.prepare_shadow_cull(
            gpu,
            encoder,
            &ctx.frame.planes,
            ctx.frame.uniforms.texel_sizes,
            ctx.show_ground,
            ctx.frame.primary_modes,
        );
        let marker = profiler::marker!("SunShadowCull", shadows_and_depth);
        let timestamp_writes =
            queries.as_deref_mut().and_then(|q| q.pass(marker, 0)).map(|writes| {
                wgpu::ComputePassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
                    end_of_pass_write_index: writes.end_of_pass_write_index,
                }
            });
        let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
            label: Some(marker.name),
            timestamp_writes,
        });
        scene.encode_shadow_cull(&mut pass, &ctx.pipelines.shadow_cull);
    }

    for (cascade, marker) in SUN_SHADOW_DYNAMIC_MARKERS.into_iter().enumerate() {
        record_shadow_depth_pass(
            encoder,
            queries.as_deref_mut(),
            &ctx,
            ShadowDepthTarget {
                marker,
                view: &ctx.targets.active_layers[cascade],
                load: wgpu::LoadOp::Clear(1.0),
                cascade,
            },
        );
    }

    for (slot, marker) in SUN_SHADOW_STATIC_MARKERS.into_iter().enumerate() {
        if ctx.frame.static_rebuild[slot] {
            let cascade = CACHED_CASCADE_START + slot;
            record_shadow_depth_pass(
                encoder,
                queries.as_deref_mut(),
                &ctx,
                ShadowDepthTarget {
                    marker,
                    view: &ctx.targets.static_layers[slot],
                    load: wgpu::LoadOp::Clear(1.0),
                    cascade,
                },
            );
        }
    }

    for slot in 0..CACHED_CASCADE_COUNT {
        if ctx.frame.copy_static[slot] {
            let cascade = (CACHED_CASCADE_START + slot) as u32;
            encoder.copy_texture_to_texture(
                wgpu::TexelCopyTextureInfo {
                    texture: &ctx.targets.static_cache,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: slot as u32 },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::TexelCopyTextureInfo {
                    texture: &ctx.targets.active,
                    mip_level: 0,
                    origin: wgpu::Origin3d { x: 0, y: 0, z: cascade },
                    aspect: wgpu::TextureAspect::All,
                },
                wgpu::Extent3d {
                    width: SHADOW_RESOLUTION,
                    height: SHADOW_RESOLUTION,
                    depth_or_array_layers: 1,
                },
            );
        }
    }

    if ctx.frame.has_dynamic_overlay()
        && let Some(scene) = ctx.scene
    {
        scene.prepare_shadow_dynamic_cull(
            gpu,
            encoder,
            &ctx.frame.planes,
            ctx.frame.uniforms.texel_sizes,
            ctx.show_ground,
            ctx.frame.dynamic_modes,
        );
        let marker = profiler::marker!("SunShadowCullDynamic", shadows_and_depth);
        let timestamp_writes =
            queries.as_deref_mut().and_then(|q| q.pass(marker, 0)).map(|writes| {
                wgpu::ComputePassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
                    end_of_pass_write_index: writes.end_of_pass_write_index,
                }
            });
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some(marker.name),
                timestamp_writes,
            });
            scene.encode_shadow_dynamic_cull(&mut pass, &ctx.pipelines.shadow_cull);
        }

        for (slot, marker) in SUN_SHADOW_OVERLAY_MARKERS.into_iter().enumerate() {
            let cascade = CACHED_CASCADE_START + slot;
            if ctx.frame.dynamic_modes[cascade] == CascadeCullMode::DynamicOnly {
                record_shadow_depth_pass(
                    encoder,
                    queries.as_deref_mut(),
                    &ctx,
                    ShadowDepthTarget {
                        marker,
                        view: &ctx.targets.active_layers[cascade],
                        load: wgpu::LoadOp::Load,
                        cascade,
                    },
                );
            }
        }
    }
}

fn record_shadow_depth_pass(
    encoder: &mut wgpu::CommandEncoder,
    mut queries: Option<&mut FrameQueries>,
    ctx: &ShadowRecordContext<'_>,
    target: ShadowDepthTarget<'_>,
) {
    let timestamp_writes = queries.as_deref_mut().and_then(|q| q.pass(target.marker, 0));
    let timed = timestamp_writes.is_some();
    let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some(target.marker.name),
        color_attachments: &[],
        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
            view: target.view,
            depth_ops: Some(wgpu::Operations { load: target.load, store: wgpu::StoreOp::Store }),
            stencil_ops: None,
        }),
        timestamp_writes,
        occlusion_query_set: None,
        multiview_mask: None,
    });
    let mut pass = PassEncoder::new(render_pass);
    if let Some(scene) = ctx.scene {
        pass.set_bind_group(0, &ctx.cascade_groups[target.cascade]);
        scene.draw_shadow_indirect(
            &mut pass,
            ctx.pipelines.shadow_depth.as_draw(),
            target.cascade,
            ctx.multi_draw_count,
        );
    }
    let stats = pass.finish();
    if timed && let Some(queries) = queries {
        queries.stats(stats);
    }
}

fn create_shadow_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bindings: &ShadowGroupBindings<'_>,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("shadows"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: bindings.shadow_uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(bindings.shadow_mask_view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(bindings.contact_view),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: bindings.ibl.irradiance_sh.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(bindings.ibl.env_cube_view),
            },
            wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(bindings.ibl.brdf_lut_view),
            },
            wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::TextureView(bindings.aerial_view),
            },
            wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::Sampler(bindings.ibl.env_sampler),
            },
            wgpu::BindGroupEntry {
                binding: 8,
                resource: bindings.atmosphere_uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 9,
                resource: wgpu::BindingResource::TextureView(bindings.gtao_view),
            },
        ],
    })
}

fn cached_contact_shadow_build_group(
    groups: &mut HashMap<(PooledTextureId, PooledTextureId), wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    depth: &PooledView,
    contact: &PooledView,
) -> wgpu::BindGroup {
    groups
        .entry((depth.id, contact.id))
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("contact shadows"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                            buffer: uniforms,
                            offset: 0,
                            size: NonZeroU64::new(size_of::<ContactShadowParams>() as u64),
                        }),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&contact.view),
                    },
                ],
            })
        })
        .clone()
}

fn cached_shadow_group(
    groups: &mut HashMap<ShadowGroupKey, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bindings: ShadowGroupBindings<'_>,
) -> wgpu::BindGroup {
    let key = ShadowGroupKey {
        shadow_mask: bindings.shadow_mask_key,
        contact: bindings.contact_id,
        gtao: bindings.gtao_key,
    };
    groups.entry(key).or_insert_with(|| create_shadow_bind_group(device, layout, &bindings)).clone()
}

fn cached_gtao_prefilter_group(
    groups: &mut HashMap<PooledTextureId, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    point_sampler: &wgpu::Sampler,
    depth: &PooledView,
    mip_views: &[wgpu::TextureView; 4],
) -> wgpu::BindGroup {
    groups
        .entry(depth.id)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gtao prefilter 0..3"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(point_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&mip_views[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&mip_views[1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&mip_views[2]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(&mip_views[3]),
                    },
                ],
            })
        })
        .clone()
}

fn cached_shadow_mask_group(
    groups: &mut HashMap<
        (PooledTextureId, Option<PooledTextureId>, PooledTextureId),
        wgpu::BindGroup,
    >,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bindings: ShadowMaskBindings<'_>,
) -> wgpu::BindGroup {
    groups
        .entry((bindings.depth.id, bindings.contact_id, bindings.raw_shadow.id))
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shadow mask"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: bindings.frame_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: bindings.shadow_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: bindings.mask_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&bindings.depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(bindings.shadow_array),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::Sampler(bindings.shadow_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(bindings.contact_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&bindings.raw_shadow.view),
                    },
                ],
            })
        })
        .clone()
}

fn cached_gtao_taa_group(
    groups: &mut HashMap<(PooledTextureId, usize), wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    views: GtaoTaaViews<'_>,
) -> wgpu::BindGroup {
    groups
        .entry((views.depth.id, views.write_index))
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gtao taa"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(views.current_ao),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&views.depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(views.prev_ao),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(views.prev_depth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(views.curr_ao),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(views.curr_depth),
                    },
                ],
            })
        })
        .clone()
}

fn cached_shadow_taa_group(
    groups: &mut HashMap<(PooledTextureId, PooledTextureId, usize), wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    uniforms: &wgpu::Buffer,
    views: ShadowTaaViews<'_>,
) -> wgpu::BindGroup {
    groups
        .entry((views.raw_shadow.id, views.depth.id, views.write_index))
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shadow taa"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: uniforms.as_entire_binding() },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&views.raw_shadow.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&views.depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(views.prev_shadow),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(views.prev_depth),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(views.curr_shadow),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(views.curr_depth),
                    },
                ],
            })
        })
        .clone()
}

fn cached_hiz_build_groups(
    groups: &mut HashMap<(PooledTextureId, PooledTextureId), HiZBuildGroups>,
    device: &wgpu::Device,
    layouts: &Layouts,
    depth: &PooledView,
    hiz: &PooledView,
    width: u32,
    height: u32,
    mips: u32,
) -> HiZBuildGroups {
    groups
        .entry((depth.id, hiz.id))
        .or_insert_with(|| {
            let mip_views: Vec<wgpu::TextureView> = (0..mips)
                .map(|level| {
                    hiz.texture.create_view(&wgpu::TextureViewDescriptor {
                        label: Some("hiz mip"),
                        format: Some(HIZ),
                        dimension: Some(wgpu::TextureViewDimension::D2),
                        base_mip_level: level,
                        mip_level_count: Some(1),
                        base_array_layer: 0,
                        array_layer_count: Some(1),
                        ..wgpu::TextureViewDescriptor::default()
                    })
                })
                .collect();
            let copy = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hiz copy"),
                layout: &layouts.hiz_copy,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&mip_views[0]),
                    },
                ],
            });
            let mut downsample = Vec::with_capacity(mips.saturating_sub(1) as usize);
            for level in 1..mips {
                let (mip_width, mip_height) = hiz_mip_size(width, height, level);
                let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                    label: Some("hiz downsample"),
                    layout: &layouts.hiz_downsample,
                    entries: &[
                        wgpu::BindGroupEntry {
                            binding: 1,
                            resource: wgpu::BindingResource::TextureView(
                                &mip_views[level as usize],
                            ),
                        },
                        wgpu::BindGroupEntry {
                            binding: 2,
                            resource: wgpu::BindingResource::TextureView(
                                &mip_views[(level - 1) as usize],
                            ),
                        },
                    ],
                });
                downsample.push((group, mip_width, mip_height));
            }
            HiZBuildGroups { copy, downsample, width, height }
        })
        .clone()
}

fn cached_hiz_read_group(
    groups: &mut HashMap<PooledTextureId, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    hiz: &PooledView,
) -> wgpu::BindGroup {
    groups
        .entry(hiz.id)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("cull hiz"),
                layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&hiz.view),
                }],
            })
        })
        .clone()
}

fn cached_tone_map_group(
    groups: &mut HashMap<PooledTextureId, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    pooled: &PooledView,
) -> wgpu::BindGroup {
    groups
        .entry(pooled.id)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("tone map"),
                layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&pooled.view),
                }],
            })
        })
        .clone()
}

fn cached_copy_group(
    groups: &mut HashMap<PooledTextureId, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    pooled: &PooledView,
) -> wgpu::BindGroup {
    groups
        .entry(pooled.id)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("copy"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&pooled.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            })
        })
        .clone()
}

fn report(slot: &mut Option<String>, message: String) {
    if slot.as_ref() != Some(&message) {
        error!("{message}");
        *slot = Some(message);
    }
}

fn render_size(setting: RenderSize, window: SurfaceSize) -> SurfaceSize {
    match setting {
        RenderSize::Window => window,
        RenderSize::Fixed(size) => {
            let (min, max) = (*RENDER_SIDE.start(), *RENDER_SIDE.end());
            SurfaceSize::new(size.width.get().clamp(min, max), size.height.get().clamp(min, max))
                .unwrap_or(window)
        }
    }
}

fn letterbox(size: SurfaceSize, window: SurfaceSize) -> [f32; 4] {
    let (width, height) = (size.width.get() as f32, size.height.get() as f32);
    let (window_width, window_height) = (window.width.get() as f32, window.height.get() as f32);
    let scale = (window_width / width).min(window_height / height);
    let shown_width = (width * scale).min(window_width);
    let shown_height = (height * scale).min(window_height);
    let x = ((window_width - shown_width) * 0.5).max(0.0);
    let y = ((window_height - shown_height) * 0.5).max(0.0);
    let shown_width = shown_width.min(window_width - x);
    let shown_height = shown_height.min(window_height - y);
    [x, y, shown_width, shown_height]
}

fn frame_uniforms(
    camera: &Camera,
    settings: &RenderSettings,
    debug_view: DebugView,
    view_projection: Mat4,
    altitude_km: f32,
    equirect: bool,
) -> FrameUniforms {
    let light = settings.light;
    let attenuated_light = if equirect {
        light.color * light.illuminance
    } else {
        let sun_dir = light.to_light.normalize_or(Vec3::Y);
        let transmittance = sun_transmittance(altitude_km, sun_dir.y);
        light.color * light.illuminance * transmittance * SOLAR_EXPOSURE_SCALE
    };
    FrameUniforms {
        view_projection: view_projection.to_cols_array_2d(),
        camera_position: camera.position.to_array(),
        exposure: settings.exposure(),
        to_light: light.to_light.to_array(),
        debug_view: debug_view.shader_value(),
        light: attenuated_light.to_array(),
        tone_mapper: settings.tone_mapper.shader_value(),
    }
}

fn clear(encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView) {
    encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("clear"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(FALLBACK_CLEAR),
                store: wgpu::StoreOp::Store,
            },
        })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_uniforms_is_16_byte_aligned() {
        assert_eq!(size_of::<FrameUniforms>() % 16, 0);
        assert_eq!(size_of::<FrameUniforms>(), 112);
    }

    #[test]
    fn letterbox_stays_within_window_bounds() {
        let cases = [
            ((3, 3), (1000, 1000)),
            ((7, 3), (1000, 1000)),
            ((1280, 720), (1366, 768)),
            ((1920, 1080), (1919, 1079)),
            ((1024, 768), (1023, 767)),
            ((1, 4096), (1001, 1001)),
            ((4096, 1), (1001, 1001)),
        ];
        for ((w, h), (ww, wh)) in cases {
            let size = SurfaceSize::new(w, h).unwrap();
            let window = SurfaceSize::new(ww, wh).unwrap();
            let [x, y, width, height] = letterbox(size, window);
            assert!(x >= 0.0 && y >= 0.0, "negative origin for {w}x{h} in {ww}x{wh}");
            assert!(width > 0.0 && height > 0.0, "empty viewport for {w}x{h} in {ww}x{wh}");
            assert!(x + width <= ww as f32, "width overflow for {w}x{h} in {ww}x{wh}");
            assert!(y + height <= wh as f32, "height overflow for {w}x{h} in {ww}x{wh}");
        }
    }
}
