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
    capture::{CaptureError, CaptureRequest, CaptureResult, CaptureSlot, DISPLAY_TEXTURE},
    device::{ErrorScope, Gpu},
    frame::{FrameId, SurfaceSize, UploadProgress},
    graph::{
        ColorLoad, ColorTarget, ComputePassDesc, DepthLoad, DepthTarget, Graph, GraphError,
        GraphLimits, PoolError, PooledTextureId, PooledView, RenderPassDesc, TextureDesc,
        TextureId, TexturePool,
    },
    memory::{GpuMemory, GpuSerial, MIB, MemoryCategory, MemoryError, Reservation, Submissions},
    pass::PassEncoder,
    passes::{
        ao::{
            AO_WORKGROUP_SIZE, AoError, AoHistory, AoResetState, AoResources, AoUniforms,
            AoUpsampleParams, AoUpsampleViews, should_reset_ao_history,
        },
        bloom::{
            BLOOM_FORMAT, BloomParams, BloomResources, LensFlareParams, MAX_BLOOM_PASSES,
            ToneMapParams, bloom_mip_name, bloom_mip_sizes,
        },
        clouds::{
            CLOUD_WORKGROUP_SIZE, CloudError, CloudResources, CloudUniforms, DETAIL_SIZE,
            NOISE_WORKGROUP_2D, NOISE_WORKGROUP_3D, SHADOW_EXTENT_KM, SHADOW_SIZE, SHAPE_SIZE,
            WEATHER_SIZE, shadow_view_projection, should_reset_cloud_history,
        },
        culling::{HiZBuild, IndirectList, hiz_mip_count},
        exposure::{ExposureParams, ExposureResources, HISTOGRAM_WORKGROUP_SIZE},
        ibl::{
            BRDF_LUT_SIZE, CAPTURE_SLICE_FACES, ENV_CUBE_FACES, ENV_CUBE_SIZE, EnvironmentMap,
            IBL_WORKGROUP_SIZE, IblCadence, IblCloudBindings, IblDirty, IblEnsureOutcome,
            IblEnvUpdate, IblError, IblOpaqueBindings, IblSlice, SkyIblResources,
            env_cube_mip_size,
        },
        shadows::{
            CascadeCullMode, CascadeHistory, ContactShadowParams, MAX_BEND_DISPATCHES,
            MAX_SHADOW_CASCADES, ShadowCascadeUniform, ShadowDenoiseParams, ShadowFrame,
            ShadowFrameInput, ShadowMaskParams, ShadowUniforms, build_bend_dispatches,
            compute_shadow_frame,
        },
        sky::{
            AERIAL_SIZE, AERIAL_WORKGROUP_SIZE, AtmosphereDirty, AtmosphereError,
            AtmosphereResources, AtmosphereUniforms, MULTISCATTER_SIZE, SKY_MODE_EQUIRECTANGULAR,
            SKY_MODE_PROCEDURAL, SKY_VIEW_SIZE, SKY_WORKGROUP_SIZE, SOLAR_EXPOSURE_SCALE,
            SkyParams, TRANSMITTANCE_SIZE, camera_altitude_km, sun_transmittance,
        },
        stbn::{StbnError, StbnResources},
        taa::{
            LinearDepthHistory, ScalarTaaHistory, ScalarTaaHistoryError, ScalarTaaParams,
            ScalarTaaViews, TAA_WORKGROUP_SIZE, TaaHistory, TaaParams, TaaViews, TemporalBlend,
            apply_projection_jitter, camera_jumped, halton_jitter,
        },
    },
    pipeline_cache::PipelineCache,
    pipelines::{
        self, BRIGHTNESS, CONTACT_SHADOWS, DEPTH, DEPTH_NORMALS, DISPLAY, DrawPipelines, HIZ,
        Layouts, Pipelines, SCENE_COLOR, SHADOW_DEPTH, SHADOW_MASK, VELOCITY,
    },
    resources::{CategoryUsage, GraphSnapshot, MemorySnapshot, ResourcesSnapshot},
    scene::{GpuScene, SceneError, SceneUpdate, TextureDefaults},
    settings::{
        AntiAliasingMode, CascadeSettings, Clouds, Environment, ExposureMode, RenderSettings,
        RenderSize, ViewMode,
    },
    shader::{ShaderError, Sources},
    timing::FrameQueries,
};

const VRAM_INTERVAL: Duration = Duration::from_millis(500);
const FALLBACK_CLEAR: wgpu::Color = wgpu::Color { r: 0.012, g: 0.013, b: 0.016, a: 1.0 };
const FULLSCREEN_VERTICES: u32 = 3;
const VIEWER_LOOP: &str = "ViewerLoop";
const SHADOW_MAP_NAME: &str = "sun shadow map";
const SUN_DIR_CHANGE_EPSILON_SQ: f32 = 1e-8;
const DEPTH_NORMALS_CLEAR: wgpu::Color = wgpu::Color { r: 0.5, g: 0.5, b: 0.5, a: 0.0 };
const SUN_SHADOW_CASCADE_MARKERS: [GpuMarker; MAX_SHADOW_CASCADES] = [
    profiler::marker!("SunShadowCascade0", shadows_and_depth),
    profiler::marker!("SunShadowCascade1", shadows_and_depth),
    profiler::marker!("SunShadowCascade2", shadows_and_depth),
    profiler::marker!("SunShadowCascade3", shadows_and_depth),
];

struct FrameMatrices {
    view_projection: Mat4,
    unjittered_view_projection: Mat4,
    prev_unjittered_view_projection: Mat4,
    jitter_offset: (f32, f32),
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct FrameUniforms {
    pub(crate) view_projection: [[f32; 4]; 4],
    pub(crate) unjittered_view_projection: [[f32; 4]; 4],
    pub(crate) prev_unjittered_view_projection: [[f32; 4]; 4],
    pub(crate) camera_position: [f32; 3],
    pub(crate) exposure: f32,
    pub(crate) to_light: [f32; 3],
    pub(crate) view_mode: u32,
    pub(crate) light: [f32; 3],
    pub(crate) tone_mapper: u32,
    pub(crate) jitter_offset: [f32; 2],
    pub(crate) _pad: [f32; 2],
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
    TaaHistory(#[from] ScalarTaaHistoryError),
    #[error(transparent)]
    ShadowMap(#[from] ShadowMapError),
    #[error(transparent)]
    Atmosphere(#[from] AtmosphereError),
    #[error(transparent)]
    Ibl(#[from] IblError),
    #[error(transparent)]
    Ao(#[from] AoError),
    #[error(transparent)]
    Stbn(#[from] StbnError),
    #[error(transparent)]
    Clouds(#[from] CloudError),
}

struct ShadowMapTargets {
    _active: wgpu::Texture,
    array_view: wgpu::TextureView,
    active_layers: [wgpu::TextureView; MAX_SHADOW_CASCADES],
    resolution: u32,
    reservation: Reservation,
}

impl ShadowMapTargets {
    fn new(gpu: &Gpu, memory: &mut GpuMemory, resolution: u32) -> Result<Self, ShadowMapError> {
        let texel = u64::from(
            SHADOW_DEPTH.block_copy_size(Some(wgpu::TextureAspect::DepthOnly)).unwrap_or(2),
        );
        let layer_bytes = u64::from(resolution) * u64::from(resolution) * texel;
        let total_bytes = layer_bytes * MAX_SHADOW_CASCADES as u64;
        let reservation =
            memory.reserve(SHADOW_MAP_NAME, MemoryCategory::RenderTargets, total_bytes)?;
        let scope = ErrorScope::push(&gpu.device);
        let active = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow active"),
            size: wgpu::Extent3d {
                width: resolution,
                height: resolution,
                depth_or_array_layers: MAX_SHADOW_CASCADES as u32,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SHADOW_DEPTH,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let array_view = active.create_view(&wgpu::TextureViewDescriptor {
            label: Some("sun shadow active array"),
            format: Some(SHADOW_DEPTH),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            base_mip_level: 0,
            mip_level_count: Some(1),
            base_array_layer: 0,
            array_layer_count: Some(MAX_SHADOW_CASCADES as u32),
            ..wgpu::TextureViewDescriptor::default()
        });
        let layer_view = |texture: &wgpu::Texture, layer: u32, label| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                label: Some(label),
                format: Some(SHADOW_DEPTH),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_mip_level: 0,
                mip_level_count: Some(1),
                base_array_layer: layer,
                array_layer_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        };
        let active_layers: [wgpu::TextureView; MAX_SHADOW_CASCADES] =
            array::from_fn(|layer| layer_view(&active, layer as u32, "sun shadow active layer"));
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(ShadowMapError::Create(error.to_string()));
        }
        Ok(Self { _active: active, array_view, active_layers, resolution, reservation })
    }
}

struct FailedShadowResize {
    resolution: u32,
    message: String,
    available: u64,
}

#[derive(Default)]
struct CachedShadowMap {
    targets: Option<ShadowMapTargets>,
    failed: Option<FailedShadowResize>,
}

impl CachedShadowMap {
    fn ensure(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        resolution: u32,
        after: GpuSerial,
    ) -> Result<bool, ShadowMapError> {
        if self.targets.as_ref().is_some_and(|targets| targets.resolution == resolution) {
            self.failed = None;
            return Ok(false);
        }
        let available = memory.available(MemoryCategory::RenderTargets);
        if self
            .failed
            .as_ref()
            .is_some_and(|failed| failed.resolution == resolution && available <= failed.available)
        {
            return Ok(false);
        }
        match ShadowMapTargets::new(gpu, memory, resolution) {
            Ok(created) => {
                if let Some(old) = self.targets.replace(created) {
                    memory.release_after(old.reservation, after);
                }
                self.failed = None;
                Ok(true)
            }
            Err(error) => {
                let Some(current) = self.targets.as_ref().map(|targets| targets.resolution) else {
                    return Err(error);
                };
                let message =
                    format!("shadow map resize to {resolution} failed, keeping {current}: {error}");
                error!(reason = %message, "shadow map resize failed");
                self.failed = Some(FailedShadowResize { resolution, message, available });
                Ok(false)
            }
        }
    }

    fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
        self.failed = None;
    }

    fn targets(&self) -> Option<&ShadowMapTargets> {
        self.targets.as_ref()
    }

    fn resize_error(&self) -> Option<&str> {
        self.failed.as_ref().map(|failed| failed.message.as_str())
    }
}

struct ShadowRecordContext<'a> {
    scene: Option<&'a GpuScene>,
    pipelines: &'a Pipelines,
    cascade_groups: &'a [wgpu::BindGroup; MAX_SHADOW_CASCADES],
    targets: &'a ShadowMapTargets,
    frame: &'a ShadowFrame,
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
    pub(crate) environment: &'t Environment,
    pub(crate) render_size: RenderSize,
    pub(crate) delta_seconds: f32,
    pub(crate) simulation_delta_seconds: f32,
    pub(crate) reset_exposure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ColorSourceKey {
    Pooled(PooledTextureId),
    TaaHistory(usize),
}

#[derive(Clone, Copy)]
struct ColorSource<'a> {
    key: ColorSourceKey,
    view: &'a wgpu::TextureView,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ToneMapGroupKey {
    scene: ColorSourceKey,
    bloom: Option<PooledTextureId>,
    lens_flare: Option<PooledTextureId>,
    auto_exposure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GraphKey {
    render_size: SurfaceSize,
    window_size: SurfaceSize,
    window_format: wgpu::TextureFormat,
    view_mode: ViewMode,
    wireframe: bool,
    shadows_enabled: bool,
    contact_shadows_enabled: bool,
    ao_enabled: bool,
    taa_enabled: bool,
    auto_exposure: bool,
    bloom_mips: usize,
    lens_flare_enabled: bool,
    clouds_enabled: bool,
    direct_output: bool,
}

struct ShadowMaskBindings<'a> {
    frame_uniforms: &'a wgpu::Buffer,
    shadow_uniforms: &'a wgpu::Buffer,
    mask_uniforms: &'a wgpu::Buffer,
    shadow_sampler: &'a wgpu::Sampler,
    depth: &'a PooledView,
    depth_normals: &'a PooledView,
    shadow_array: &'a wgpu::TextureView,
    raw_shadow: &'a PooledView,
    stbn_scalar: &'a wgpu::TextureView,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct HdrTaaGroupKey {
    color: PooledTextureId,
    depth: PooledTextureId,
    velocity: PooledTextureId,
    write_index: usize,
    auto_exposure: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ShadowMaskGroupKey {
    depth: PooledTextureId,
    depth_normals: PooledTextureId,
    raw_shadow: PooledTextureId,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ShadowDenoiseGroupKey {
    taa_write_index: usize,
    depth: PooledTextureId,
    depth_normals: PooledTextureId,
    denoised: PooledTextureId,
}

struct ShadowDenoiseBindings<'a> {
    uniforms: &'a wgpu::Buffer,
    taa_write_index: usize,
    input_shadow: &'a wgpu::TextureView,
    depth: &'a PooledView,
    depth_normals: &'a PooledView,
    denoised: &'a PooledView,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct AoUpsampleGroupKey {
    depth: PooledTextureId,
    depth_normals: PooledTextureId,
    velocity: PooledTextureId,
    ao_write_index: usize,
    linear_depth_write_index: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ShadowGroupKey {
    shadow_mask: Option<PooledTextureId>,
    contact: Option<PooledTextureId>,
    ao: Option<usize>,
    cloud_shadow: bool,
}

struct ShadowGroupBindings<'a> {
    shadow_uniforms: &'a wgpu::Buffer,
    shadow_mask_key: Option<PooledTextureId>,
    shadow_mask_view: &'a wgpu::TextureView,
    contact_id: Option<PooledTextureId>,
    contact_view: &'a wgpu::TextureView,
    ibl: IblOpaqueBindings<'a>,
    aerial_view: &'a wgpu::TextureView,
    atmosphere_uniforms: &'a wgpu::Buffer,
    ao_key: Option<usize>,
    ao_view: &'a wgpu::TextureView,
    cloud_uniforms: &'a wgpu::Buffer,
    cloud_shadow_active: bool,
    cloud_shadow_view: &'a wgpu::TextureView,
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
    shadow_denoise_uniforms: wgpu::Buffer,
    shadow_cascade_uniforms: [wgpu::Buffer; MAX_SHADOW_CASCADES],
    shadow_cascade_groups: [wgpu::BindGroup; MAX_SHADOW_CASCADES],
    atmosphere_uniforms: wgpu::Buffer,
    atmosphere: AtmosphereResources,
    cloud_uniforms: wgpu::Buffer,
    clouds: CloudResources,
    ibl: SkyIblResources,
    ao_uniforms: wgpu::Buffer,
    ao_upsample_uniforms: wgpu::Buffer,
    hdr_taa_uniforms: wgpu::Buffer,
    ao: AoResources,
    stbn: StbnResources,
    exposure: ExposureResources,
    bloom: BloomResources,
    shadow_sampler: wgpu::Sampler,
    sampler: wgpu::Sampler,
    texture_defaults: TextureDefaults,
    pool: TexturePool,
    hdr_taa_groups: HashMap<HdrTaaGroupKey, wgpu::BindGroup>,
    exposure_histogram_groups: HashMap<ColorSourceKey, wgpu::BindGroup>,
    bloom_groups: HashMap<(usize, ColorSourceKey, bool), wgpu::BindGroup>,
    lens_flare_groups: HashMap<(PooledTextureId, Option<usize>), wgpu::BindGroup>,
    tone_map_groups: HashMap<ToneMapGroupKey, wgpu::BindGroup>,
    copy_groups: HashMap<PooledTextureId, wgpu::BindGroup>,
    hiz_builds: HashMap<(PooledTextureId, PooledTextureId), HiZBuild>,
    hiz_read_groups: HashMap<PooledTextureId, wgpu::BindGroup>,
    ao_pack_groups: HashMap<(PooledTextureId, PooledTextureId), wgpu::BindGroup>,
    ao_trace_group: Option<wgpu::BindGroup>,
    ao_upsample_groups: HashMap<AoUpsampleGroupKey, wgpu::BindGroup>,
    contact_shadow_build_groups: HashMap<(PooledTextureId, PooledTextureId), wgpu::BindGroup>,
    shadow_mask_groups: HashMap<ShadowMaskGroupKey, wgpu::BindGroup>,
    shadow_taa_groups:
        HashMap<(PooledTextureId, PooledTextureId, PooledTextureId, usize, usize), wgpu::BindGroup>,
    shadow_denoise_groups: HashMap<ShadowDenoiseGroupKey, wgpu::BindGroup>,
    shadow_groups: HashMap<ShadowGroupKey, wgpu::BindGroup>,
    cached_shadow_map: CachedShadowMap,
    cascade_history: CascadeHistory,
    linear_depth_history: LinearDepthHistory,
    shadow_taa_history: ScalarTaaHistory,
    ao_history: AoHistory,
    taa_history: TaaHistory,
    shadow_frame_index: u32,
    ao_frame_index: u32,
    cloud_frame_index: u32,
    taa_frame_index: u32,
    cloud_wind_offset: Vec3,
    prev_view_projection: Option<Mat4>,
    prev_camera: Option<Camera>,
    prev_sun_dir: Option<Vec3>,
    prev_clouds: Option<Clouds>,
    prev_clouds_active: bool,
    prev_shadows_active: bool,
    prev_exposure_auto: bool,
    prev_contact_active: bool,
    prev_ao_active: bool,
    prev_taa_active: bool,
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
            size: size_of::<ScalarTaaParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_denoise_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("shadow denoise uniforms"),
            size: size_of::<ShadowDenoiseParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_cascade_uniforms: [wgpu::Buffer; MAX_SHADOW_CASCADES] = array::from_fn(|_| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("shadow cascade uniforms"),
                size: size_of::<ShadowCascadeUniform>() as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        });
        let shadow_cascade_groups: [wgpu::BindGroup; MAX_SHADOW_CASCADES] =
            array::from_fn(|index| {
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
        let cloud_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("cloud uniforms"),
            size: size_of::<CloudUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ao_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ao uniforms"),
            size: size_of::<AoUniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let ao_upsample_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ao upsample uniforms"),
            size: size_of::<AoUpsampleParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let hdr_taa_uniforms = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hdr taa uniforms"),
            size: size_of::<TaaParams>() as u64,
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
        let ao = AoResources::new(gpu, &mut memory);
        let exposure = ExposureResources::new(gpu, &layouts.exposure_adapt, &mut memory);
        let bloom = BloomResources::new(gpu, &mut memory);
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
            shadow_denoise_uniforms,
            shadow_cascade_uniforms,
            shadow_cascade_groups,
            atmosphere_uniforms,
            atmosphere: AtmosphereResources::default(),
            cloud_uniforms,
            clouds: CloudResources::default(),
            ibl: SkyIblResources::default(),
            ao_uniforms,
            ao_upsample_uniforms,
            hdr_taa_uniforms,
            ao,
            stbn: StbnResources::default(),
            exposure,
            bloom,
            shadow_sampler,
            sampler,
            texture_defaults,
            pool: TexturePool::default(),
            hdr_taa_groups: HashMap::new(),
            exposure_histogram_groups: HashMap::new(),
            bloom_groups: HashMap::new(),
            lens_flare_groups: HashMap::new(),
            tone_map_groups: HashMap::new(),
            copy_groups: HashMap::new(),
            hiz_builds: HashMap::new(),
            hiz_read_groups: HashMap::new(),
            ao_pack_groups: HashMap::new(),
            ao_trace_group: None,
            ao_upsample_groups: HashMap::new(),
            contact_shadow_build_groups: HashMap::new(),
            shadow_mask_groups: HashMap::new(),
            shadow_taa_groups: HashMap::new(),
            shadow_denoise_groups: HashMap::new(),
            shadow_groups: HashMap::new(),
            cached_shadow_map: CachedShadowMap::default(),
            cascade_history: CascadeHistory::default(),
            linear_depth_history: LinearDepthHistory::new(),
            shadow_taa_history: ScalarTaaHistory::new("shadow taa history"),
            ao_history: AoHistory::new(),
            taa_history: TaaHistory::new(),
            shadow_frame_index: 0,
            ao_frame_index: 0,
            cloud_frame_index: 0,
            taa_frame_index: 0,
            cloud_wind_offset: Vec3::ZERO,
            prev_view_projection: None,
            prev_camera: None,
            prev_sun_dir: None,
            prev_clouds: None,
            prev_clouds_active: false,
            prev_shadows_active: false,
            prev_exposure_auto: false,
            prev_contact_active: false,
            prev_ao_active: false,
            prev_taa_active: false,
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
        self.draw_error
            .as_deref()
            .or(self.shader_error.as_deref())
            .or_else(|| self.cached_shadow_map.resize_error())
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
        let prev_bounds = self.scene.as_ref().and_then(GpuScene::world_aabb);
        let result = update.map(|update| {
            let changes = match update {
                SceneUpdate::Replace(changes) => {
                    if let Some(old) = self.scene.take() {
                        old.release(&mut self.memory, self.submissions.last_submitted());
                    }
                    self.cascade_history.invalidate();
                    self.shadow_taa_history.invalidate();
                    self.ao_history.invalidate();
                    self.taa_history.invalidate();
                    changes
                }
                SceneUpdate::Add(changes) => {
                    self.cascade_history.invalidate();
                    changes
                }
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
        let next_bounds = self.scene.as_ref().and_then(GpuScene::world_aabb);
        if next_bounds != prev_bounds {
            self.cascade_history.invalidate();
        }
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
        self.cascade_history.invalidate();
        self.linear_depth_history.release(&mut self.memory, last_submitted);
        self.shadow_taa_history.release(&mut self.memory, last_submitted);
        self.ao_history.release(&mut self.memory, last_submitted);
        self.taa_history.release(&mut self.memory, last_submitted);
        self.atmosphere.release(&mut self.memory, last_submitted);
        self.clouds.release(&mut self.memory, last_submitted);
        self.ibl.release(&mut self.memory, last_submitted);
        self.ao.release(&mut self.memory, last_submitted);
        self.stbn.release(&mut self.memory, last_submitted);
        self.hdr_taa_groups.clear();
        self.exposure_histogram_groups.clear();
        self.bloom_groups.clear();
        self.tone_map_groups.clear();
        self.lens_flare_groups.clear();
        self.ao_pack_groups.clear();
        self.ao_trace_group = None;
        self.ao_upsample_groups.clear();
        self.shadow_mask_groups.clear();
        self.shadow_taa_groups.clear();
        self.shadow_denoise_groups.clear();
        self.shadow_groups.clear();
        self.prev_view_projection = None;
        self.prev_camera = None;
        self.prev_sun_dir = None;
        self.prev_clouds = None;
        self.prev_clouds_active = false;
        self.prev_shadows_active = false;
        self.prev_ao_active = false;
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
                        | DrawError::TaaHistory(ScalarTaaHistoryError::Memory(memory))
                        | DrawError::ShadowMap(ShadowMapError::Memory(memory))
                        | DrawError::Atmosphere(AtmosphereError::Memory(memory))
                        | DrawError::Ibl(IblError::Memory(memory))
                        | DrawError::Ao(AoError::Memory(memory)) => CaptureError::Memory(memory),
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
        let environment = target.environment;
        let window = SurfaceSize::new(target.texture.width(), target.texture.height())
            .ok_or(GraphError::Unsupported { texture: "window" })?;
        let size = target.render_size.resolve(settings.render_scale, window);
        let requested_view =
            capture.and_then(|request| request.view_mode).unwrap_or(settings.view_mode);
        let view_mode = match (requested_view, &pipelines.wireframe) {
            (ViewMode::Wireframe, None) => ViewMode::Lit,
            (view, _) => view,
        };
        let aspect = size.width.get() as f32 / size.height.get() as f32;
        let (width, height) = (size.width.get(), size.height.get());
        let prepass = view_mode != ViewMode::Wireframe;
        let shadows_active =
            prepass && settings.shadow.enabled && environment.sun.illuminance > 0.0;
        let contact_active = shadows_active && settings.shadow.contact.enabled;
        let ao_active = prepass
            && settings.ao.enabled
            && matches!(view_mode, ViewMode::Lit | ViewMode::AmbientOcclusion);
        let unjittered_vp = target.camera.view_projection(aspect);
        let inv_unjittered_vp = unjittered_vp.inverse();
        let prev_unjittered_vp = self.prev_view_projection.unwrap_or(unjittered_vp);
        let taa_active =
            view_mode == ViewMode::Lit && settings.anti_aliasing == AntiAliasingMode::Taa;
        let jitter_ndc = if taa_active {
            halton_jitter(self.taa_frame_index, width, height)
        } else {
            (0.0, 0.0)
        };
        let view_projection = apply_projection_jitter(unjittered_vp, jitter_ndc);
        let inv_view_projection = view_projection.inverse();
        let sun_dir = environment.sun.to_light();
        let altitude_km = camera_altitude_km(target.camera.position.y);
        let solar_irradiance =
            environment.sun.color * environment.sun.illuminance * SOLAR_EXPOSURE_SCALE;
        let stbn_created = self.stbn.ensure(gpu, &mut self.memory)?;
        if stbn_created {
            self.shadow_mask_groups.clear();
            self.ao_trace_group = None;
            self.hdr_taa_groups.clear();
            self.exposure_histogram_groups.clear();
            self.bloom_groups.clear();
            self.tone_map_groups.clear();
            self.lens_flare_groups.clear();
        }
        let atmosphere_created = self.atmosphere.ensure(
            gpu,
            &mut self.memory,
            &self.layouts,
            &self.atmosphere_uniforms,
        )?;
        let clouds_noise_created = self.clouds.ensure_noise(gpu, &mut self.memory)?;
        let ibl_outcome = if let Some(sky_view) = self.atmosphere.sky_view_view()
            && let Some(transmittance_view) = self.atmosphere.transmittance_view()
            && let Some(cloud_noise) = self.clouds.noise()
        {
            self.ibl.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                &self.layouts,
                &self.atmosphere_uniforms,
                sky_view,
                atmosphere_created || clouds_noise_created,
                &IblCloudBindings {
                    uniforms: &self.cloud_uniforms,
                    shape_view: &cloud_noise.shape_view,
                    weather_view: &cloud_noise.weather_view,
                    transmittance_view,
                    repeat_sampler: &cloud_noise.repeat_sampler,
                },
            )?
        } else {
            IblEnsureOutcome { targets_created: false, equirect_changed: false }
        };
        if atmosphere_created || ibl_outcome.targets_created || clouds_noise_created {
            self.shadow_groups.clear();
            self.lens_flare_groups.clear();
        }
        let equirect = self.ibl.is_equirectangular();
        let clouds_active = view_mode == ViewMode::Lit && !equirect && environment.clouds.is_some();
        let cloud_write_index = (self.cloud_frame_index & 1) as usize;
        let cloud_read_index = cloud_write_index ^ 1;
        let cloud_targets_created = if clouds_active {
            let created = self.clouds.ensure_targets(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                width,
                height,
            )?;
            if created {
                self.shadow_groups.clear();
                self.lens_flare_groups.clear();
            }
            created
        } else {
            false
        };
        if let Some(clouds_cfg) = environment.clouds
            && clouds_active
        {
            let wind_dir = Vec3::new(0.85, 0.0, 0.526_782_7);
            self.cloud_wind_offset +=
                wind_dir * (clouds_cfg.wind_speed * target.simulation_delta_seconds.max(0.0));
            let cloud_reset = should_reset_cloud_history(
                self.clouds.history_needs_reset || cloud_targets_created || target.reset_exposure,
                self.prev_clouds_active,
                self.prev_camera.as_ref(),
                target.camera,
                self.prev_clouds,
                clouds_cfg,
                self.prev_sun_dir,
                sun_dir,
            );
            self.clouds.history_needs_reset = false;
            let prev_vp = if cloud_reset { unjittered_vp } else { prev_unjittered_vp };
            let (trace_size, history_size) = self
                .clouds
                .targets()
                .map_or(([1, 1], [1, 1]), |targets| (targets.trace_size, targets.half_size));
            let shadow_vp = shadow_view_projection(
                target.camera.position,
                sun_dir,
                SHADOW_EXTENT_KM,
                SHADOW_SIZE,
            );
            let cloud_uniforms = CloudUniforms {
                inv_view_projection: inv_unjittered_vp.to_cols_array_2d(),
                prev_view_projection: prev_vp.to_cols_array_2d(),
                shadow_view_projection: shadow_vp.to_cols_array_2d(),
                camera_position: target.camera.position.to_array(),
                camera_altitude_km: altitude_km,
                sun_direction: sun_dir.normalize_or(Vec3::Y).to_array(),
                coverage: clouds_cfg.coverage,
                solar_irradiance: solar_irradiance.max(Vec3::ZERO).to_array(),
                density: clouds_cfg.density,
                wind_offset: self.cloud_wind_offset.to_array(),
                shadow_strength: clouds_cfg.shadow_strength,
                trace_size,
                history_size,
                full_size: [width, height],
                frame_index: self.cloud_frame_index,
                reset_history: u32::from(cloud_reset),
                enabled: 1,
                shadow_extent_km: SHADOW_EXTENT_KM,
                _pad: [0; 2],
            };
            gpu.queue.write_buffer(&self.cloud_uniforms, 0, bytemuck::bytes_of(&cloud_uniforms));
        } else {
            let disabled = CloudUniforms {
                shadow_view_projection: Mat4::IDENTITY.to_cols_array_2d(),
                shadow_extent_km: SHADOW_EXTENT_KM,
                ..CloudUniforms::zeroed()
            };
            gpu.queue.write_buffer(&self.cloud_uniforms, 0, bytemuck::bytes_of(&disabled));
        }
        if (atmosphere_created
            || ibl_outcome.targets_created
            || ibl_outcome.equirect_changed
            || clouds_noise_created
            || clouds_active
            || self.prev_clouds_active)
            && let Some((equirect_view, equirect_sampler)) = self.ibl.equirect_binding()
            && let Some(cloud_noise) = self.clouds.noise()
        {
            let cloud_view = if clouds_active && let Some(cloud_targets) = self.clouds.targets() {
                &cloud_targets.history_views[cloud_write_index]
            } else {
                &cloud_noise.fallback_cloud_view
            };
            self.atmosphere.update_sky_pass(
                &gpu.device,
                &self.layouts.sky_pass,
                &self.atmosphere_uniforms,
                equirect_view,
                equirect_sampler,
                cloud_view,
                &cloud_noise.clamp_sampler,
            );
        }
        let uniforms = frame_uniforms(
            target.camera,
            settings,
            environment,
            view_mode,
            &FrameMatrices {
                view_projection,
                unjittered_view_projection: unjittered_vp,
                prev_unjittered_view_projection: prev_unjittered_vp,
                jitter_offset: jitter_ndc,
            },
            altitude_km,
            equirect,
        );
        gpu.queue.write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));
        let sun_angular_radius = environment.celestial_bodies.lit_angular_radius_radians();
        let atmosphere_uniforms = AtmosphereUniforms::new(
            inv_view_projection,
            target.camera.position,
            sun_dir,
            solar_irradiance,
            environment.celestial_bodies,
            SkyParams {
                mode: if equirect { SKY_MODE_EQUIRECTANGULAR } else { SKY_MODE_PROCEDURAL },
                intensity: environment.hdri_intensity,
                rotation_radians: environment.hdri_rotation_degrees.to_radians(),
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
            self.atmosphere.prepare(sun_dir, solar_irradiance, altitude_km, unjittered_vp)
        };
        let ibl_cadence =
            if capture.is_some() { IblCadence::Immediate } else { IblCadence::TimeSliced };
        let ibl_dirty = self.ibl.prepare(
            sun_dir,
            solar_irradiance,
            environment.hdri_intensity,
            environment.hdri_rotation_degrees,
            clouds_active.then_some(environment.clouds).flatten(),
            self.cloud_wind_offset,
            ibl_cadence,
        );
        let linear_depth_recreated = if shadows_active || ao_active {
            let recreated = self.linear_depth_history.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                width,
                height,
            )?;
            if recreated {
                self.shadow_taa_groups.clear();
                self.ao_upsample_groups.clear();
            }
            recreated
        } else {
            false
        };
        let temporal_frame = self.shadow_frame_index % 64;
        if shadows_active {
            let shadow_map_rebuilt = self.cached_shadow_map.ensure(
                gpu,
                &mut self.memory,
                settings.shadow.csm.resolution,
                self.submissions.last_submitted(),
            )?;
            if shadow_map_rebuilt {
                self.shadow_mask_groups.clear();
                self.cascade_history.invalidate();
            }
            if target.reset_exposure || !self.prev_shadows_active {
                self.cascade_history.invalidate();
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
                self.shadow_denoise_groups.clear();
                self.shadow_groups.clear();
            }
            let sun_changed = self
                .prev_sun_dir
                .is_none_or(|prev| (sun_dir - prev).length_squared() > SUN_DIR_CHANGE_EPSILON_SQ);
            let shadow_taa_reset = shadow_map_rebuilt
                || history_recreated
                || linear_depth_recreated
                || self.shadow_taa_history.take_reset()
                || !self.prev_shadows_active
                || self.prev_contact_active != contact_active
                || sun_changed
                || self.prev_camera.is_none_or(|prev| camera_jumped(&prev, target.camera));
            let mask_params = ShadowMaskParams::new(
                inv_view_projection,
                target.camera.position,
                width,
                height,
                &settings.shadow,
            );
            let taa_params = ScalarTaaParams::new(
                width,
                height,
                shadow_taa_reset,
                !ao_active,
                TemporalBlend {
                    alpha: settings.shadow.temporal.alpha,
                    variance_gamma: settings.shadow.temporal.variance_gamma,
                },
            );
            let denoise_params = ShadowDenoiseParams::new(width, height);
            gpu.queue.write_buffer(&self.shadow_mask_uniforms, 0, bytemuck::bytes_of(&mask_params));
            gpu.queue.write_buffer(&self.shadow_taa_uniforms, 0, bytemuck::bytes_of(&taa_params));
            gpu.queue.write_buffer(
                &self.shadow_denoise_uniforms,
                0,
                bytemuck::bytes_of(&denoise_params),
            );
        }
        let shadow_frame = compute_shadow_frame(
            &ShadowFrameInput {
                camera: target.camera,
                aspect,
                to_sun: environment.sun.to_light(),
                sun_angular_radius: sun_angular_radius * settings.shadow.filter.penumbra_scale,
                enabled: shadows_active,
                contact_enabled: contact_active,
                temporal_frame,
                csm: CascadeSettings {
                    resolution: self
                        .cached_shadow_map
                        .targets()
                        .map_or(settings.shadow.csm.resolution, |targets| targets.resolution),
                    ..settings.shadow.csm
                },
                scene_bounds: self.scene.as_ref().and_then(GpuScene::world_aabb),
            },
            &mut self.cascade_history,
        );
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
            build_bend_dispatches(view_projection, environment.sun.to_light(), width, height)
        });
        if let Some(list) = &bend_dispatches {
            for (index, dispatch) in list.as_slice().iter().enumerate() {
                let contact_params = ContactShadowParams::for_dispatch(
                    list,
                    dispatch,
                    &settings.shadow.contact,
                    width,
                    height,
                    target.camera.fov_y,
                );
                let offset = u64::from(self.contact_shadow_uniform_stride) * index as u64;
                gpu.queue.write_buffer(
                    &self.contact_shadow_uniforms,
                    offset,
                    bytemuck::bytes_of(&contact_params),
                );
            }
        }

        if ao_active {
            let ao_recreated = self.ao.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                &self.layouts,
                size,
            )?;
            let ao_history_recreated = self.ao_history.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                width,
                height,
            )?;
            if ao_recreated {
                self.ao_pack_groups.clear();
                self.ao_trace_group = None;
            }
            if ao_recreated || ao_history_recreated {
                self.ao_upsample_groups.clear();
                self.shadow_groups.clear();
            }
            let ao_reset = should_reset_ao_history(&AoResetState {
                history_recreated: ao_history_recreated || ao_recreated || linear_depth_recreated,
                history_needs_reset: self.ao_history.take_reset(),
                prev_active: self.prev_ao_active,
                prev_camera: self.prev_camera.as_ref(),
                camera: target.camera,
            });
            let ao_params =
                AoUniforms::new(target.camera, width, height, self.ao_frame_index, &settings.ao);
            let ao_upsample_params = AoUpsampleParams::new(width, height, ao_reset, &settings.ao);
            gpu.queue.write_buffer(&self.ao_uniforms, 0, bytemuck::bytes_of(&ao_params));
            gpu.queue.write_buffer(
                &self.ao_upsample_uniforms,
                0,
                bytemuck::bytes_of(&ao_upsample_params),
            );
        }

        if settings.anti_aliasing == AntiAliasingMode::Off {
            if self.taa_history.release(&mut self.memory, self.submissions.last_submitted()) {
                self.hdr_taa_groups.clear();
                self.exposure_histogram_groups.clear();
                self.bloom_groups.clear();
                self.tone_map_groups.clear();
            }
        } else if taa_active {
            let taa_recreated = self.taa_history.ensure(
                gpu,
                &mut self.memory,
                self.submissions.last_submitted(),
                width,
                height,
            )?;
            if taa_recreated {
                self.hdr_taa_groups.clear();
                self.exposure_histogram_groups.clear();
                self.bloom_groups.clear();
                self.tone_map_groups.clear();
            }
            let taa_reset = taa_recreated
                || self.taa_history.take_reset()
                || !self.prev_taa_active
                || target.reset_exposure
                || self.prev_camera.is_none_or(|prev| camera_jumped(&prev, target.camera));
            let taa_params =
                TaaParams::new(inv_unjittered_vp, prev_unjittered_vp, width, height, taa_reset);
            gpu.queue.write_buffer(&self.hdr_taa_uniforms, 0, bytemuck::bytes_of(&taa_params));
        }

        let auto_exposure =
            view_mode == ViewMode::Lit && settings.exposure.mode == ExposureMode::Auto;
        let reset_exposure = target.reset_exposure || (auto_exposure && !self.prev_exposure_auto);
        self.prev_exposure_auto = auto_exposure;
        if auto_exposure {
            let exposure_params = ExposureParams::from_settings(
                width,
                height,
                &settings.exposure,
                target.delta_seconds,
                reset_exposure,
            );
            self.exposure.write_params(&gpu.queue, &exposure_params);
        }

        let bloom_sizes = if view_mode == ViewMode::Lit && settings.bloom.enabled {
            bloom_mip_sizes(width, height, settings.bloom.mip_count)
        } else {
            Vec::new()
        };
        let bloom_active = !bloom_sizes.is_empty();
        let exposed_sun =
            environment.sun.illuminance.max(0.0) * SOLAR_EXPOSURE_SCALE * settings.exposure();
        let flare_sun_color =
            if equirect || exposed_sun <= 0.0 || !environment.celestial_bodies.has_lit_body() {
                Vec3::ZERO
            } else {
                let brightness = exposed_sun / (exposed_sun + 0.5);
                sun_transmittance(altitude_km, sun_dir.y)
                    * environment.sun.color.max(Vec3::ZERO)
                    * brightness
            };
        let lens_flare_params = LensFlareParams::project(
            view_projection,
            sun_dir,
            flare_sun_color,
            width,
            height,
            settings.lens_flare.intensity,
        );
        let lens_flare_active = view_mode == ViewMode::Lit
            && settings.lens_flare.enabled
            && lens_flare_params.sun_visibility > 0.0
            && settings.lens_flare.intensity > 0.0;
        for (mip, _) in bloom_sizes.iter().enumerate() {
            let source_size = if mip == 0 { [width, height] } else { bloom_sizes[mip - 1] };
            let params = BloomParams::downsample(source_size, &settings.bloom, mip == 0);
            self.bloom.write_bloom_pass(&gpu.queue, mip, &params);
        }
        if lens_flare_active {
            self.bloom.write_lens_flare_params(&gpu.queue, &lens_flare_params);
        }
        for step in 0..bloom_sizes.len().saturating_sub(1) {
            let src_mip = bloom_sizes.len() - 1 - step;
            let slot = bloom_sizes.len() + step;
            let params = BloomParams::upsample(bloom_sizes[src_mip], &settings.bloom);
            self.bloom.write_bloom_pass(&gpu.queue, slot, &params);
        }
        self.bloom.write_tone_map_params(
            &gpu.queue,
            &ToneMapParams {
                bloom_intensity: if bloom_active { settings.bloom.intensity.max(0.0) } else { 0.0 },
                lens_flare_intensity: if lens_flare_active { 1.0 } else { 0.0 },
                taa_sharpness: if taa_active {
                    settings.taa.sharpness.clamp(0.0, 1.0)
                } else {
                    0.0
                },
                _pad: 0.0,
            },
        );

        let hdr_taa_group = OnceCell::new();
        let exposure_histogram_group = OnceCell::new();
        let bloom_pass_groups: [OnceCell<wgpu::BindGroup>; MAX_BLOOM_PASSES] =
            array::from_fn(|_| OnceCell::new());
        let lens_flare_group = OnceCell::new();
        let tone_map_group = OnceCell::new();
        let copy_group = OnceCell::new();
        let hiz_build: OnceCell<HiZBuild> = OnceCell::new();
        let hiz_read_group = OnceCell::new();
        let ao_pack_group = OnceCell::new();
        let ao_trace_group = OnceCell::new();
        let ao_upsample_group = OnceCell::new();
        let contact_shadow_build_group = OnceCell::new();
        let shadow_mask_group = OnceCell::new();
        let shadow_taa_group = OnceCell::new();
        let shadow_denoise_group = OnceCell::new();
        let shadow_group = OnceCell::new();
        let cloud_shadow_group = OnceCell::new();
        let cloud_trace_group = OnceCell::new();
        let cloud_reproject_group = OnceCell::new();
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
        let scene_format = if view_mode == ViewMode::Luminance { BRIGHTNESS } else { SCENE_COLOR };
        let scene_color = graph.texture("scene color", desc(scene_format, width, height));
        let depth = graph.texture("depth", desc(DEPTH, width, height));
        let depth_normals =
            prepass.then(|| graph.texture("depth normals", desc(DEPTH_NORMALS, width, height)));
        let velocity = prepass.then(|| graph.texture("velocity", desc(VELOCITY, width, height)));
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
        let denoised_shadow_mask = shadows_active
            .then(|| graph.texture("shadow denoised", desc(SHADOW_MASK, width, height)));
        let bloom_mips: Vec<_> = bloom_sizes
            .iter()
            .enumerate()
            .map(|(mip, &[mip_w, mip_h])| {
                graph.texture(bloom_mip_name(mip), desc(BLOOM_FORMAT, mip_w, mip_h))
            })
            .collect();
        let lens_flare = lens_flare_active.then(|| {
            graph.texture("lens flare", desc(BLOOM_FORMAT, (width / 4).max(1), (height / 4).max(1)))
        });
        let direct_output =
            use_direct_output(size, window, capture.map(|request| request.target.texture_name()));
        let display =
            (!direct_output).then(|| graph.texture(DISPLAY_TEXTURE, desc(DISPLAY, width, height)));
        let output = graph.output(
            "window",
            desc(target.texture.format(), window.width.get(), window.height.get()),
        );
        let tone_map_format = if direct_output { target.texture.format() } else { DISPLAY };
        let tone_map_pipeline =
            pipelines.tone_map_for(tone_map_format).ok_or(GraphError::WrongUse {
                pass: "ToneMappingPass",
                texture: if direct_output { "window" } else { DISPLAY_TEXTURE },
            })?;
        let copy = (!direct_output)
            .then(|| {
                pipelines
                    .copy_for(target.texture.format())
                    .ok_or(GraphError::WrongUse { pass: "OutputPass", texture: "window" })
            })
            .transpose()?;

        let scene = self.scene.as_ref();
        let frame_group = &self.frame_group;
        let sky_pass_group = self.atmosphere.sky_pass_group();
        let ao_targets = ao_active.then(|| self.ao.targets()).flatten();
        let scene_pipelines = match (view_mode, &pipelines.wireframe) {
            (ViewMode::Luminance, _) => pipelines.luminance.as_draw(),
            (ViewMode::Wireframe, Some(wireframe)) => DrawPipelines::uniform(wireframe),
            _ => pipelines.lit.as_draw(),
        };
        let depth_pipelines = pipelines.depth.as_draw();
        let multi_draw_count = gpu.capabilities.multi_draw_indirect_count;
        let opaque_depth_load = if prepass { DepthLoad::Load } else { DepthLoad::Clear(0.0) };
        let hdr_taa_cell = &hdr_taa_group;
        let exposure_histogram_cell = &exposure_histogram_group;
        let exposure_adapt_group = self.exposure.adapt_group();
        let bloom_pass_cells = &bloom_pass_groups;
        let lens_flare_cell = &lens_flare_group;
        let tone_map_cell = &tone_map_group;
        let copy_cell = &copy_group;
        let hiz_build_cell = &hiz_build;
        let hiz_read_cell = &hiz_read_group;
        let ao_pack_cell = &ao_pack_group;
        let ao_trace_cell = &ao_trace_group;
        let ao_upsample_cell = &ao_upsample_group;
        let contact_shadow_build_cell = &contact_shadow_build_group;
        let shadow_mask_cell = &shadow_mask_group;
        let shadow_taa_cell = &shadow_taa_group;
        let shadow_denoise_cell = &shadow_denoise_group;
        let shadow_cell = &shadow_group;
        let cloud_shadow_cell = &cloud_shadow_group;
        let cloud_trace_cell = &cloud_trace_group;
        let cloud_reproject_cell = &cloud_reproject_group;
        let cloud_sizes = clouds_active
            .then(|| self.clouds.targets().map(|targets| (targets.trace_size, targets.half_size)))
            .flatten();
        let viewport = letterbox(size, window);
        let mut opaque_reads: Vec<_> = contact_shadows.into_iter().collect();
        if let Some(denoised) = denoised_shadow_mask {
            opaque_reads.push(denoised);
        }
        let opaque_colors =
            [ColorTarget { texture: scene_color, load: ColorLoad::Clear(wgpu::Color::BLACK) }];
        graph.group(VIEWER_LOOP, |graph| {
            if let Some(hiz) = hiz
                && let Some(depth_normals) = depth_normals
                && let Some(velocity) = velocity
            {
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
                        color: &[
                            ColorTarget {
                                texture: depth_normals,
                                load: ColorLoad::Clear(DEPTH_NORMALS_CLEAR),
                            },
                            ColorTarget {
                                texture: velocity,
                                load: ColorLoad::Clear(wgpu::Color::TRANSPARENT),
                            },
                        ],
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
                        if let Some(build) = hiz_build_cell.get() {
                            build.encode(pass, pipelines);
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
                        color: &[
                            ColorTarget { texture: depth_normals, load: ColorLoad::Load },
                            ColorTarget { texture: velocity, load: ColorLoad::Load },
                        ],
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
            if let Some(targets) = ao_targets {
                let (ao_w, ao_h) = targets.target_size();
                let mut ao_pack_reads = vec![depth];
                ao_pack_reads.extend(depth_normals);
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("AoPackDepthNormal", global_illumination),
                        reads: &ao_pack_reads,
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(pack_group) = ao_pack_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.ao_pack_mip0);
                        pass.set_bind_group(0, pack_group, &[]);
                        pass.dispatch_workgroups(
                            ao_w.div_ceil(AO_WORKGROUP_SIZE),
                            ao_h.div_ceil(AO_WORKGROUP_SIZE),
                            1,
                        );
                        pass.set_pipeline(&pipelines.ao_pack_downsample);
                        for (group, mip_w, mip_h) in targets.downsample_groups() {
                            pass.set_bind_group(0, group, &[]);
                            pass.dispatch_workgroups(
                                mip_w.div_ceil(AO_WORKGROUP_SIZE),
                                mip_h.div_ceil(AO_WORKGROUP_SIZE),
                                1,
                            );
                        }
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("AoTrace", global_illumination),
                        reads: &[],
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(trace_group) = ao_trace_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.ao_trace);
                        pass.set_bind_group(0, trace_group, &[]);
                        pass.dispatch_workgroups(
                            ao_w.div_ceil(AO_WORKGROUP_SIZE),
                            ao_h.div_ceil(AO_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
                let mut ao_upsample_reads = vec![depth];
                ao_upsample_reads.extend(depth_normals);
                ao_upsample_reads.extend(velocity);
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("AoUpsample", global_illumination),
                        reads: &ao_upsample_reads,
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(upsample_group) = ao_upsample_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.ao_upsample);
                        pass.set_bind_group(0, upsample_group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(AO_WORKGROUP_SIZE),
                            height.div_ceil(AO_WORKGROUP_SIZE),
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
                mask_reads.extend(depth_normals);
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
                            width.div_ceil(TAA_WORKGROUP_SIZE),
                            height.div_ceil(TAA_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
                let mut shadow_taa_reads = vec![raw_shadow_mask, depth];
                shadow_taa_reads.extend(velocity);
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("ShadowTaa", shadows_and_depth),
                        reads: &shadow_taa_reads,
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(group) = shadow_taa_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.scalar_taa);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(TAA_WORKGROUP_SIZE),
                            height.div_ceil(TAA_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
                if let Some(denoised_shadow_mask) = denoised_shadow_mask {
                    let mut denoise_reads = vec![depth];
                    denoise_reads.extend(depth_normals);
                    graph.compute(
                        ComputePassDesc {
                            marker: profiler::marker!("ShadowDenoise", shadows_and_depth),
                            reads: &denoise_reads,
                            writes: &[denoised_shadow_mask],
                        },
                        move |pass, _| {
                            let Some(group) = shadow_denoise_cell.get() else {
                                return;
                            };
                            pass.set_pipeline(&pipelines.shadow_denoise);
                            pass.set_bind_group(0, group, &[]);
                            pass.dispatch_workgroups(
                                width.div_ceil(TAA_WORKGROUP_SIZE),
                                height.div_ceil(TAA_WORKGROUP_SIZE),
                                1,
                            );
                        },
                    );
                }
            }
            if clouds_active {
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("CloudShadow", shadows_and_depth),
                        reads: &[],
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(group) = cloud_shadow_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.cloud_shadow);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(
                            SHADOW_SIZE.div_ceil(CLOUD_WORKGROUP_SIZE),
                            SHADOW_SIZE.div_ceil(CLOUD_WORKGROUP_SIZE),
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
                            scene.draw(pass, scene_pipelines);
                        }
                    }
                },
            );
            if view_mode == ViewMode::Lit {
                if let Some((trace_size, half_size)) = cloud_sizes {
                    graph.compute(
                        ComputePassDesc {
                            marker: profiler::marker!("CloudTrace", other),
                            reads: &[depth],
                            writes: &[],
                        },
                        move |pass, _| {
                            let Some(group) = cloud_trace_cell.get() else {
                                return;
                            };
                            pass.set_pipeline(&pipelines.cloud_trace);
                            pass.set_bind_group(0, group, &[]);
                            pass.dispatch_workgroups(
                                trace_size[0].div_ceil(CLOUD_WORKGROUP_SIZE),
                                trace_size[1].div_ceil(CLOUD_WORKGROUP_SIZE),
                                1,
                            );
                        },
                    );
                    graph.compute(
                        ComputePassDesc {
                            marker: profiler::marker!("CloudReproject", other),
                            reads: &[],
                            writes: &[],
                        },
                        move |pass, _| {
                            let Some(group) = cloud_reproject_cell.get() else {
                                return;
                            };
                            pass.set_pipeline(&pipelines.cloud_reproject);
                            pass.set_bind_group(0, group, &[]);
                            pass.dispatch_workgroups(
                                half_size[0].div_ceil(CLOUD_WORKGROUP_SIZE),
                                half_size[1].div_ceil(CLOUD_WORKGROUP_SIZE),
                                1,
                            );
                        },
                    );
                }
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
            if taa_active && let Some(velocity) = velocity {
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("TaaPass", post_processing),
                        reads: &[scene_color, depth, velocity],
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(group) = hdr_taa_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.hdr_taa);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(
                            width.div_ceil(TAA_WORKGROUP_SIZE),
                            height.div_ceil(TAA_WORKGROUP_SIZE),
                            1,
                        );
                    },
                );
            }
            if auto_exposure {
                let groups_x = width.div_ceil(HISTOGRAM_WORKGROUP_SIZE);
                let groups_y = height.div_ceil(HISTOGRAM_WORKGROUP_SIZE);
                let histogram_reads: &[TextureId] = if taa_active { &[] } else { &[scene_color] };
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("ExposureHistogram", post_processing),
                        reads: histogram_reads,
                        writes: &[],
                    },
                    move |pass, _| {
                        let Some(group) = exposure_histogram_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.exposure_histogram);
                        pass.set_bind_group(0, group, &[]);
                        pass.dispatch_workgroups(groups_x, groups_y, 1);
                    },
                );
                graph.compute(
                    ComputePassDesc {
                        marker: profiler::marker!("ExposureAdapt", post_processing),
                        reads: &[],
                        writes: &[],
                    },
                    move |pass, _| {
                        pass.set_pipeline(&pipelines.exposure_adapt);
                        pass.set_bind_group(0, exposure_adapt_group, &[]);
                        pass.dispatch_workgroups(1, 1, 1);
                    },
                );
            }
            for (mip, &target_mip) in bloom_mips.iter().enumerate() {
                let bloom_reads: Vec<_> = if mip == 0 {
                    if taa_active { Vec::new() } else { vec![scene_color] }
                } else {
                    vec![bloom_mips[mip - 1]]
                };
                let cell = &bloom_pass_cells[mip];
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("BloomDownsample", post_processing),
                        color: &[ColorTarget {
                            texture: target_mip,
                            load: ColorLoad::Clear(wgpu::Color::BLACK),
                        }],
                        depth: None,
                        reads: &bloom_reads,
                    },
                    move |pass, _| {
                        let Some(group) = cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.bloom_downsample);
                        pass.set_bind_group(0, group);
                        pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                    },
                );
            }
            if let Some(lens_flare_target) = lens_flare {
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("LensFlarePass", post_processing),
                        color: &[ColorTarget {
                            texture: lens_flare_target,
                            load: ColorLoad::Clear(wgpu::Color::BLACK),
                        }],
                        depth: None,
                        reads: &[depth],
                    },
                    move |pass, _| {
                        let Some(group) = lens_flare_cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.lens_flare);
                        pass.set_bind_group(0, group);
                        pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                    },
                );
            }
            for step in 0..bloom_mips.len().saturating_sub(1) {
                let dst_mip = bloom_mips.len() - 2 - step;
                let src_mip = dst_mip + 1;
                let slot = bloom_mips.len() + step;
                let cell = &bloom_pass_cells[slot];
                graph.render(
                    RenderPassDesc {
                        marker: profiler::marker!("BloomUpsample", post_processing),
                        color: &[ColorTarget {
                            texture: bloom_mips[dst_mip],
                            load: ColorLoad::Load,
                        }],
                        depth: None,
                        reads: &[bloom_mips[src_mip]],
                    },
                    move |pass, _| {
                        let Some(group) = cell.get() else {
                            return;
                        };
                        pass.set_pipeline(&pipelines.bloom_upsample);
                        pass.set_bind_group(0, group);
                        pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                    },
                );
            }
            let mut tone_map_reads = if taa_active { Vec::new() } else { vec![scene_color] };
            if let Some(&mip0) = bloom_mips.first() {
                tone_map_reads.push(mip0);
            }
            if let Some(flare) = lens_flare {
                tone_map_reads.push(flare);
            }
            graph.render(
                RenderPassDesc {
                    marker: profiler::marker!("ToneMappingPass", post_processing),
                    color: &[ColorTarget {
                        texture: display.unwrap_or(output),
                        load: ColorLoad::Clear(wgpu::Color::BLACK),
                    }],
                    depth: None,
                    reads: &tone_map_reads,
                },
                move |pass, _| {
                    let Some(group) = tone_map_cell.get() else {
                        return;
                    };
                    pass.set_pipeline(tone_map_pipeline);
                    pass.set_bind_group(0, frame_group);
                    pass.set_bind_group(1, group);
                    pass.draw(0..FULLSCREEN_VERTICES, 0..1);
                },
            );
            if let (Some(display), Some(copy)) = (display, copy) {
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
            }
        });

        let plan = graph.plan()?;
        let acquired = self.pool.acquire(gpu, &mut self.memory, &self.submissions, plan.slots());
        for id in self.pool.drain_freed() {
            self.hdr_taa_groups
                .retain(|key, _| key.color != id && key.depth != id && key.velocity != id);
            self.exposure_histogram_groups.remove(&ColorSourceKey::Pooled(id));
            self.bloom_groups.retain(|&(_, tex_key, _), _| tex_key != ColorSourceKey::Pooled(id));
            self.lens_flare_groups.retain(|&(tex_id, _), _| tex_id != id);
            self.tone_map_groups.retain(|key, _| {
                key.scene != ColorSourceKey::Pooled(id)
                    && key.bloom != Some(id)
                    && key.lens_flare != Some(id)
            });
            self.copy_groups.remove(&id);
            self.hiz_builds.retain(|&(depth_id, hiz_id), _| depth_id != id && hiz_id != id);
            self.hiz_read_groups.remove(&id);
            self.ao_pack_groups
                .retain(|&(depth_id, normal_id), _| depth_id != id && normal_id != id);
            self.ao_upsample_groups
                .retain(|key, _| key.depth != id && key.depth_normals != id && key.velocity != id);
            self.contact_shadow_build_groups
                .retain(|&(depth_id, contact_id), _| depth_id != id && contact_id != id);
            self.shadow_mask_groups.retain(|key, _| {
                key.depth != id && key.depth_normals != id && key.raw_shadow != id
            });
            self.shadow_taa_groups.retain(|&(raw_id, depth_id, velocity_id, _, _), _| {
                raw_id != id && depth_id != id && velocity_id != id
            });
            self.shadow_denoise_groups
                .retain(|key, _| key.depth != id && key.depth_normals != id && key.denoised != id);
            self.shadow_groups
                .retain(|key, _| key.shadow_mask != Some(id) && key.contact != Some(id));
        }
        let views = acquired?;
        let depth_pooled = plan.slot(depth).and_then(|slot| views.get(slot));
        let depth_normals_pooled =
            depth_normals.and_then(|texture| plan.slot(texture)).and_then(|slot| views.get(slot));
        let velocity_pooled =
            velocity.and_then(|texture| plan.slot(texture)).and_then(|slot| views.get(slot));
        let linear_depth_views = self.linear_depth_history.views();
        let linear_depth_write_index = self.linear_depth_history.write_index();
        let mut ao_key = None;
        let mut ao_view = self.ao.fallback_view();
        if let Some(depth_pooled) = depth_pooled
            && let Some(depth_normals_pooled) = depth_normals_pooled
            && let Some(targets) = ao_targets
        {
            let pack_group = self
                .ao_pack_groups
                .entry((depth_pooled.id, depth_normals_pooled.id))
                .or_insert_with(|| {
                    targets.create_pack_group(
                        &gpu.device,
                        &self.layouts,
                        &self.ao_uniforms,
                        &depth_pooled.view,
                        &depth_normals_pooled.view,
                    )
                })
                .clone();
            ao_pack_group.get_or_init(|| pack_group);

            if let Some(stbn_vec2) = self.stbn.vec2_view() {
                let trace_group = self
                    .ao_trace_group
                    .get_or_insert_with(|| {
                        targets.create_trace_group(
                            &gpu.device,
                            &self.layouts,
                            &self.ao_uniforms,
                            stbn_vec2,
                        )
                    })
                    .clone();
                ao_trace_group.get_or_init(|| trace_group);
            }

            if let Some(velocity_pooled) = velocity_pooled
                && let Some((prev_history, curr_history)) = self.ao_history.views()
                && let Some((prev_depth, curr_depth)) = linear_depth_views
            {
                let write_index = self.ao_history.write_index();
                let upsample_views = AoUpsampleViews {
                    depth: &depth_pooled.view,
                    depth_normals: &depth_normals_pooled.view,
                    velocity: &velocity_pooled.view,
                    prev_depth,
                    trace: targets.trace_view(),
                    prev_history,
                    linear_sampler: &self.sampler,
                    curr_history,
                    curr_depth,
                };
                let upsample_group = self
                    .ao_upsample_groups
                    .entry(AoUpsampleGroupKey {
                        depth: depth_pooled.id,
                        depth_normals: depth_normals_pooled.id,
                        velocity: velocity_pooled.id,
                        ao_write_index: write_index,
                        linear_depth_write_index,
                    })
                    .or_insert_with(|| {
                        upsample_views.create_bind_group(
                            &gpu.device,
                            &self.layouts.ao_upsample,
                            &self.ao_upsample_uniforms,
                        )
                    })
                    .clone();
                ao_upsample_group.get_or_init(|| upsample_group);
                ao_key = Some(write_index);
                ao_view = curr_history;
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
        let shadow_contact_id = contact_pooled.map(|view| view.id);
        let shadow_contact_view =
            contact_pooled.map_or(self.texture_defaults.white_view(), |view| &view.view);
        if shadows_active
            && let Some(shadow_targets) = self.cached_shadow_map.targets()
            && let Some(raw_shadow_pooled) = raw_shadow_mask
                .and_then(|texture| plan.slot(texture))
                .and_then(|slot| views.get(slot))
            && let Some(denoised_shadow_pooled) = denoised_shadow_mask
                .and_then(|texture| plan.slot(texture))
                .and_then(|slot| views.get(slot))
            && let Some(depth_pooled) = depth_pooled
            && let Some(depth_normals_pooled) = depth_normals_pooled
            && let Some(velocity_pooled) = velocity_pooled
            && let Some(stbn_scalar) = self.stbn.scalar_view()
            && let Some((prev_value, curr_value)) = self.shadow_taa_history.views()
            && let Some((prev_depth, curr_depth)) = linear_depth_views
        {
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
                    depth_normals: depth_normals_pooled,
                    shadow_array: &shadow_targets.array_view,
                    raw_shadow: raw_shadow_pooled,
                    stbn_scalar,
                },
            );
            shadow_mask_group.get_or_init(|| mask_group);

            let write_index = self.shadow_taa_history.write_index();
            let taa_views = ScalarTaaViews {
                current: &raw_shadow_pooled.view,
                depth: &depth_pooled.view,
                velocity: &velocity_pooled.view,
                prev_value,
                prev_depth,
                linear_sampler: &self.sampler,
                curr_value,
                curr_depth,
            };
            let taa_group = self
                .shadow_taa_groups
                .entry((
                    raw_shadow_pooled.id,
                    depth_pooled.id,
                    velocity_pooled.id,
                    write_index,
                    linear_depth_write_index,
                ))
                .or_insert_with(|| {
                    taa_views.create_bind_group(
                        &gpu.device,
                        "shadow taa",
                        &self.layouts.scalar_taa,
                        &self.shadow_taa_uniforms,
                    )
                })
                .clone();
            shadow_taa_group.get_or_init(|| taa_group);

            let denoise_group = cached_shadow_denoise_group(
                &mut self.shadow_denoise_groups,
                &gpu.device,
                &self.layouts.shadow_denoise,
                ShadowDenoiseBindings {
                    uniforms: &self.shadow_denoise_uniforms,
                    taa_write_index: write_index,
                    input_shadow: curr_value,
                    depth: depth_pooled,
                    depth_normals: depth_normals_pooled,
                    denoised: denoised_shadow_pooled,
                },
            );
            shadow_denoise_group.get_or_init(|| denoise_group);

            shadow_mask_key = Some(denoised_shadow_pooled.id);
            shadow_mask_view = &denoised_shadow_pooled.view;
        }
        if let Some(ibl) = self.ibl.opaque_bindings()
            && let Some(aerial_view) = self.atmosphere.aerial_view()
            && let Some(cloud_noise) = self.clouds.noise()
        {
            let cloud_shadow_view =
                if clouds_active && let Some(cloud_targets) = self.clouds.targets() {
                    &cloud_targets.shadow_view
                } else {
                    &cloud_noise.fallback_shadow_view
                };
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
                    ao_key,
                    ao_view,
                    cloud_uniforms: &self.cloud_uniforms,
                    cloud_shadow_active: clouds_active,
                    cloud_shadow_view,
                },
            );
            shadow_group.get_or_init(|| group);
        }
        if clouds_active
            && let Some(cloud_noise) = self.clouds.noise()
            && let Some(cloud_targets) = self.clouds.targets()
            && let Some(transmittance_view) = self.atmosphere.transmittance_view()
            && let Some(sky_view) = self.atmosphere.sky_view_view()
            && let Some(stbn_scalar) = self.stbn.scalar_view()
            && let Some(depth_pooled) = plan.slot(depth).and_then(|slot| views.get(slot))
        {
            let shadow_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("cloud shadow"),
                layout: &self.layouts.cloud_shadow,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.cloud_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&cloud_noise.shape_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&cloud_noise.detail_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&cloud_noise.weather_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::Sampler(&cloud_noise.repeat_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&cloud_targets.shadow_view),
                    },
                ],
            });
            cloud_shadow_group.get_or_init(|| shadow_bg);

            let trace_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("cloud trace"),
                layout: &self.layouts.cloud_trace,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.cloud_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&cloud_noise.shape_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&cloud_noise.detail_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&cloud_noise.weather_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(transmittance_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(sky_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: self.atmosphere_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&depth_pooled.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::TextureView(stbn_scalar),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: wgpu::BindingResource::Sampler(&cloud_noise.repeat_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 10,
                        resource: wgpu::BindingResource::Sampler(&cloud_noise.clamp_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 11,
                        resource: wgpu::BindingResource::TextureView(&cloud_targets.trace_view),
                    },
                ],
            });
            cloud_trace_group.get_or_init(|| trace_bg);

            let reproject_bg = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("cloud reproject"),
                layout: &self.layouts.cloud_reproject,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.cloud_uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&cloud_targets.trace_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(
                            &cloud_targets.history_views[cloud_read_index],
                        ),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(&cloud_noise.clamp_sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(
                            &cloud_targets.history_views[cloud_write_index],
                        ),
                    },
                ],
            });
            cloud_reproject_group.get_or_init(|| reproject_bg);
        }
        if let Some(hiz) = hiz
            && let Some(depth_pooled) = plan.slot(depth).and_then(|slot| views.get(slot))
            && let Some(hiz_pooled) = plan.slot(hiz).and_then(|slot| views.get(slot))
        {
            let build = self
                .hiz_builds
                .entry((depth_pooled.id, hiz_pooled.id))
                .or_insert_with(|| {
                    HiZBuild::new(
                        &gpu.device,
                        &self.layouts,
                        &depth_pooled.view,
                        &hiz_pooled.texture,
                    )
                })
                .clone();
            hiz_build.get_or_init(|| build);
            let read_group = cached_hiz_read_group(
                &mut self.hiz_read_groups,
                &gpu.device,
                &self.layouts.cull_hiz,
                hiz_pooled,
            );
            hiz_read_group.get_or_init(|| read_group);
        }
        if prepass && let Some(scene) = self.scene.as_ref() {
            scene.prepare_cull(gpu, encoder, target.camera, aspect, width, height, hiz_mips);
        }
        let scene_color_pooled = plan.slot(scene_color).and_then(|slot| views.get(slot));
        let post_color_source = if taa_active
            && let Some(scene_pooled) = scene_color_pooled
            && let Some(depth_pooled) = depth_pooled
            && let Some(velocity_pooled) = velocity_pooled
            && let Some((prev_history, curr_history)) = self.taa_history.views()
        {
            let write_index = self.taa_history.write_index();
            let taa_views = TaaViews {
                current_color: &scene_pooled.view,
                depth: &depth_pooled.view,
                velocity: &velocity_pooled.view,
                prev_history,
                linear_sampler: &self.sampler,
                curr_history,
                exposure_state: self.exposure.state_buffer(auto_exposure),
            };
            let group = self
                .hdr_taa_groups
                .entry(HdrTaaGroupKey {
                    color: scene_pooled.id,
                    depth: depth_pooled.id,
                    velocity: velocity_pooled.id,
                    write_index,
                    auto_exposure,
                })
                .or_insert_with(|| {
                    taa_views.create_bind_group(
                        &gpu.device,
                        &self.layouts.hdr_taa,
                        &self.hdr_taa_uniforms,
                    )
                })
                .clone();
            hdr_taa_group.get_or_init(|| group);
            Some(ColorSource { key: ColorSourceKey::TaaHistory(write_index), view: curr_history })
        } else {
            scene_color_pooled.map(|pooled| ColorSource {
                key: ColorSourceKey::Pooled(pooled.id),
                view: &pooled.view,
            })
        };
        if auto_exposure && let Some(color_source) = post_color_source {
            let group = cached_exposure_histogram_group(
                &mut self.exposure_histogram_groups,
                &gpu.device,
                &self.layouts.exposure_histogram,
                &self.exposure,
                color_source,
            );
            exposure_histogram_group.get_or_init(|| group);
        }
        let exposure_state_buffer = self.exposure.state_buffer(auto_exposure);
        for mip in 0..bloom_mips.len() {
            let source = if mip == 0 {
                post_color_source
            } else {
                plan.slot(bloom_mips[mip - 1]).and_then(|slot| views.get(slot)).map(|pooled| {
                    ColorSource { key: ColorSourceKey::Pooled(pooled.id), view: &pooled.view }
                })
            };
            if let Some(source) = source {
                let group = cached_bloom_group(
                    &mut self.bloom_groups,
                    &gpu.device,
                    &self.layouts.bloom,
                    &self.bloom,
                    exposure_state_buffer,
                    auto_exposure,
                    mip,
                    source,
                );
                bloom_pass_groups[mip].get_or_init(|| group);
            }
        }
        for step in 0..bloom_mips.len().saturating_sub(1) {
            let src_mip = bloom_mips.len() - 1 - step;
            let slot = bloom_mips.len() + step;
            if let Some(pooled) = plan.slot(bloom_mips[src_mip]).and_then(|slot| views.get(slot)) {
                let group = cached_bloom_group(
                    &mut self.bloom_groups,
                    &gpu.device,
                    &self.layouts.bloom,
                    &self.bloom,
                    exposure_state_buffer,
                    auto_exposure,
                    slot,
                    ColorSource { key: ColorSourceKey::Pooled(pooled.id), view: &pooled.view },
                );
                bloom_pass_groups[slot].get_or_init(|| group);
            }
        }
        if lens_flare_active
            && let Some(pooled) = depth_pooled
            && let Some(cloud_noise) = self.clouds.noise()
        {
            let (cloud_key, cloud_view) =
                if clouds_active && let Some(cloud_targets) = self.clouds.targets() {
                    (Some(cloud_write_index), &cloud_targets.history_views[cloud_write_index])
                } else {
                    (None, &cloud_noise.fallback_cloud_view)
                };
            let group = cached_lens_flare_group(
                &mut self.lens_flare_groups,
                &gpu.device,
                &self.layouts.lens_flare,
                &self.bloom,
                pooled,
                cloud_key,
                cloud_view,
                &cloud_noise.clamp_sampler,
            );
            lens_flare_group.get_or_init(|| group);
        }
        if let Some(color_source) = post_color_source
            && let Some(stbn_scalar) = self.stbn.scalar_view()
        {
            let bloom_pooled =
                bloom_mips.first().and_then(|&mip| plan.slot(mip)).and_then(|slot| views.get(slot));
            let flare_pooled =
                lens_flare.and_then(|tex| plan.slot(tex)).and_then(|slot| views.get(slot));
            let group = cached_tone_map_group(
                &mut self.tone_map_groups,
                &gpu.device,
                &self.layouts.tone_map,
                &self.bloom,
                exposure_state_buffer,
                auto_exposure,
                color_source,
                bloom_pooled,
                flare_pooled,
                stbn_scalar,
            );
            tone_map_group.get_or_init(|| group);
        }
        if let Some(display) = display
            && let Some(pooled) = plan.slot(display).and_then(|slot| views.get(slot))
        {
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
            view_mode,
            wireframe: pipelines.wireframe.is_some(),
            shadows_enabled: shadows_active,
            contact_shadows_enabled: contact_active,
            ao_enabled: ao_targets.is_some(),
            taa_enabled: taa_active,
            auto_exposure,
            bloom_mips: bloom_mips.len(),
            lens_flare_enabled: lens_flare_active,
            clouds_enabled: clouds_active,
            direct_output,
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
        if clouds_active && self.clouds.noise_dirty {
            record_cloud_noise_passes(
                &gpu.device,
                encoder,
                queries.as_deref_mut(),
                &self.layouts,
                pipelines,
                &self.clouds,
            );
            self.clouds.noise_dirty = false;
        }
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
                    multi_draw_count,
                },
            );
        }
        graph.record(&plan, &gpu.device, encoder, &views, output_view, queries, capture_copy);
        if prepass && let Some(scene) = self.scene.as_mut() {
            scene.swap_visibility();
            scene.reset_previous_transforms();
        }
        self.prev_view_projection = Some(unjittered_vp);
        self.taa_frame_index = self.taa_frame_index.wrapping_add(1);
        self.prev_camera = Some(*target.camera);
        self.prev_sun_dir = Some(sun_dir);
        self.prev_clouds = environment.clouds;
        self.prev_clouds_active = clouds_active;
        self.prev_shadows_active = shadows_active;
        self.prev_contact_active = contact_active;
        self.prev_ao_active = ao_active;
        self.prev_taa_active = taa_active;
        if taa_active {
            self.taa_history.advance();
        }
        if clouds_active {
            self.cloud_frame_index = self.cloud_frame_index.wrapping_add(1);
        }
        if shadows_active || ao_active {
            self.linear_depth_history.advance();
        }
        if shadows_active {
            self.shadow_taa_history.advance();
            self.shadow_frame_index = self.shadow_frame_index.wrapping_add(1);
        }
        if ao_active {
            self.ao_history.advance();
            self.ao_frame_index = self.ao_frame_index.wrapping_add(1);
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
                    self.clouds.noise_dirty = true;
                    self.clouds.history_needs_reset = true;
                    self.ibl.invalidate_all();
                    self.cascade_history.invalidate();
                    self.shadow_taa_history.invalidate();
                    self.ao_history.invalidate();
                    self.taa_history.invalidate();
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
        self.clouds.release(&mut self.memory, last_submitted);
        self.ibl.release(&mut self.memory, last_submitted);
        self.ao.release(&mut self.memory, last_submitted);
        self.cached_shadow_map.release(&mut self.memory, last_submitted);
        self.cascade_history.invalidate();
        self.linear_depth_history.release(&mut self.memory, last_submitted);
        self.shadow_taa_history.release(&mut self.memory, last_submitted);
        self.ao_history.release(&mut self.memory, last_submitted);
        self.taa_history.release(&mut self.memory, last_submitted);
    }
}

fn record_cloud_noise_passes(
    device: &wgpu::Device,
    encoder: &mut wgpu::CommandEncoder,
    mut queries: Option<&mut FrameQueries>,
    layouts: &Layouts,
    pipelines: &Pipelines,
    clouds: &CloudResources,
) {
    let Some(noise) = clouds.noise() else {
        return;
    };
    let shape_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("cloud noise shape"),
        layout: &layouts.cloud_noise_3d,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&noise.shape_view),
        }],
    });
    dispatch_compute_pass(
        encoder,
        queries.as_deref_mut(),
        profiler::marker!("CloudNoiseShape", other),
        &pipelines.cloud_noise_shape,
        &shape_group,
        [
            SHAPE_SIZE.div_ceil(NOISE_WORKGROUP_3D),
            SHAPE_SIZE.div_ceil(NOISE_WORKGROUP_3D),
            SHAPE_SIZE.div_ceil(NOISE_WORKGROUP_3D),
        ],
    );
    let detail_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("cloud noise detail"),
        layout: &layouts.cloud_noise_3d,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&noise.detail_view),
        }],
    });
    dispatch_compute_pass(
        encoder,
        queries.as_deref_mut(),
        profiler::marker!("CloudNoiseDetail", other),
        &pipelines.cloud_noise_detail,
        &detail_group,
        [
            DETAIL_SIZE.div_ceil(NOISE_WORKGROUP_3D),
            DETAIL_SIZE.div_ceil(NOISE_WORKGROUP_3D),
            DETAIL_SIZE.div_ceil(NOISE_WORKGROUP_3D),
        ],
    );
    let weather_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("cloud noise weather"),
        layout: &layouts.cloud_noise_2d,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&noise.weather_view),
        }],
    });
    dispatch_compute_pass(
        encoder,
        queries,
        profiler::marker!("CloudNoiseWeather", other),
        &pipelines.cloud_noise_weather,
        &weather_group,
        [WEATHER_SIZE.div_ceil(NOISE_WORKGROUP_2D), WEATHER_SIZE.div_ceil(NOISE_WORKGROUP_2D), 1],
    );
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
                1,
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
    match dirty.env {
        IblEnvUpdate::None => {}
        IblEnvUpdate::Full => {
            let (capture_pipeline, capture_group) = if ibl.is_equirectangular() {
                (&pipelines.ibl_env_capture_equirect, &groups.env_capture_equirect)
            } else {
                (&pipelines.ibl_env_capture, &groups.env_capture_full)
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
            ibl.copy_source_mip0_to_env_cube(encoder);
            record_ibl_downsample_pass(
                encoder,
                queries.as_deref_mut(),
                &pipelines.ibl_downsample,
                &groups.downsample,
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
        IblEnvUpdate::Step(IblSlice::CaptureFaces { first, count }) => {
            let slice_index = (first / CAPTURE_SLICE_FACES) as usize;
            dispatch_compute_pass(
                encoder,
                queries,
                profiler::marker!("IblEnvCapture", other),
                &pipelines.ibl_env_capture,
                &groups.env_capture_slices[slice_index],
                [
                    ENV_CUBE_SIZE.div_ceil(IBL_WORKGROUP_SIZE),
                    ENV_CUBE_SIZE.div_ceil(IBL_WORKGROUP_SIZE),
                    count,
                ],
            );
        }
        IblEnvUpdate::Step(IblSlice::DownsampleMips) => {
            ibl.copy_source_mip0_to_env_cube(encoder);
            record_ibl_downsample_pass(
                encoder,
                queries,
                &pipelines.ibl_downsample,
                &groups.downsample,
            );
        }
        IblEnvUpdate::Step(IblSlice::PrefilterMip(slot)) => {
            let side = env_cube_mip_size((slot + 1) as u32);
            dispatch_compute_pass(
                encoder,
                queries,
                profiler::marker!("IblPrefilter", other),
                &pipelines.ibl_prefilter,
                &groups.prefilter[slot],
                [
                    side.div_ceil(IBL_WORKGROUP_SIZE),
                    side.div_ceil(IBL_WORKGROUP_SIZE),
                    ENV_CUBE_FACES,
                ],
            );
        }
        IblEnvUpdate::Step(IblSlice::IrradianceSh) => {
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
}

fn record_ibl_downsample_pass(
    encoder: &mut wgpu::CommandEncoder,
    queries: Option<&mut FrameQueries>,
    pipeline: &wgpu::ComputePipeline,
    groups: &[wgpu::BindGroup],
) {
    let marker = profiler::marker!("IblDownsample", other);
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
    for (slot, group) in groups.iter().enumerate() {
        let side = env_cube_mip_size((slot + 1) as u32);
        pass.set_bind_group(0, group, &[]);
        pass.dispatch_workgroups(
            side.div_ceil(IBL_WORKGROUP_SIZE),
            side.div_ceil(IBL_WORKGROUP_SIZE),
            ENV_CUBE_FACES,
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
    if ctx.frame.cascade_modes.iter().all(|&mode| mode == CascadeCullMode::Skip) {
        return;
    }
    if let Some(scene) = ctx.scene {
        scene.prepare_shadow_cull(
            gpu,
            encoder,
            &ctx.frame.planes,
            ctx.frame.uniforms.texel_sizes,
            ctx.frame.cascade_modes,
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

    for (cascade, marker) in SUN_SHADOW_CASCADE_MARKERS.into_iter().enumerate() {
        if ctx.frame.cascade_modes[cascade] == CascadeCullMode::Skip {
            continue;
        }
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
                resource: wgpu::BindingResource::TextureView(bindings.ao_view),
            },
            wgpu::BindGroupEntry {
                binding: 10,
                resource: bindings.cloud_uniforms.as_entire_binding(),
            },
            wgpu::BindGroupEntry {
                binding: 11,
                resource: wgpu::BindingResource::TextureView(bindings.cloud_shadow_view),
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
        ao: bindings.ao_key,
        cloud_shadow: bindings.cloud_shadow_active,
    };
    groups.entry(key).or_insert_with(|| create_shadow_bind_group(device, layout, &bindings)).clone()
}

fn cached_shadow_denoise_group(
    groups: &mut HashMap<ShadowDenoiseGroupKey, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bindings: ShadowDenoiseBindings<'_>,
) -> wgpu::BindGroup {
    let key = ShadowDenoiseGroupKey {
        taa_write_index: bindings.taa_write_index,
        depth: bindings.depth.id,
        depth_normals: bindings.depth_normals.id,
        denoised: bindings.denoised.id,
    };
    groups
        .entry(key)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("shadow denoise"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: bindings.uniforms.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(bindings.input_shadow),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&bindings.depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&bindings.depth_normals.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&bindings.denoised.view),
                    },
                ],
            })
        })
        .clone()
}

fn cached_shadow_mask_group(
    groups: &mut HashMap<ShadowMaskGroupKey, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bindings: ShadowMaskBindings<'_>,
) -> wgpu::BindGroup {
    let key = ShadowMaskGroupKey {
        depth: bindings.depth.id,
        depth_normals: bindings.depth_normals.id,
        raw_shadow: bindings.raw_shadow.id,
    };
    groups
        .entry(key)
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
                        resource: wgpu::BindingResource::TextureView(&bindings.raw_shadow.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&bindings.depth_normals.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::TextureView(bindings.stbn_scalar),
                    },
                ],
            })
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

fn cached_exposure_histogram_group(
    groups: &mut HashMap<ColorSourceKey, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    exposure: &ExposureResources,
    scene: ColorSource<'_>,
) -> wgpu::BindGroup {
    groups
        .entry(scene.key)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("exposure histogram"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: exposure.params_buffer().as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(scene.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: exposure.histogram_buffer().as_entire_binding(),
                    },
                ],
            })
        })
        .clone()
}

fn cached_bloom_group(
    groups: &mut HashMap<(usize, ColorSourceKey, bool), wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bloom: &BloomResources,
    exposure_state: &wgpu::Buffer,
    auto_exposure: bool,
    slot: usize,
    source: ColorSource<'_>,
) -> wgpu::BindGroup {
    groups
        .entry((slot, source.key, auto_exposure))
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("bloom"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: bloom.params_buffer(slot).as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(source.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(bloom.sampler()),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: exposure_state.as_entire_binding(),
                    },
                ],
            })
        })
        .clone()
}

fn cached_lens_flare_group(
    groups: &mut HashMap<(PooledTextureId, Option<usize>), wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bloom: &BloomResources,
    depth: &PooledView,
    cloud_key: Option<usize>,
    cloud_view: &wgpu::TextureView,
    cloud_sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    groups
        .entry((depth.id, cloud_key))
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("lens flare"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: bloom.lens_flare_params_buffer().as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&depth.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(cloud_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(cloud_sampler),
                    },
                ],
            })
        })
        .clone()
}

fn cached_tone_map_group(
    groups: &mut HashMap<ToneMapGroupKey, wgpu::BindGroup>,
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    bloom: &BloomResources,
    exposure_state: &wgpu::Buffer,
    auto_exposure: bool,
    scene: ColorSource<'_>,
    bloom_mip0: Option<&PooledView>,
    lens_flare: Option<&PooledView>,
    stbn_scalar: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let key = ToneMapGroupKey {
        scene: scene.key,
        bloom: bloom_mip0.map(|pooled| pooled.id),
        lens_flare: lens_flare.map(|pooled| pooled.id),
        auto_exposure,
    };
    let bloom_view = bloom_mip0.map_or(bloom.black_view(), |pooled| &pooled.view);
    let flare_view = lens_flare.map_or(bloom.black_view(), |pooled| &pooled.view);
    groups
        .entry(key)
        .or_insert_with(|| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("tone map"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(scene.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(bloom_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(flare_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::Sampler(bloom.sampler()),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: bloom.tone_map_params_buffer().as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: exposure_state.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(stbn_scalar),
                    },
                ],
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
        error!(reason = %message, "rendering failed");
        *slot = Some(message);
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
    environment: &Environment,
    view_mode: ViewMode,
    matrices: &FrameMatrices,
    altitude_km: f32,
    equirect: bool,
) -> FrameUniforms {
    let sun = environment.sun;
    let to_light = sun.to_light();
    let attenuated_light = if equirect {
        sun.color * sun.illuminance
    } else {
        let transmittance = sun_transmittance(altitude_km, to_light.y);
        sun.color * sun.illuminance * transmittance * SOLAR_EXPOSURE_SCALE
    };
    FrameUniforms {
        view_projection: matrices.view_projection.to_cols_array_2d(),
        unjittered_view_projection: matrices.unjittered_view_projection.to_cols_array_2d(),
        prev_unjittered_view_projection: matrices
            .prev_unjittered_view_projection
            .to_cols_array_2d(),
        camera_position: camera.position.to_array(),
        exposure: settings.exposure(),
        to_light: to_light.to_array(),
        view_mode: view_mode.shader_value(),
        light: attenuated_light.to_array(),
        tone_mapper: settings.tone_mapper.shader_value(),
        jitter_offset: [matrices.jitter_offset.0, matrices.jitter_offset.1],
        _pad: [0.0; 2],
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

fn use_direct_output(size: SurfaceSize, window: SurfaceSize, capture_target: Option<&str>) -> bool {
    size == window && capture_target != Some(DISPLAY_TEXTURE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_uniforms_is_16_byte_aligned() {
        assert_eq!(size_of::<FrameUniforms>() % 16, 0);
        assert_eq!(size_of::<FrameUniforms>(), 256);
    }

    #[test]
    fn use_direct_output_skips_output_pass_only_at_native_scale_without_display_capture() {
        let native = SurfaceSize::new(1920, 1080).unwrap();
        let scaled = SurfaceSize::new(1280, 720).unwrap();
        assert!(use_direct_output(native, native, None));
        assert!(!use_direct_output(scaled, native, None));
        assert!(!use_direct_output(native, native, Some(DISPLAY_TEXTURE)));
        assert!(use_direct_output(native, native, Some("scene color")));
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
