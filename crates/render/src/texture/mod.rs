mod compression;
mod job;
mod upload;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    mem::{replace, take},
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use assets::{
    Failure, Filter, Image, MinFilter, Priority, Sampler, TextureDecodeJob, TextureEvents, TextureHandle, TextureId, WeakTexture, Wrap,
};
use utils::{Summary, hardware::Pressure};
use wgpu::{
    AddressMode, BindGroup, BindGroupDescriptor, BindGroupEntry, BindGroupLayout, BindGroupLayoutDescriptor, BindGroupLayoutEntry,
    BindingResource, BindingType, Buffer, BufferDescriptor, BufferUsages, COPY_BYTES_PER_ROW_ALIGNMENT, Color, ColorTargetState,
    ColorWrites, CommandEncoder, Device, Extent3d, FilterMode, FragmentState, LoadOp, MipmapFilterMode, Operations, Origin3d,
    PipelineLayoutDescriptor, Queue, RenderPassColorAttachment, RenderPassDescriptor, RenderPipeline, RenderPipelineDescriptor,
    SamplerBindingType, SamplerDescriptor, ShaderModuleDescriptor, ShaderSource, ShaderStages, StoreOp, TexelCopyBufferInfo,
    TexelCopyBufferLayout, TexelCopyTextureInfo, Texture, TextureDescriptor, TextureDimension, TextureFormat, TextureSampleType,
    TextureUsages, TextureView, TextureViewDescriptor, TextureViewDimension, VertexState,
};
use world::Region;

pub use self::compression::CompressionQuality;
use crate::{
    Limits,
    workers::{WorkerBudget, WorkerKind, WorkerPermit},
};

const UPLOAD_BYTES: usize = 4 * 1024 * 1024;
const PRESSURE_EVICT_LOW_PER_TURN: usize = 4;
const PRESSURE_EVICT_CRITICAL_PER_TURN: usize = 16;
const FAILURE_LOG_INTERVAL: Duration = Duration::from_secs(10);
const TERRAIN_ALPHA_RAMP_WIDTH: u32 = 256;
pub(crate) const TERRAIN_ALPHA_RAMP: &[u8; 256] = include_bytes!("../terrain_alpha_ramp.r8");
const RGBA8_VIEW_FORMATS: [TextureFormat; 1] = [TextureFormat::Rgba8Unorm];
const BC1_VIEW_FORMATS: [TextureFormat; 1] = [TextureFormat::Bc1RgbaUnorm];
const BC3_VIEW_FORMATS: [TextureFormat; 1] = [TextureFormat::Bc3RgbaUnorm];
const BC7_VIEW_FORMATS: [TextureFormat; 1] = [TextureFormat::Bc7RgbaUnorm];

fn raw_channel_view_format(format: TextureFormat) -> TextureFormat {
    match format {
        TextureFormat::Rgba8UnormSrgb => TextureFormat::Rgba8Unorm,
        TextureFormat::Bc1RgbaUnormSrgb => TextureFormat::Bc1RgbaUnorm,
        TextureFormat::Bc3RgbaUnormSrgb => TextureFormat::Bc3RgbaUnorm,
        TextureFormat::Bc7RgbaUnormSrgb => TextureFormat::Bc7RgbaUnorm,
        format => format,
    }
}

fn raw_channel_view_formats(format: TextureFormat) -> &'static [TextureFormat] {
    match format {
        TextureFormat::Rgba8UnormSrgb => &RGBA8_VIEW_FORMATS,
        TextureFormat::Bc1RgbaUnormSrgb => &BC1_VIEW_FORMATS,
        TextureFormat::Bc3RgbaUnormSrgb => &BC3_VIEW_FORMATS,
        TextureFormat::Bc7RgbaUnormSrgb => &BC7_VIEW_FORMATS,
        _ => &[],
    }
}

struct Accounting {
    gpu: AtomicUsize,
    textures: AtomicUsize,
    staging: AtomicUsize,
    staging_bytes: usize,
    workers: WorkerBudget,
}

impl Default for Accounting {
    fn default() -> Self {
        let limits = Limits::default();
        Self::new(limits.texture_staging_bytes, WorkerBudget::new(limits.worker_threads))
    }
}

impl Accounting {
    fn new(staging_bytes: usize, workers: WorkerBudget) -> Self {
        Self { gpu: AtomicUsize::new(0), textures: AtomicUsize::new(0), staging: AtomicUsize::new(0), staging_bytes, workers }
    }

    fn reserve(self: &Arc<Self>, bytes: usize) -> Option<Lease> {
        let limit = self.staging_bytes;
        self.staging
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| used.checked_add(bytes).filter(|total| *total <= limit))
            .ok()?;
        Some(Lease { memory: self.clone(), bytes })
    }

    fn work(&self) -> Option<WorkerPermit> {
        self.workers.try_acquire(WorkerKind::Texture)
    }
}

struct Lease {
    memory: Arc<Accounting>,
    bytes: usize,
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.memory.staging.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

struct GpuCharge {
    stats: Arc<Accounting>,
    cap: Arc<AtomicUsize>,
    bytes: usize,
}

impl GpuCharge {
    fn new(stats: Arc<Accounting>, cap: Arc<AtomicUsize>, descriptor: &TextureDescriptor<'_>) -> Self {
        let bytes = allocation_bytes(descriptor).expect("validated color texture descriptor");
        stats.gpu.fetch_add(bytes, Ordering::AcqRel);
        stats.textures.fetch_add(1, Ordering::AcqRel);
        cap.fetch_add(bytes, Ordering::AcqRel);
        Self { stats, cap, bytes }
    }
}

impl Drop for GpuCharge {
    fn drop(&mut self) {
        self.stats.gpu.fetch_sub(self.bytes, Ordering::AcqRel);
        self.stats.textures.fetch_sub(1, Ordering::AcqRel);
        self.cap.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

pub struct TextureJob {
    id: TextureId,
    input: PixelSource,
    texture: WeakTexture,
    revision: u64,
    cancelled: Arc<AtomicBool>,
    life: Arc<()>,
    staging: Lease,
    work: WorkerPermit,
    compress: bool,
    visible: bool,
}

impl TextureJob {
    pub fn is_visible(&self) -> bool {
        self.visible
    }
}

pub struct TextureCompletion {
    id: TextureId,
    cancelled: Arc<AtomicBool>,
    life: Arc<()>,
    data: Conversion,
    revision: u64,
    _work: WorkerPermit,
}

enum Conversion {
    Ready(UploadPixels),
    Failed(Failure),
}

struct UploadPixels {
    size: [u32; 2],
    data: UploadData,
    _staging: Lease,
}

impl UploadPixels {
    fn format(&self) -> TextureFormat {
        match &self.data {
            UploadData::Rgba(_) => TextureFormat::Rgba8UnormSrgb,
            UploadData::Bcn(image) => image.format.gpu(),
        }
    }

    fn level(&self, mip: u32) -> Option<UploadLevel<'_>> {
        match &self.data {
            UploadData::Rgba(rgba) if mip == 0 => Some(UploadLevel {
                bytes: rgba.bytes(),
                row_bytes: self.size[0] as usize * 4,
                rows: self.size[1],
                block: 1,
                width: self.size[0],
            }),
            UploadData::Rgba(_) => None,
            UploadData::Bcn(image) => {
                let level = image.levels.get(mip as usize)?;
                Some(UploadLevel {
                    bytes: &level.bytes,
                    row_bytes: level.size[0].div_ceil(4) as usize * image.format.block_bytes(),
                    rows: level.size[1].div_ceil(4),
                    block: 4,
                    width: level.size[0].next_multiple_of(4),
                })
            }
        }
    }
}

enum UploadData {
    Rgba(RgbaPixels),
    Bcn(compression::Image),
}

struct UploadLevel<'a> {
    bytes: &'a [u8],
    row_bytes: usize,
    rows: u32,
    block: u32,
    width: u32,
}

enum PixelSource {
    Image(Image),
    Decode(TextureDecodeJob),
}

enum RgbaPixels {
    Image(Image),
    Converted(Vec<u8>),
}

impl RgbaPixels {
    fn bytes(&self) -> &[u8] {
        match self {
            Self::Image(image) => image.pixels(),
            Self::Converted(bytes) => bytes,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct TextureKey {
    pub(crate) id: TextureId,
    pub(crate) sampler: Sampler,
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) enum EmissiveImage {
    #[default]
    Absent,
    Pending,
    Ready(TextureKey),
}

impl EmissiveImage {
    pub(crate) fn key(self) -> Option<TextureKey> {
        match self {
            Self::Ready(key) => Some(key),
            Self::Absent | Self::Pending => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub(crate) struct MaterialTextures {
    pub(crate) base: Option<TextureKey>,
    pub(crate) emissive: EmissiveImage,
}

impl MaterialTextures {
    pub(crate) fn keys(self) -> impl Iterator<Item = TextureKey> {
        self.base.into_iter().chain(self.emissive.key())
    }

    pub(crate) fn has_images(self) -> bool {
        self.keys().next().is_some()
    }
}

struct MaterialBinding {
    revisions: [u64; 2],
    binding: BindGroup,
}

struct TerrainBinding {
    key: [Option<TextureKey>; 4],
    revisions: [u64; 4],
    binding: BindGroup,
}

struct GpuTexture {
    texture: Texture,
    view: TextureView,
    raw_view: TextureView,
    charge: GpuCharge,
}

struct Upload {
    _buffer: Buffer,
    _lease: Lease,
}

enum TextureUploadState {
    Dormant,
    Failed(Failure),
    Preparing { cancelled: Arc<AtomicBool>, life: Weak<()> },
    Prepared(UploadPixels),
    Uploading { gpu: GpuTexture, pixels: UploadPixels, row: u32, mip: u32 },
    Ready(GpuTexture),
}

struct TextureEntry {
    used: u64,
    owner: WeakTexture,
    revision: u64,
    state_revision: u64,
    evicted: bool,
    geometry: bool,
    state: TextureUploadState,
    fallback: Option<GpuTexture>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextureState {
    pub(crate) revision: u64,
    pub(crate) staging: usize,
    pub(crate) jobs: usize,
    pub(crate) lifecycle: u64,
    pub(crate) cap: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextureViewState {
    revision: u64,
    ready: bool,
    fallback: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct GeometryTextureState(pub(crate) u64);

#[derive(Clone, Copy)]
pub(crate) enum TextureUsage {
    Environment,
    Geometry,
}

#[derive(Default)]
struct ConversionFailures {
    failures: u64,
    sample: Option<(TextureId, Failure)>,
}

impl ConversionFailures {
    fn report(self) {
        let Some((sample_texture, sample_failure)) = self.sample else { return };
        tracing::warn!(failures = self.failures, ?sample_texture, ?sample_failure, "texture preparation failures");
    }
}

pub(crate) struct Textures {
    revision: u64,
    geometry_revision: u64,
    queue: Queue,
    memory: Arc<Accounting>,
    conversion_failures: Summary<ConversionFailures>,
    entries: HashMap<TextureId, TextureEntry>,
    cap_bytes: Arc<AtomicUsize>,
    soft_cap: usize,
    pressure: Pressure,
    bcn: bool,
    events: Vec<TextureEvents>,
    lifecycle: u64,
    completed: Vec<(WeakTexture, u64)>,
    retiring: Arc<AtomicUsize>,
    visible_jobs: VecDeque<TextureJob>,
    background_jobs: VecDeque<TextureJob>,
    retired: Vec<GpuTexture>,
    staged: Vec<Upload>,
    pixels: Vec<UploadPixels>,
    pub(crate) layout: BindGroupLayout,
    pub(crate) terrain_layout: BindGroupLayout,
    terrain_fallback: TextureView,
    terrain_sampler: wgpu::Sampler,
    _terrain_alpha_ramp: Texture,
    terrain_alpha_ramp_view: TextureView,
    terrain_alpha_ramp_sampler: wgpu::Sampler,
    terrain_bindings: HashMap<Region, TerrainBinding>,
    changed_ids: HashSet<TextureId>,
    pub(crate) pair_layout: BindGroupLayout,
    pub(crate) default_sampler: wgpu::Sampler,
    pub(crate) water_sampler: wgpu::Sampler,
    samplers: HashMap<Sampler, wgpu::Sampler>,
    material_bindings: HashMap<MaterialTextures, MaterialBinding>,
    fallback: BindGroup,
    fallback_view: TextureView,
    fallback_raw_view: TextureView,
    pending_view: TextureView,
    mip_layout: BindGroupLayout,
    mip_pipeline: RenderPipeline,
    pub(crate) uploaded: usize,
}

impl Textures {
    pub(crate) fn uploading(&self) -> bool {
        self.entries.values().any(|entry| matches!(entry.state, TextureUploadState::Uploading { .. }))
    }
    #[cfg(test)]
    pub(crate) fn new(device: &Device, queue: &Queue, limits: Limits) -> Self {
        Self::new_with_workers(device, queue, limits, WorkerBudget::new(limits.worker_threads))
    }

    pub(crate) fn new_with_workers(device: &Device, queue: &Queue, limits: Limits, workers: WorkerBudget) -> Self {
        let material_entries: Vec<_> = (0..2)
            .flat_map(|image| {
                [
                    BindGroupLayoutEntry {
                        binding: image * 2,
                        visibility: ShaderStages::FRAGMENT,
                        ty: BindingType::Texture {
                            sample_type: TextureSampleType::Float { filterable: true },
                            view_dimension: TextureViewDimension::D2,
                            multisampled: false,
                        },
                        count: None,
                    },
                    BindGroupLayoutEntry {
                        binding: image * 2 + 1,
                        visibility: ShaderStages::FRAGMENT,
                        ty: BindingType::Sampler(SamplerBindingType::Filtering),
                        count: None,
                    },
                ]
            })
            .collect();
        let layout =
            device.create_bind_group_layout(&BindGroupLayoutDescriptor { label: Some("Material images"), entries: &material_entries });
        let mut terrain_entries: Vec<_> = (0..4)
            .map(|binding| BindGroupLayoutEntry {
                binding,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: true },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            })
            .collect();
        terrain_entries.push(BindGroupLayoutEntry {
            binding: 4,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Sampler(SamplerBindingType::Filtering),
            count: None,
        });
        terrain_entries.push(BindGroupLayoutEntry {
            binding: 5,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension: TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        });
        terrain_entries.push(BindGroupLayoutEntry {
            binding: 6,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Sampler(SamplerBindingType::Filtering),
            count: None,
        });
        let terrain_layout = device
            .create_bind_group_layout(&BindGroupLayoutDescriptor { label: Some("Terrain detail textures"), entries: &terrain_entries });
        let pair_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Texture pair"),
            entries: &[
                BindGroupLayoutEntry {
                    binding: 0,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 1,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension: TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                BindGroupLayoutEntry {
                    binding: 2,
                    visibility: ShaderStages::FRAGMENT,
                    ty: BindingType::Sampler(SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let default_sampler = make_sampler(device, Sampler::default());
        let water_sampler = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::Repeat,
            address_mode_v: AddressMode::Repeat,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Linear,
            lod_max_clamp: 32.0,
            anisotropy_clamp: 16,
            ..Default::default()
        });
        let texture = solid_image(device, queue, "Neutral image", [255; 4]);
        let pending = solid_image(device, queue, "Pending emissive image", [127, 127, 127, 255]);
        let neutral = device.create_texture(&TextureDescriptor {
            label: Some("Neutral terrain detail"),
            size: Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            neutral.as_image_copy(),
            &[46, 59, 33, 255],
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
            Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let terrain_fallback = neutral.create_view(&TextureViewDescriptor::default());
        let terrain_sampler = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::Repeat,
            address_mode_v: AddressMode::Repeat,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Linear,
            ..Default::default()
        });
        let terrain_alpha_ramp = device.create_texture(&TextureDescriptor {
            label: Some("Legacy terrain alpha ramp"),
            size: Extent3d { width: TERRAIN_ALPHA_RAMP_WIDTH, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::R8Unorm,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            terrain_alpha_ramp.as_image_copy(),
            TERRAIN_ALPHA_RAMP,
            TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(TERRAIN_ALPHA_RAMP_WIDTH), rows_per_image: Some(1) },
            Extent3d { width: TERRAIN_ALPHA_RAMP_WIDTH, height: 1, depth_or_array_layers: 1 },
        );
        let terrain_alpha_ramp_view = terrain_alpha_ramp.create_view(&TextureViewDescriptor::default());
        let terrain_alpha_ramp_sampler = device.create_sampler(&SamplerDescriptor {
            address_mode_u: AddressMode::ClampToEdge,
            address_mode_v: AddressMode::ClampToEdge,
            mag_filter: FilterMode::Linear,
            min_filter: FilterMode::Linear,
            mipmap_filter: MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let fallback_view = texture.create_view(&TextureViewDescriptor::default());
        let fallback_raw_view = texture.create_view(&TextureViewDescriptor {
            format: Some(raw_channel_view_format(TextureFormat::Rgba8UnormSrgb)),
            ..Default::default()
        });
        let pending_view = pending.create_view(&TextureViewDescriptor::default());
        let fallback = material_binding(device, &layout, [&fallback_view; 2], [&default_sampler; 2]);
        let mip_layout = device.create_bind_group_layout(&BindGroupLayoutDescriptor {
            label: Some("Mipmap source"),
            entries: &[BindGroupLayoutEntry {
                binding: 0,
                visibility: ShaderStages::FRAGMENT,
                ty: BindingType::Texture {
                    sample_type: TextureSampleType::Float { filterable: false },
                    view_dimension: TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let shader = device.create_shader_module(ShaderModuleDescriptor {
            label: Some("Raw channel mipmaps"),
            source: ShaderSource::Wgsl(include_str!("../shaders/mipmap.wgsl").into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&PipelineLayoutDescriptor {
            label: Some("Mipmap"),
            bind_group_layouts: &[Some(&mip_layout)],
            immediate_size: 0,
        });
        let mip_pipeline = device.create_render_pipeline(&RenderPipelineDescriptor {
            label: Some("Mipmap"),
            layout: Some(&pipeline_layout),
            vertex: VertexState { module: &shader, entry_point: Some("vertex"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(FragmentState {
                module: &shader,
                entry_point: Some("fragment"),
                compilation_options: Default::default(),
                targets: &[Some(ColorTargetState { format: TextureFormat::Rgba8Unorm, blend: None, write_mask: ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: None,
        });
        Self {
            revision: 0,
            geometry_revision: 0,
            queue: queue.clone(),
            memory: Arc::new(Accounting::new(limits.texture_staging_bytes, workers)),
            conversion_failures: Summary::new(FAILURE_LOG_INTERVAL),
            entries: HashMap::new(),
            cap_bytes: Arc::new(AtomicUsize::new(0)),
            soft_cap: limits.texture_soft_cap_bytes,
            pressure: Pressure::Normal,
            bcn: device.features().contains(wgpu::Features::TEXTURE_COMPRESSION_BC),
            events: Vec::new(),
            lifecycle: 0,
            completed: Vec::new(),
            retiring: Arc::new(AtomicUsize::new(0)),
            visible_jobs: VecDeque::new(),
            background_jobs: VecDeque::new(),
            retired: Vec::new(),
            staged: Vec::new(),
            pixels: Vec::new(),
            layout,
            terrain_layout,
            terrain_fallback,
            terrain_sampler,
            _terrain_alpha_ramp: terrain_alpha_ramp,
            terrain_alpha_ramp_view,
            terrain_alpha_ramp_sampler,
            terrain_bindings: HashMap::new(),
            changed_ids: HashSet::new(),
            pair_layout,
            default_sampler,
            water_sampler,
            samplers: HashMap::new(),
            material_bindings: HashMap::new(),
            fallback,
            fallback_view,
            fallback_raw_view,
            pending_view,
            mip_layout,
            mip_pipeline,
            uploaded: 0,
        }
    }

    pub(crate) fn request(&mut self, texture: &TextureHandle, epoch: u64, priority: Priority) {
        self.request_with_usage(texture, epoch, priority, TextureUsage::Geometry);
    }

    pub(crate) fn request_environment(&mut self, texture: &TextureHandle, epoch: u64) {
        self.request_with_usage(texture, epoch, Priority::Visible, TextureUsage::Environment);
    }

    pub(crate) fn touch(&mut self, id: TextureId, epoch: u64) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.used = epoch;
        }
    }

    fn request_with_usage(&mut self, texture: &TextureHandle, epoch: u64, priority: Priority, usage: TextureUsage) {
        let Some(info) = texture.info() else { return };
        let events = texture.events();
        if !self.events.iter().any(|registered| registered.same_source(&events)) {
            self.events.push(events);
        }
        let id = texture.id();
        let entry = self.entries.entry(id).or_insert_with(|| TextureEntry {
            used: 0,
            owner: texture.downgrade(),
            revision: info.revision,
            state_revision: 0,
            evicted: false,
            geometry: false,
            state: TextureUploadState::Dormant,
            fallback: None,
        });
        let geometry_added = matches!(usage, TextureUsage::Geometry) && !entry.geometry;
        entry.geometry |= matches!(usage, TextureUsage::Geometry);
        if priority == Priority::Visible {
            entry.used = epoch;
        }
        if entry.revision == info.revision && !matches!(entry.state, TextureUploadState::Dormant) {
            if geometry_added {
                self.changed(id);
            }
            return;
        }
        if (entry.evicted || self.pressure != Pressure::Normal) && priority == Priority::Background {
            return;
        }
        let Some(work) = self.memory.work() else { return };
        let compress = self.bcn && compression::supported(info.size);
        let bytes = if compress { compression::work_bytes(info.size) } else { info.size[0] as usize * info.size[1] as usize * 4 };
        let Some(staging) = self.memory.reserve(bytes) else { return };
        let input = if let Some(image) = texture.image()
            && !entry.evicted
        {
            PixelSource::Image(image)
        } else {
            let Some(job) = texture.decode_job() else { return };
            PixelSource::Decode(job)
        };
        let cancelled = Arc::new(AtomicBool::new(false));
        let life = Arc::new(());
        let prior = replace(&mut entry.state, TextureUploadState::Preparing { cancelled: cancelled.clone(), life: Arc::downgrade(&life) });
        match prior {
            TextureUploadState::Ready(gpu) => entry.fallback = Some(gpu),
            TextureUploadState::Preparing { cancelled, .. } => cancelled.store(true, Ordering::Release),
            TextureUploadState::Uploading { gpu, .. } => self.retired.push(gpu),
            TextureUploadState::Dormant | TextureUploadState::Failed(_) | TextureUploadState::Prepared(_) => {}
        }
        entry.revision = info.revision;
        entry.evicted = false;
        let visible = priority == Priority::Visible;
        let job = TextureJob {
            id,
            input,
            texture: texture.downgrade(),
            revision: info.revision,
            cancelled,
            life,
            staging,
            work,
            compress,
            visible,
        };
        if visible {
            self.visible_jobs.push_back(job);
        } else {
            self.background_jobs.push_back(job);
        }
        self.memory.workers.set_queued(WorkerKind::Texture, self.visible_jobs.len() + self.background_jobs.len());
        self.changed(id);
    }

    pub(crate) fn next_conversion_job(&mut self) -> Option<TextureJob> {
        let job = self.visible_jobs.pop_front().or_else(|| self.background_jobs.pop_front());
        self.memory.workers.set_queued(WorkerKind::Texture, self.visible_jobs.len() + self.background_jobs.len());
        job
    }

    pub(crate) fn complete(&mut self, completion: TextureCompletion) {
        let Some(entry) = self.entries.get_mut(&completion.id) else { return };
        let TextureUploadState::Preparing { cancelled, .. } = &entry.state else { return };
        if !Arc::ptr_eq(cancelled, &completion.cancelled)
            || cancelled.load(Ordering::Acquire)
            || !entry.owner.is_alive()
            || entry.revision != completion.revision
        {
            return;
        }
        match completion.data {
            Conversion::Ready(pixels) => entry.state = TextureUploadState::Prepared(pixels),
            Conversion::Failed(failure) => {
                entry.state = if failure == Failure::Cancelled { TextureUploadState::Dormant } else { TextureUploadState::Failed(failure) };
                if failure != Failure::Cancelled
                    && let Some(due) = self.conversion_failures.record(Instant::now(), |failures| {
                        failures.failures = failures.failures.saturating_add(1);
                        failures.sample = Some((completion.id, failure));
                    })
                {
                    due.report();
                }
            }
        }
        self.changed(completion.id);
        drop(completion.life);
    }

    fn retire_entry(&mut self, id: TextureId, evicted: bool) {
        let Some(entry) = self.entries.get_mut(&id) else { return };
        if let Some(gpu) = entry.fallback.take() {
            self.retired.push(gpu);
        }
        match replace(&mut entry.state, TextureUploadState::Dormant) {
            TextureUploadState::Preparing { cancelled, .. } => cancelled.store(true, Ordering::Release),
            TextureUploadState::Uploading { gpu, .. } | TextureUploadState::Ready(gpu) => self.retired.push(gpu),
            TextureUploadState::Dormant | TextureUploadState::Failed(_) | TextureUploadState::Prepared(_) => {}
        }
        entry.evicted = evicted;
        self.changed(id);
    }

    fn event_revision(&self) -> u64 {
        self.events.iter().fold(0u64, |total, events| total.checked_add(events.revision()).expect("texture event space exhausted"))
    }

    fn releases(&mut self) {
        let lifecycle = self.event_revision();
        if lifecycle == self.lifecycle {
            return;
        }
        self.lifecycle = lifecycle;
        let dead: Vec<_> = self.entries.iter().filter(|(_, entry)| !entry.owner.is_alive()).map(|(id, _)| *id).collect();
        for id in dead {
            self.retire_entry(id, false);
            self.entries.remove(&id);
        }
        self.visible_jobs.retain(|job| job.texture.is_alive() && !job.cancelled.load(Ordering::Acquire));
        self.background_jobs.retain(|job| job.texture.is_alive() && !job.cancelled.load(Ordering::Acquire));
        self.memory.workers.set_queued(WorkerKind::Texture, self.visible_jobs.len() + self.background_jobs.len());
    }

    fn trim(&mut self, epoch: u64) {
        let retiring = self.retired.iter().map(|gpu| gpu.charge.bytes).sum::<usize>() + self.retiring.load(Ordering::Acquire);
        let projected = self.cap_bytes.load(Ordering::Acquire).saturating_sub(retiring);
        if projected <= self.soft_cap && self.pressure == Pressure::Normal {
            return;
        }
        let candidates = self
            .entries
            .iter()
            .filter_map(|(id, entry)| {
                let bytes = entry.fallback.as_ref().map_or(0, |gpu| gpu.charge.bytes)
                    + match &entry.state {
                        TextureUploadState::Ready(gpu) | TextureUploadState::Uploading { gpu, .. } => gpu.charge.bytes,
                        _ => 0,
                    };
                (bytes > 0).then_some(TrimCandidate { id: *id, used: entry.used, bytes })
            })
            .collect::<Vec<_>>();
        for id in select_evictions(&candidates, epoch, projected, self.soft_cap, self.pressure) {
            self.retire_entry(id, true);
        }
    }

    pub(crate) fn is_resident(&self, id: TextureId) -> bool {
        self.entries.get(&id).is_some_and(|entry| {
            entry.owner.is_alive() && (matches!(entry.state, TextureUploadState::Ready(_)) || entry.fallback.is_some())
        })
    }

    pub(crate) fn prepare_terrain_binding(
        &mut self,
        device: &Device,
        region: Region,
        textures: &[Option<TextureHandle>; 4],
        epoch: u64,
    ) -> bool {
        let key = textures.each_ref().map(|texture| {
            let texture = texture.as_ref()?;
            self.request(texture, epoch, Priority::Visible);
            Some(TextureKey { id: texture.id(), sampler: Sampler::default() })
        });
        let revisions = key.map(|key| key.and_then(|key| self.entries.get(&key.id).map(|entry| entry.state_revision)).unwrap_or(0));
        if self.terrain_bindings.get(&region).is_some_and(|binding| binding.key == key && binding.revisions == revisions) {
            return false;
        }
        let views: [TextureView; 4] =
            key.map(|key| key.and_then(|key| self.texture_view(key).cloned()).unwrap_or_else(|| self.terrain_fallback.clone()));
        let mut entries: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(index, view)| BindGroupEntry { binding: index as u32, resource: BindingResource::TextureView(view) })
            .collect();
        entries.push(BindGroupEntry { binding: 4, resource: BindingResource::Sampler(&self.terrain_sampler) });
        entries.push(BindGroupEntry { binding: 5, resource: BindingResource::TextureView(&self.terrain_alpha_ramp_view) });
        entries.push(BindGroupEntry { binding: 6, resource: BindingResource::Sampler(&self.terrain_alpha_ramp_sampler) });
        let binding = device.create_bind_group(&BindGroupDescriptor {
            label: Some("Terrain detail images"),
            layout: &self.terrain_layout,
            entries: &entries,
        });
        self.terrain_bindings.insert(region, TerrainBinding { key, revisions, binding });
        true
    }

    pub(crate) fn prepare_material_binding(&mut self, device: &Device, key: MaterialTextures) {
        let revisions =
            [key.base, key.emissive.key()].map(|key| key.and_then(|key| self.entries.get(&key.id)).map_or(0, |entry| entry.state_revision));
        if self.material_bindings.get(&key).is_some_and(|binding| binding.revisions == revisions) {
            return;
        }
        for settings in key.keys().map(|key| key.sampler) {
            self.samplers.entry(settings).or_insert_with(|| make_sampler(device, settings));
        }
        let base = key.base.and_then(|key| self.texture_view(key)).unwrap_or(&self.fallback_view);
        let emissive = match key.emissive {
            EmissiveImage::Absent => &self.fallback_view,
            EmissiveImage::Pending => &self.pending_view,
            EmissiveImage::Ready(key) => self.texture_view(key).unwrap_or(&self.pending_view),
        };
        let sampler = |key: Option<TextureKey>| key.and_then(|key| self.samplers.get(&key.sampler)).unwrap_or(&self.default_sampler);
        let binding = material_binding(device, &self.layout, [base, emissive], [sampler(key.base), sampler(key.emissive.key())]);
        self.material_bindings.insert(key, MaterialBinding { revisions, binding });
    }

    pub(crate) fn material_binding(&self, key: MaterialTextures) -> &BindGroup {
        self.material_bindings.get(&key).map_or(&self.fallback, |binding| &binding.binding)
    }

    pub(crate) fn retain_material_bindings(&mut self, keys: &HashSet<MaterialTextures>) {
        self.material_bindings.retain(|key, _| keys.contains(key));
    }

    pub(crate) fn terrain_binding(&self, region: Region) -> &BindGroup {
        &self.terrain_bindings.get(&region).expect("terrain binding prepared with its draw").binding
    }

    pub(crate) fn retain_terrain_bindings(&mut self, regions: &HashSet<Region>) {
        self.terrain_bindings.retain(|region, _| regions.contains(region));
    }

    pub(crate) fn take_changed_ids(&mut self) -> HashSet<TextureId> {
        take(&mut self.changed_ids)
    }

    fn texture_view(&self, key: TextureKey) -> Option<&TextureView> {
        let entry = self.entries.get(&key.id)?;
        if !entry.owner.is_alive() {
            return None;
        }
        match &entry.state {
            TextureUploadState::Ready(gpu) => Some(&gpu.view),
            _ => entry.fallback.as_ref().map(|gpu| &gpu.view),
        }
    }

    pub(crate) fn view(&self, key: Option<TextureKey>) -> &TextureView {
        key.and_then(|key| {
            let entry = self.entries.get(&key.id)?;
            let gpu = match &entry.state {
                TextureUploadState::Ready(gpu) => gpu,
                _ => entry.fallback.as_ref()?,
            };
            Some(&gpu.view)
        })
        .unwrap_or(&self.fallback_view)
    }

    pub(crate) fn raw_view(&self, key: Option<TextureKey>) -> &TextureView {
        key.and_then(|key| {
            let entry = self.entries.get(&key.id)?;
            let gpu = match &entry.state {
                TextureUploadState::Ready(gpu) => gpu,
                _ => entry.fallback.as_ref()?,
            };
            Some(&gpu.raw_view)
        })
        .unwrap_or(&self.fallback_raw_view)
    }

    pub(crate) fn view_state(&self, key: Option<TextureKey>) -> Option<TextureViewState> {
        let key = key?;
        Some(self.entries.get(&key.id).map_or(TextureViewState::default(), |entry| TextureViewState {
            revision: entry.revision,
            ready: matches!(&entry.state, TextureUploadState::Ready(_)),
            fallback: entry.fallback.is_some(),
        }))
    }

    pub(crate) fn water_pair_binding(&self, device: &Device, first: Option<TextureKey>, second: Option<TextureKey>) -> BindGroup {
        device.create_bind_group(&BindGroupDescriptor {
            label: Some("Water normals"),
            layout: &self.pair_layout,
            entries: &[
                BindGroupEntry { binding: 0, resource: BindingResource::TextureView(self.raw_view(first)) },
                BindGroupEntry { binding: 1, resource: BindingResource::TextureView(self.raw_view(second)) },
                BindGroupEntry { binding: 2, resource: BindingResource::Sampler(&self.water_sampler) },
            ],
        })
    }

    pub(crate) fn failure(&self) -> Option<Failure> {
        self.entries.values().find_map(|entry| match entry.state {
            TextureUploadState::Failed(failure) => Some(failure),
            _ => None,
        })
    }

    pub(crate) fn count(&self) -> usize {
        self.memory.textures.load(Ordering::Acquire)
    }

    pub(crate) fn bytes(&self) -> usize {
        self.memory.gpu.load(Ordering::Acquire)
    }

    pub(crate) fn soft_cap(&self) -> usize {
        self.soft_cap
    }
    fn changed(&mut self, id: TextureId) {
        self.revision = self.revision.checked_add(1).expect("texture state space exhausted");
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.state_revision = self.revision;
        }
        self.changed_ids.insert(id);
        if self.entries.get(&id).is_some_and(|entry| entry.geometry) {
            self.geometry_revision = self.geometry_revision.checked_add(1).expect("geometry texture state space exhausted");
        }
    }

    pub(crate) fn geometry_state(&self) -> GeometryTextureState {
        GeometryTextureState(self.geometry_revision)
    }
    pub(crate) fn state(&self) -> TextureState {
        TextureState {
            revision: self.revision,
            staging: self.staging_bytes(),
            jobs: self.memory.workers.active_for(WorkerKind::Texture),
            cap: self.soft_cap,
            lifecycle: self.event_revision(),
        }
    }
    pub(crate) fn soft_cap_mib(&self) -> u32 {
        (self.soft_cap / (1024 * 1024)) as u32
    }
    pub(crate) fn set_soft_cap(&mut self, mib: u32) {
        self.soft_cap = (mib as usize).saturating_mul(1024 * 1024);
    }

    pub(crate) fn set_pressure(&mut self, level: Pressure) {
        self.pressure = level;
    }
    pub(crate) fn staging_bytes(&self) -> usize {
        self.memory.staging.load(Ordering::Acquire)
    }

    pub(crate) fn release_resources(&mut self) {
        self.releases();
        self.defer_retired(&self.queue.clone());
    }

    fn defer_retired(&mut self, queue: &Queue) {
        if self.retired.is_empty() {
            return;
        }
        let retired = take(&mut self.retired);
        let bytes = retired.iter().map(|gpu| gpu.charge.bytes).sum::<usize>();
        self.retiring.fetch_add(bytes, Ordering::AcqRel);
        let retiring = self.retiring.clone();
        queue.on_submitted_work_done(move || {
            drop(retired);
            retiring.fetch_sub(bytes, Ordering::AcqRel);
        });
    }

    pub(crate) fn submitted(&mut self, queue: &Queue) {
        for (texture, revision) in self.completed.drain(..) {
            if let Some(texture) = texture.upgrade() {
                texture.uploaded(revision);
            }
        }
        self.defer_retired(queue);
        let staged = take(&mut self.staged);
        let pixels = take(&mut self.pixels);
        queue.on_submitted_work_done(move || {
            drop(staged);
            drop(pixels);
        });
    }
}

impl Drop for Textures {
    fn drop(&mut self) {
        if let Some(due) = self.conversion_failures.flush() {
            due.report();
        }
        for entry in self.entries.values() {
            if let TextureUploadState::Preparing { cancelled, .. } = &entry.state {
                cancelled.store(true, Ordering::Release);
            }
        }
        let mut retired = take(&mut self.retired);
        for (_, entry) in self.entries.drain() {
            if let Some(gpu) = entry.fallback {
                retired.push(gpu);
            }
            match entry.state {
                TextureUploadState::Dormant
                | TextureUploadState::Failed(_)
                | TextureUploadState::Preparing { .. }
                | TextureUploadState::Prepared(_) => {}
                TextureUploadState::Ready(gpu) | TextureUploadState::Uploading { gpu, .. } => retired.push(gpu),
            }
        }
        let staged = take(&mut self.staged);
        let pixels = take(&mut self.pixels);
        self.queue.on_submitted_work_done(move || {
            drop(retired);
            drop(staged);
            drop(pixels);
        });
    }
}

#[derive(Clone, Copy)]
struct TrimCandidate {
    id: TextureId,
    used: u64,
    bytes: usize,
}

fn select_evictions(candidates: &[TrimCandidate], epoch: u64, mut projected: usize, soft_cap: usize, pressure: Pressure) -> Vec<TextureId> {
    let pressure_bound = match pressure {
        Pressure::Normal => 0,
        Pressure::Low => PRESSURE_EVICT_LOW_PER_TURN,
        Pressure::Critical => PRESSURE_EVICT_CRITICAL_PER_TURN,
    };
    if projected <= soft_cap && pressure_bound == 0 {
        return Vec::new();
    }
    let mut unused: Vec<_> = candidates.iter().copied().filter(|candidate| candidate.used != epoch).collect();
    unused.sort_unstable_by_key(|candidate| (candidate.used, candidate.id));
    let mut evicted = Vec::new();
    for candidate in unused {
        let over_cap = projected > soft_cap;
        let under_pressure_turn = evicted.len() < pressure_bound;
        if !over_cap && !under_pressure_turn {
            break;
        }
        evicted.push(candidate.id);
        projected = projected.saturating_sub(candidate.bytes);
    }
    evicted
}

fn mip_count(size: [u32; 2]) -> u32 {
    size[0].max(size[1]).ilog2() + 1
}

fn allocation_bytes(descriptor: &TextureDescriptor<'_>) -> Option<usize> {
    let (block_width, block_height) = descriptor.format.block_dimensions();
    let block_bytes = descriptor.format.block_copy_size(None)? as usize;
    let mut total = 0usize;
    for level in 0..descriptor.mip_level_count {
        let width = descriptor.size.width.checked_shr(level).unwrap_or(0).max(1).div_ceil(block_width) as usize;
        let height = descriptor.size.height.checked_shr(level).unwrap_or(0).max(1).div_ceil(block_height) as usize;
        let depth = if descriptor.dimension == TextureDimension::D3 {
            descriptor.size.depth_or_array_layers.checked_shr(level).unwrap_or(0).max(1)
        } else {
            descriptor.size.depth_or_array_layers
        } as usize;
        let bytes =
            width.checked_mul(height)?.checked_mul(depth)?.checked_mul(block_bytes)?.checked_mul(descriptor.sample_count as usize)?;
        total = total.checked_add(bytes)?;
    }
    Some(total)
}

fn solid_image(device: &Device, queue: &Queue, label: &str, pixel: [u8; 4]) -> Texture {
    let texture = device.create_texture(&TextureDescriptor {
        label: Some(label),
        size: Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8UnormSrgb,
        usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
        view_formats: raw_channel_view_formats(TextureFormat::Rgba8UnormSrgb),
    });
    queue.write_texture(
        texture.as_image_copy(),
        &pixel,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: Some(1) },
        Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
    );
    texture
}

fn material_binding(
    device: &Device,
    layout: &BindGroupLayout,
    [base, emissive]: [&TextureView; 2],
    [base_sampler, emissive_sampler]: [&wgpu::Sampler; 2],
) -> BindGroup {
    device.create_bind_group(&BindGroupDescriptor {
        label: Some("Material images"),
        layout,
        entries: &[
            BindGroupEntry { binding: 0, resource: BindingResource::TextureView(base) },
            BindGroupEntry { binding: 1, resource: BindingResource::Sampler(base_sampler) },
            BindGroupEntry { binding: 2, resource: BindingResource::TextureView(emissive) },
            BindGroupEntry { binding: 3, resource: BindingResource::Sampler(emissive_sampler) },
        ],
    })
}

fn make_sampler(device: &Device, settings: Sampler) -> wgpu::Sampler {
    let address = |wrap| match wrap {
        Wrap::ClampToEdge => AddressMode::ClampToEdge,
        Wrap::MirroredRepeat => AddressMode::MirrorRepeat,
        Wrap::Repeat => AddressMode::Repeat,
    };
    let (min_filter, mipmap_filter, mipmaps) = match settings.min_filter {
        Some(MinFilter::Nearest) => (FilterMode::Nearest, FilterMode::Nearest, false),
        Some(MinFilter::Linear) => (FilterMode::Linear, FilterMode::Nearest, false),
        Some(MinFilter::NearestMipmapNearest) => (FilterMode::Nearest, FilterMode::Nearest, true),
        Some(MinFilter::LinearMipmapNearest) => (FilterMode::Linear, FilterMode::Nearest, true),
        Some(MinFilter::NearestMipmapLinear) => (FilterMode::Nearest, FilterMode::Linear, true),
        Some(MinFilter::LinearMipmapLinear) | None => (FilterMode::Linear, FilterMode::Linear, true),
    };
    device.create_sampler(&SamplerDescriptor {
        address_mode_u: address(settings.wrap_s),
        address_mode_v: address(settings.wrap_t),
        mag_filter: if settings.mag_filter == Some(Filter::Nearest) { FilterMode::Nearest } else { FilterMode::Linear },
        min_filter,
        mipmap_filter: if mipmap_filter == FilterMode::Nearest { MipmapFilterMode::Nearest } else { MipmapFilterMode::Linear },
        lod_max_clamp: if mipmaps { 32.0 } else { 0.0 },
        ..Default::default()
    })
}

#[cfg(test)]
mod fixtures {
    use std::time::Instant;

    use assets::{Budget, Content, Kind, LoadJob, Request, Resource, Status};
    use test_support::texture::{GRAY_ALPHA_J2C, RGBA_J2C};
    use utils::AssetId;
    use uuid::Uuid;

    use super::*;

    pub(super) fn loaded(id: u128, rgba: bool) -> TextureHandle {
        let bytes: &[u8] = if rgba { RGBA_J2C } else { GRAY_ALPHA_J2C };
        loaded_fixture(id, bytes)
    }

    pub(super) fn loaded_fixture(id: u128, bytes: &[u8]) -> TextureHandle {
        let mut store = assets::Store::new(Budget::default());
        let route = store.register_route().unwrap();
        let now = Instant::now();
        let resource = Resource { id: AssetId::new(Uuid::from_u128(id)), kind: Kind::Texture };
        let demand = store.request(route, Request::new(resource), Priority::Visible, now).unwrap();
        let LoadJob::Fetch(job) = store.next_job(now).unwrap() else { panic!("fresh texture request unexpectedly used cached source") };
        let input = job.complete(Ok(bytes.to_vec())).expect("fixture response fits");
        let completion = store.start_decode(input).expect("decode admission").run();
        store.complete(completion, now);
        let Status::Ready(Content::Texture(texture)) = demand.status() else { panic!("fixture must decode") };
        texture
    }

    pub(super) fn descriptor(size: [u32; 2], format: TextureFormat) -> TextureDescriptor<'static> {
        TextureDescriptor {
            label: None,
            size: Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
            mip_level_count: mip_count(size),
            sample_count: 1,
            dimension: TextureDimension::D2,
            format,
            usage: TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,
            view_formats: &[],
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{fixtures::descriptor, *};

    #[test]
    fn descriptor_storage_includes_mips() {
        for (size, levels, bytes) in [([1, 1], 1, 4), ([1, 8], 4, 60), ([7, 3], 3, 100), ([2048, 2048], 12, 22_369_620)] {
            assert_eq!(mip_count(size), levels);
            assert_eq!(allocation_bytes(&descriptor(size, TextureFormat::Rgba8UnormSrgb)), Some(bytes));
        }
        for (format, bytes) in
            [(TextureFormat::Bc1RgbaUnormSrgb, 56), (TextureFormat::Bc3RgbaUnormSrgb, 112), (TextureFormat::Bc7RgbaUnormSrgb, 112)]
        {
            assert_eq!(allocation_bytes(&descriptor([8, 8], format)), Some(bytes), "block-compressed mip tails still occupy whole blocks");
        }
        let mut array = descriptor([8, 8], TextureFormat::Rgba8Unorm);
        array.size.depth_or_array_layers = 3;
        assert_eq!(allocation_bytes(&array), Some(1020));
        array.sample_count = 4;
        assert_eq!(allocation_bytes(&array), Some(4080));
    }

    #[test]
    fn staging_release_restores_admission() {
        let memory = Arc::new(Accounting::default());
        let held = memory.reserve(memory.staging_bytes).unwrap();
        assert!(memory.reserve(1).is_none());
        assert!(memory.reserve(usize::MAX).is_none());
        drop(held);
        assert!(memory.reserve(memory.staging_bytes).is_some());
    }

    #[test]
    fn work_lease_bounded() {
        let memory = Arc::new(Accounting::default());
        let limit = memory.workers.capacity();
        let mut held: Vec<_> = (0..limit).map(|_| memory.work().expect("work slot within limit")).collect();
        assert!(memory.work().is_none());
        held.pop();
        assert!(memory.work().is_some());
    }

    #[test]
    fn pressure_shrinks_and_recovers() {
        let epoch = 100u64;
        let tex_bytes = 4 * 1024 * 1024;
        let soft_cap = 64 * 1024 * 1024;
        let handles: Vec<TextureHandle> = (1..=13).map(|i| fixtures::loaded(i, true)).collect();
        let mut resident: Vec<TrimCandidate> = handles
            .iter()
            .enumerate()
            .map(|(idx, handle)| TrimCandidate { id: handle.id(), used: if idx < 3 { epoch } else { (idx + 1) as u64 }, bytes: tex_bytes })
            .collect();
        let mut pressure = Pressure::Low;
        let admits_background = |p: Pressure, used: usize, cap: usize| p == Pressure::Normal && used + tex_bytes <= cap;
        assert!(!admits_background(pressure, resident.len() * tex_bytes, soft_cap));

        let mut total_evicted = 0;
        let mut previous_bytes = resident.len() * tex_bytes;
        while resident.iter().any(|c| c.used != epoch) {
            let evicted = select_evictions(&resident, epoch, previous_bytes, soft_cap, pressure);
            assert!(!evicted.is_empty() && evicted.len() <= PRESSURE_EVICT_LOW_PER_TURN);
            resident.retain(|c| !evicted.contains(&c.id));
            let current_bytes = resident.len() * tex_bytes;
            assert!(current_bytes < previous_bytes);
            previous_bytes = current_bytes;
            total_evicted += evicted.len();
        }
        assert_eq!(total_evicted, 10);
        assert_eq!(resident.len(), 3, "in-view textures must survive pressure eviction");
        assert!(resident.iter().all(|c| c.used == epoch));
        assert!(select_evictions(&resident, epoch, previous_bytes, soft_cap, Pressure::Critical).is_empty());

        pressure = Pressure::Normal;
        assert!(admits_background(pressure, previous_bytes, soft_cap));
    }
}
