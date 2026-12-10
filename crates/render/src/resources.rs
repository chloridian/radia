use std::sync::Arc;

use profiler::{GpuCategory, Vram};

use crate::memory::MemoryCategory;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphSnapshotTexture {
    pub name: &'static str,
    pub width: u32,
    pub height: u32,
    pub format: wgpu::TextureFormat,
    pub samples: u32,
    pub mips: u32,
    pub slot: Option<usize>,
    pub copyable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GraphSnapshotPass {
    pub name: &'static str,
    pub category: GpuCategory,
    pub reads: Vec<&'static str>,
    pub writes: Vec<&'static str>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GraphSnapshot {
    pub textures: Vec<GraphSnapshotTexture>,
    pub passes: Vec<GraphSnapshotPass>,
    pub pipelines: Vec<&'static str>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CategoryUsage {
    pub category: MemoryCategory,
    pub used_bytes: u64,
    pub limit_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemorySnapshot {
    pub total_bytes: u64,
    pub limit_bytes: u64,
    pub categories: [CategoryUsage; MemoryCategory::ALL.len()],
    pub pooled_textures: usize,
    pub vram: Vram,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourcesSnapshot {
    pub graph: Arc<GraphSnapshot>,
    pub memory: MemorySnapshot,
}
