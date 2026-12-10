mod pool;

use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) use pool::{PoolError, PooledTextureId, PooledView, TexturePool};
use profiler::GpuMarker;
use thiserror::Error;

use crate::{
    capture::{CaptureError, CaptureFormat},
    pass::PassEncoder,
    resources::{GraphSnapshotPass, GraphSnapshotTexture},
    timing::FrameQueries,
};

pub const MAX_PASSES: usize = 256;
pub const MAX_TEXTURES: usize = 1024;

static NEXT_GRAPH: AtomicU32 = AtomicU32::new(1);

type RecordRender<'a> = Box<dyn FnOnce(&mut PassEncoder<'_>, &PassResources<'_>) + 'a>;
type RecordCompute<'a> = Box<dyn FnOnce(&mut wgpu::ComputePass<'_>, &PassResources<'_>) + 'a>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureDesc {
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    pub samples: u32,
    pub mips: u32,
    pub layers: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TextureId {
    graph: u32,
    index: u32,
}

#[derive(Debug, Clone, Copy)]
pub enum ColorLoad {
    Clear(wgpu::Color),
    Load,
}

#[derive(Debug, Clone, Copy)]
pub struct ColorTarget {
    pub texture: TextureId,
    pub load: ColorLoad,
}

#[derive(Debug, Clone, Copy)]
pub enum DepthLoad {
    Clear(f32),
    Load,
}

#[derive(Debug, Clone, Copy)]
pub struct DepthTarget {
    pub texture: TextureId,
    pub load: DepthLoad,
    pub layer: u32,
}

#[derive(Debug, Clone, Copy)]
pub struct RenderPassDesc<'d> {
    pub marker: GpuMarker,
    pub color: &'d [ColorTarget],
    pub depth: Option<DepthTarget>,
    pub reads: &'d [TextureId],
}

#[derive(Debug, Clone, Copy)]
pub struct ComputePassDesc<'d> {
    pub marker: GpuMarker,
    pub reads: &'d [TextureId],
    pub writes: &'d [TextureId],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphLimits {
    pub max_dimension: u32,
    pub max_array_layers: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GraphError {
    #[error("the graph has more than {MAX_PASSES} passes")]
    TooManyPasses,
    #[error("the graph has more than {MAX_TEXTURES} textures")]
    TooManyTextures,
    #[error("the graph has more than one output")]
    SecondOutput,
    #[error("texture {texture} has an unsupported description")]
    Unsupported { texture: &'static str },
    #[error("pass {pass} uses a texture from another graph")]
    ForeignTexture { pass: &'static str },
    #[error("pass {pass} reads {texture} before anything writes to it")]
    ReadBeforeWrite { pass: &'static str, texture: &'static str },
    #[error("pass {pass} uses {texture} as an input and an output")]
    ReadAndWrite { pass: &'static str, texture: &'static str },
    #[error("pass {pass} uses {texture} as a target twice")]
    DuplicateTarget { pass: &'static str, texture: &'static str },
    #[error("pass {pass} uses {texture} in a way its format or samples don't allow")]
    WrongUse { pass: &'static str, texture: &'static str },
    #[error("pass {pass} has targets of different sizes or sample counts")]
    MismatchedTargets { pass: &'static str },
    #[error("pass {pass} has no targets")]
    NoTargets { pass: &'static str },
}

pub struct PassResources<'r> {
    pub device: &'r wgpu::Device,
    views: &'r [Option<wgpu::TextureView>],
    textures: &'r [Option<wgpu::Texture>],
    graph: u32,
}

impl PassResources<'_> {
    #[must_use]
    pub fn view(&self, texture: TextureId) -> Option<&wgpu::TextureView> {
        if texture.graph != self.graph {
            return None;
        }
        self.views.get(texture.index as usize)?.as_ref()
    }

    #[must_use]
    pub fn texture(&self, texture: TextureId) -> Option<&wgpu::Texture> {
        if texture.graph != self.graph {
            return None;
        }
        self.textures.get(texture.index as usize)?.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlotDesc {
    pub desc: TextureDesc,
    pub usage: wgpu::TextureUsages,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    slots: Vec<SlotDesc>,
    texture_slots: Vec<Option<usize>>,
    lifetimes: Vec<Option<(usize, usize)>>,
    last_writes: Vec<Option<usize>>,
}

impl Plan {
    #[must_use]
    pub fn slots(&self) -> &[SlotDesc] {
        &self.slots
    }

    #[must_use]
    pub fn slot(&self, texture: TextureId) -> Option<usize> {
        self.texture_slots.get(texture.index as usize).copied().flatten()
    }

    #[must_use]
    pub fn lifetime(&self, texture: TextureId) -> Option<(usize, usize)> {
        self.lifetimes.get(texture.index as usize).copied().flatten()
    }

    #[must_use]
    pub fn last_write(&self, texture: TextureId) -> Option<usize> {
        self.last_writes.get(texture.index as usize).copied().flatten()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ResolvedCaptureTarget {
    pub(crate) texture_index: usize,
    pub(crate) last_write_pass: usize,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) format: CaptureFormat,
}

pub(crate) struct CaptureCopy<'b> {
    pub(crate) texture_index: usize,
    pub(crate) last_write_pass: usize,
    pub(crate) buffer: &'b wgpu::Buffer,
    pub(crate) bytes_per_row: u32,
    pub(crate) rows_per_image: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextureKind {
    Temporary,
    Output,
}

#[derive(Debug, Clone, Copy)]
struct TextureNode {
    name: &'static str,
    desc: TextureDesc,
    kind: TextureKind,
}

enum PassKind<'a> {
    Render { color: Vec<ColorTarget>, depth: Option<DepthTarget>, record: RecordRender<'a> },
    Compute { writes: Vec<TextureId>, record: RecordCompute<'a> },
}

struct PassNode<'a> {
    marker: GpuMarker,
    level: u8,
    reads: Vec<TextureId>,
    kind: PassKind<'a>,
}

struct GroupNode {
    name: &'static str,
    level: u8,
    first: usize,
    end: usize,
}

struct Analysis {
    usage: Vec<wgpu::TextureUsages>,
    lifetimes: Vec<Option<(usize, usize)>>,
    last_writes: Vec<Option<usize>>,
}

pub struct Graph<'a> {
    id: u32,
    limits: GraphLimits,
    textures: Vec<TextureNode>,
    passes: Vec<PassNode<'a>>,
    groups: Vec<GroupNode>,
    level: u8,
    output: Option<TextureId>,
    error: Option<GraphError>,
}

impl<'a> Graph<'a> {
    pub fn new(limits: GraphLimits) -> Self {
        Self {
            id: NEXT_GRAPH.fetch_add(1, Ordering::Relaxed),
            limits,
            textures: Vec::new(),
            passes: Vec::new(),
            groups: Vec::new(),
            level: 0,
            output: None,
            error: None,
        }
    }

    pub fn texture(&mut self, name: &'static str, desc: TextureDesc) -> TextureId {
        self.add_texture(TextureNode { name, desc, kind: TextureKind::Temporary })
    }

    pub fn output(&mut self, name: &'static str, desc: TextureDesc) -> TextureId {
        if self.output.is_some() {
            self.fail(GraphError::SecondOutput);
        }
        let id = self.add_texture(TextureNode { name, desc, kind: TextureKind::Output });
        self.output = Some(id);
        id
    }

    pub fn render(
        &mut self,
        desc: RenderPassDesc<'_>,
        record: impl FnOnce(&mut PassEncoder<'_>, &PassResources<'_>) + 'a,
    ) {
        if self.passes.len() >= MAX_PASSES {
            self.fail(GraphError::TooManyPasses);
            return;
        }
        self.passes.push(PassNode {
            marker: desc.marker,
            level: self.level,
            reads: desc.reads.to_vec(),
            kind: PassKind::Render {
                color: desc.color.to_vec(),
                depth: desc.depth,
                record: Box::new(record),
            },
        });
    }

    pub fn compute(
        &mut self,
        desc: ComputePassDesc<'_>,
        record: impl FnOnce(&mut wgpu::ComputePass<'_>, &PassResources<'_>) + 'a,
    ) {
        if self.passes.len() >= MAX_PASSES {
            self.fail(GraphError::TooManyPasses);
            return;
        }
        self.passes.push(PassNode {
            marker: desc.marker,
            level: self.level,
            reads: desc.reads.to_vec(),
            kind: PassKind::Compute { writes: desc.writes.to_vec(), record: Box::new(record) },
        });
    }

    pub fn group(&mut self, name: &'static str, build: impl FnOnce(&mut Self)) {
        let first = self.passes.len();
        let level = self.level;
        self.level = level.saturating_add(1);
        build(self);
        self.level = level;
        let end = self.passes.len();
        if end > first {
            self.groups.push(GroupNode { name, level, first, end });
        }
    }

    pub fn plan(&self) -> Result<Plan, GraphError> {
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        for texture in &self.textures {
            if !self.supported(&texture.desc) {
                return Err(GraphError::Unsupported { texture: texture.name });
            }
        }
        let analysis = self.analyze_passes()?;
        let (slots, texture_slots) = assign_slots(&self.textures, &analysis);
        Ok(Plan {
            slots,
            texture_slots,
            lifetimes: analysis.lifetimes,
            last_writes: analysis.last_writes,
        })
    }

    pub(crate) fn capture_target(
        &self,
        plan: &Plan,
        name: &str,
    ) -> Result<ResolvedCaptureTarget, CaptureError> {
        let Some((texture_index, node)) =
            self.textures.iter().enumerate().find(|(_, node)| node.name == name)
        else {
            return Err(CaptureError::UnknownTexture { name: name.to_owned() });
        };
        if node.kind != TextureKind::Temporary
            || node.desc.samples != 1
            || node.desc.mips != 1
            || node.desc.layers != 1
        {
            return Err(CaptureError::NotCopyable { name: node.name });
        }
        let Some(last_write_pass) = plan.last_writes.get(texture_index).copied().flatten() else {
            return Err(CaptureError::NotCopyable { name: node.name });
        };
        if plan.texture_slots.get(texture_index).copied().flatten().is_none() {
            return Err(CaptureError::NotCopyable { name: node.name });
        }
        let Some(format) = CaptureFormat::from_wgpu(node.desc.format) else {
            return Err(CaptureError::UnsupportedFormat {
                name: node.name,
                format: node.desc.format,
            });
        };
        Ok(ResolvedCaptureTarget {
            texture_index,
            last_write_pass,
            width: node.desc.width,
            height: node.desc.height,
            format,
        })
    }

    pub(crate) fn describe(
        &self,
        plan: &Plan,
    ) -> (Vec<GraphSnapshotTexture>, Vec<GraphSnapshotPass>) {
        let textures = self
            .textures
            .iter()
            .enumerate()
            .map(|(index, node)| GraphSnapshotTexture {
                name: node.name,
                width: node.desc.width,
                height: node.desc.height,
                format: node.desc.format,
                samples: node.desc.samples,
                mips: node.desc.mips,
                slot: plan.texture_slots.get(index).copied().flatten(),
                copyable: node.kind == TextureKind::Temporary
                    && node.desc.samples == 1
                    && node.desc.mips == 1
                    && node.desc.layers == 1,
            })
            .collect();
        let name_of = |id: TextureId| {
            self.textures.get(id.index as usize).map_or("unknown", |texture| texture.name)
        };
        let passes = self
            .passes
            .iter()
            .map(|pass| {
                let writes = match &pass.kind {
                    PassKind::Render { color, depth, .. } => {
                        let mut writes: Vec<&'static str> =
                            color.iter().map(|target| name_of(target.texture)).collect();
                        if let Some(depth) = depth {
                            writes.push(name_of(depth.texture));
                        }
                        writes
                    }
                    PassKind::Compute { writes, .. } => {
                        writes.iter().map(|&id| name_of(id)).collect()
                    }
                };
                let reads = pass.reads.iter().map(|&id| name_of(id)).collect();
                GraphSnapshotPass {
                    name: pass.marker.name,
                    category: pass.marker.category,
                    reads,
                    writes,
                }
            })
            .collect();
        (textures, passes)
    }

    pub(crate) fn record(
        self,
        plan: &Plan,
        device: &wgpu::Device,
        encoder: &mut wgpu::CommandEncoder,
        slot_views: &[PooledView],
        output: &wgpu::TextureView,
        mut queries: Option<&mut FrameQueries>,
        capture: Option<CaptureCopy<'_>>,
    ) {
        let views: Vec<Option<wgpu::TextureView>> = (0..self.textures.len())
            .map(|index| match self.textures[index].kind {
                TextureKind::Output => Some(output.clone()),
                TextureKind::Temporary => plan.texture_slots[index]
                    .and_then(|slot| slot_views.get(slot))
                    .map(|pooled| pooled.view.clone()),
            })
            .collect();
        let textures: Vec<Option<wgpu::Texture>> = (0..self.textures.len())
            .map(|index| match self.textures[index].kind {
                TextureKind::Output => None,
                TextureKind::Temporary => plan.texture_slots[index]
                    .and_then(|slot| slot_views.get(slot))
                    .map(|pooled| pooled.texture.clone()),
            })
            .collect();
        let resources =
            PassResources { device, views: &views, textures: &textures, graph: self.id };
        let mut groups = self.groups;
        groups.sort_by_key(|group| (group.first, group.level));
        let mut open: Vec<usize> = Vec::new();
        let mut next_group = groups.iter().peekable();
        for (index, pass) in self.passes.into_iter().enumerate() {
            while open.last().is_some_and(|&end| end <= index) {
                open.pop();
                encoder.pop_debug_group();
            }
            while let Some(group) = next_group.next_if(|group| group.first == index) {
                encoder.push_debug_group(group.name);
                open.push(group.end);
                if let Some(queries) = queries.as_deref_mut() {
                    queries.group(group.name, group.level);
                }
            }
            match pass.kind {
                PassKind::Render { color, depth, record } => {
                    let color: Vec<Option<wgpu::RenderPassColorAttachment<'_>>> =
                        color.iter().map(|target| color_attachment(target, &resources)).collect();
                    let depth_layer_view = depth.and_then(|target| {
                        let desc = self.textures.get(target.texture.index as usize)?.desc;
                        if target.layer > 0 || desc.layers > 1 {
                            let texture = resources.texture(target.texture)?;
                            Some(texture.create_view(&wgpu::TextureViewDescriptor {
                                dimension: Some(wgpu::TextureViewDimension::D2),
                                base_array_layer: target.layer,
                                array_layer_count: Some(1),
                                base_mip_level: 0,
                                mip_level_count: Some(1),
                                ..wgpu::TextureViewDescriptor::default()
                            }))
                        } else {
                            None
                        }
                    });
                    let depth = depth.and_then(|target| {
                        let view = match &depth_layer_view {
                            Some(view) => view,
                            None => resources.view(target.texture)?,
                        };
                        Some(depth_attachment(target, view))
                    });
                    let timestamp_writes = queries
                        .as_deref_mut()
                        .and_then(|queries| queries.pass(pass.marker, pass.level));
                    let timed = timestamp_writes.is_some();
                    let render_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some(pass.marker.name),
                        color_attachments: &color,
                        depth_stencil_attachment: depth,
                        timestamp_writes,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    let mut pass_encoder = PassEncoder::new(render_pass);
                    record(&mut pass_encoder, &resources);
                    let stats = pass_encoder.finish();
                    if timed && let Some(queries) = queries.as_deref_mut() {
                        queries.stats(stats);
                    }
                }
                PassKind::Compute { record, .. } => {
                    let timestamp_writes = queries
                        .as_deref_mut()
                        .and_then(|queries| queries.pass(pass.marker, pass.level))
                        .map(|writes| wgpu::ComputePassTimestampWrites {
                            query_set: writes.query_set,
                            beginning_of_pass_write_index: writes.beginning_of_pass_write_index,
                            end_of_pass_write_index: writes.end_of_pass_write_index,
                        });
                    {
                        let mut compute_pass =
                            encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                                label: Some(pass.marker.name),
                                timestamp_writes,
                            });
                        record(&mut compute_pass, &resources);
                    }
                }
            }
            if let Some(copy) = &capture
                && copy.last_write_pass == index
                && let Some(slot) = plan.texture_slots.get(copy.texture_index).copied().flatten()
                && let Some(pooled) = slot_views.get(slot)
            {
                let aspect =
                    if self.textures[copy.texture_index].desc.format.is_depth_stencil_format() {
                        wgpu::TextureAspect::DepthOnly
                    } else {
                        wgpu::TextureAspect::All
                    };
                encoder.copy_texture_to_buffer(
                    wgpu::TexelCopyTextureInfo {
                        texture: &pooled.texture,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect,
                    },
                    wgpu::TexelCopyBufferInfo {
                        buffer: copy.buffer,
                        layout: wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(copy.bytes_per_row),
                            rows_per_image: Some(copy.rows_per_image),
                        },
                    },
                    wgpu::Extent3d {
                        width: copy.width,
                        height: copy.height,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
        for _ in open {
            encoder.pop_debug_group();
        }
    }

    fn analyze_passes(&self) -> Result<Analysis, GraphError> {
        let count = self.textures.len();
        let mut written = vec![false; count];
        let mut usage = vec![wgpu::TextureUsages::empty(); count];
        let mut lifetimes: Vec<Option<(usize, usize)>> = vec![None; count];
        let mut last_writes: Vec<Option<usize>> = vec![None; count];
        for (index, pass) in self.passes.iter().enumerate() {
            match &pass.kind {
                PassKind::Render { color, depth, .. } => {
                    let targets =
                        self.check_render_pass(pass.marker.name, color, *depth, &pass.reads)?;
                    for &read in &pass.reads {
                        let texture = self.node(read);
                        if !written[read.index as usize] {
                            return Err(GraphError::ReadBeforeWrite {
                                pass: pass.marker.name,
                                texture: texture.name,
                            });
                        }
                        if targets.contains(&read.index) {
                            return Err(GraphError::ReadAndWrite {
                                pass: pass.marker.name,
                                texture: texture.name,
                            });
                        }
                        if texture.desc.samples != 1 {
                            return Err(GraphError::WrongUse {
                                pass: pass.marker.name,
                                texture: texture.name,
                            });
                        }
                        usage[read.index as usize] |= wgpu::TextureUsages::TEXTURE_BINDING;
                        extend(&mut lifetimes[read.index as usize], index);
                    }
                    let loads = color
                        .iter()
                        .filter(|target| matches!(target.load, ColorLoad::Load))
                        .map(|target| target.texture)
                        .chain(
                            depth
                                .filter(|depth| matches!(depth.load, DepthLoad::Load))
                                .map(|depth| depth.texture),
                        );
                    for loaded in loads {
                        if !written[loaded.index as usize] {
                            return Err(GraphError::ReadBeforeWrite {
                                pass: pass.marker.name,
                                texture: self.node(loaded).name,
                            });
                        }
                    }
                    for &target in &targets {
                        written[target as usize] = true;
                        usage[target as usize] |= wgpu::TextureUsages::RENDER_ATTACHMENT;
                        extend(&mut lifetimes[target as usize], index);
                        last_writes[target as usize] = Some(index);
                    }
                }
                PassKind::Compute { writes, .. } => {
                    let targets = self.check_compute_pass(pass.marker.name, writes, &pass.reads)?;
                    for &read in &pass.reads {
                        let texture = self.node(read);
                        if !written[read.index as usize] {
                            return Err(GraphError::ReadBeforeWrite {
                                pass: pass.marker.name,
                                texture: texture.name,
                            });
                        }
                        if targets.contains(&read.index) {
                            return Err(GraphError::ReadAndWrite {
                                pass: pass.marker.name,
                                texture: texture.name,
                            });
                        }
                        usage[read.index as usize] |= wgpu::TextureUsages::TEXTURE_BINDING;
                        extend(&mut lifetimes[read.index as usize], index);
                    }
                    for &target in &targets {
                        written[target as usize] = true;
                        usage[target as usize] |= wgpu::TextureUsages::STORAGE_BINDING;
                        extend(&mut lifetimes[target as usize], index);
                        last_writes[target as usize] = Some(index);
                    }
                }
            }
        }
        Ok(Analysis { usage, lifetimes, last_writes })
    }

    fn add_texture(&mut self, node: TextureNode) -> TextureId {
        if self.textures.len() >= MAX_TEXTURES {
            self.fail(GraphError::TooManyTextures);
        }
        let index = u32::try_from(self.textures.len()).unwrap_or(u32::MAX);
        if self.error.is_none() {
            self.textures.push(node);
        }
        TextureId { graph: self.id, index }
    }

    fn fail(&mut self, error: GraphError) {
        if self.error.is_none() {
            self.error = Some(error);
        }
    }

    fn node(&self, texture: TextureId) -> &TextureNode {
        &self.textures[texture.index as usize]
    }

    fn owns(&self, texture: TextureId) -> bool {
        texture.graph == self.id && (texture.index as usize) < self.textures.len()
    }

    fn supported(&self, desc: &TextureDesc) -> bool {
        let max = self.limits.max_dimension;
        (1..=max).contains(&desc.width)
            && (1..=max).contains(&desc.height)
            && (1..=self.limits.max_array_layers).contains(&desc.layers)
            && desc.mips >= 1
            && desc.mips <= max_mip_levels(desc.width, desc.height)
            && (desc.samples == 1 || (desc.samples == 4 && desc.mips == 1 && desc.layers == 1))
    }

    fn check_render_pass(
        &self,
        pass_name: &'static str,
        color: &[ColorTarget],
        depth: Option<DepthTarget>,
        reads: &[TextureId],
    ) -> Result<Vec<u32>, GraphError> {
        let ids = color
            .iter()
            .map(|target| target.texture)
            .chain(depth.map(|depth| depth.texture))
            .chain(reads.iter().copied());
        for id in ids {
            if !self.owns(id) {
                return Err(GraphError::ForeignTexture { pass: pass_name });
            }
        }
        let mut targets: Vec<u32> = Vec::with_capacity(color.len() + 1);
        for target in color {
            let texture = self.node(target.texture);
            if texture.desc.format.is_depth_stencil_format() {
                return Err(GraphError::WrongUse { pass: pass_name, texture: texture.name });
            }
            if targets.contains(&target.texture.index) {
                return Err(GraphError::DuplicateTarget { pass: pass_name, texture: texture.name });
            }
            targets.push(target.texture.index);
        }
        if let Some(depth) = depth {
            let texture = self.node(depth.texture);
            if !texture.desc.format.is_depth_stencil_format() || depth.layer >= texture.desc.layers
            {
                return Err(GraphError::WrongUse { pass: pass_name, texture: texture.name });
            }
            if targets.contains(&depth.texture.index) {
                return Err(GraphError::DuplicateTarget { pass: pass_name, texture: texture.name });
            }
            targets.push(depth.texture.index);
        }
        let mut shapes = targets.iter().map(|&index| {
            let desc = self.textures[index as usize].desc;
            (desc.width, desc.height, desc.samples)
        });
        let Some(first) = shapes.next() else {
            return Err(GraphError::NoTargets { pass: pass_name });
        };
        if shapes.any(|shape| shape != first) {
            return Err(GraphError::MismatchedTargets { pass: pass_name });
        }
        Ok(targets)
    }

    fn check_compute_pass(
        &self,
        pass_name: &'static str,
        writes: &[TextureId],
        reads: &[TextureId],
    ) -> Result<Vec<u32>, GraphError> {
        for &id in writes.iter().chain(reads.iter()) {
            if !self.owns(id) {
                return Err(GraphError::ForeignTexture { pass: pass_name });
            }
        }
        let mut targets: Vec<u32> = Vec::with_capacity(writes.len());
        for &id in writes {
            let texture = self.node(id);
            if texture.kind != TextureKind::Temporary
                || texture.desc.samples != 1
                || texture.desc.format.is_depth_stencil_format()
            {
                return Err(GraphError::WrongUse { pass: pass_name, texture: texture.name });
            }
            if targets.contains(&id.index) {
                return Err(GraphError::DuplicateTarget { pass: pass_name, texture: texture.name });
            }
            targets.push(id.index);
        }
        Ok(targets)
    }
}

fn assign_slots(
    textures: &[TextureNode],
    analysis: &Analysis,
) -> (Vec<SlotDesc>, Vec<Option<usize>>) {
    let mut slots: Vec<SlotDesc> = Vec::new();
    let mut slot_free_after: Vec<usize> = Vec::new();
    let mut texture_slots = vec![None; textures.len()];
    let mut order: Vec<usize> = (0..textures.len())
        .filter(|&index| {
            textures[index].kind == TextureKind::Temporary && analysis.lifetimes[index].is_some()
        })
        .collect();
    order.sort_by_key(|&index| analysis.lifetimes[index].map(|(first, _)| first));
    for index in order {
        let Some((first, last)) = analysis.lifetimes[index] else {
            continue;
        };
        let wanted = SlotDesc { desc: textures[index].desc, usage: analysis.usage[index] };
        let reuse =
            (0..slots.len()).find(|&slot| slots[slot] == wanted && slot_free_after[slot] < first);
        let slot = match reuse {
            Some(slot) => slot,
            None => {
                slots.push(wanted);
                slot_free_after.push(last);
                slots.len() - 1
            }
        };
        slot_free_after[slot] = last;
        texture_slots[index] = Some(slot);
    }
    (slots, texture_slots)
}

fn color_attachment<'r>(
    target: &ColorTarget,
    resources: &'r PassResources<'r>,
) -> Option<wgpu::RenderPassColorAttachment<'r>> {
    let view = resources.view(target.texture)?;
    Some(wgpu::RenderPassColorAttachment {
        view,
        depth_slice: None,
        resolve_target: None,
        ops: wgpu::Operations {
            load: match target.load {
                ColorLoad::Clear(color) => wgpu::LoadOp::Clear(color),
                ColorLoad::Load => wgpu::LoadOp::Load,
            },
            store: wgpu::StoreOp::Store,
        },
    })
}

fn depth_attachment<'r>(
    target: DepthTarget,
    view: &'r wgpu::TextureView,
) -> wgpu::RenderPassDepthStencilAttachment<'r> {
    wgpu::RenderPassDepthStencilAttachment {
        view,
        depth_ops: Some(wgpu::Operations {
            load: match target.load {
                DepthLoad::Clear(value) => wgpu::LoadOp::Clear(value),
                DepthLoad::Load => wgpu::LoadOp::Load,
            },
            store: wgpu::StoreOp::Store,
        }),
        stencil_ops: None,
    }
}

fn max_mip_levels(width: u32, height: u32) -> u32 {
    u32::BITS - width.max(height).leading_zeros()
}

fn extend(lifetime: &mut Option<(usize, usize)>, pass: usize) {
    *lifetime = Some(match *lifetime {
        Some((first, _)) => (first, pass),
        None => (pass, pass),
    });
}

#[cfg(test)]
mod tests;
