use std::sync::Arc;

use profiler::{GpuCategory, Vram};

use crate::memory::MemoryCategory;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GraphTextureInfo {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    pub samples: u32,
    pub mips: u32,
    pub slot: Option<usize>,
    pub copyable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GraphPassInfo {
    pub name: &'static str,
    pub category: GpuCategory,
    pub reads: Vec<&'static str>,
    pub writes: Vec<&'static str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GraphSnapshot {
    pub textures: Vec<GraphTextureInfo>,
    pub passes: Vec<GraphPassInfo>,
    pub pipelines: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CategoryUsage {
    pub category: MemoryCategory,
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemorySnapshot {
    pub total_bytes: u64,
    pub limit_bytes: u64,
    pub categories: [CategoryUsage; MemoryCategory::ALL.len()],
    pub pooled_textures: usize,
    pub vram: Vram,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResourcesSnapshot {
    pub graph: Arc<GraphSnapshot>,
    pub memory: MemorySnapshot,
}
