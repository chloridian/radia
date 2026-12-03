use egui::Color32;
use profiler::{Category, GpuCategory};

pub const GUIDE: Color32 = Color32::from_rgba_premultiplied(0x4D, 0x4D, 0x4D, 0x4D);
pub const GRID: Color32 = Color32::from_rgba_premultiplied(0x08, 0x08, 0x08, 0x08);
pub const FRAME_BOUNDARY: Color32 = Color32::from_rgba_premultiplied(0x1F, 0x1F, 0x1F, 0x1F);
pub const WAITING: Color32 = Color32::from_rgba_premultiplied(0x0A, 0x0A, 0x0A, 0x0A);
pub const TAG: Color32 = Color32::from_rgba_premultiplied(0x1D, 0x1D, 0x1D, 0xD9);
pub const BLOCK_TEXT: Color32 = Color32::from_rgb(0x0B, 0x0B, 0x0B);

pub const CAT_RENDERING: Color32 = Color32::from_rgb(0x6F, 0xA8, 0xDC);
pub const CAT_SCRIPTS: Color32 = Color32::from_rgb(0xE0, 0xC1, 0x5A);
pub const CAT_STREAMING: Color32 = Color32::from_rgb(0x6F, 0xBF, 0x8E);
pub const CAT_NETWORKING: Color32 = Color32::from_rgb(0xE0, 0x7B, 0x8B);
pub const CAT_UI: Color32 = Color32::from_rgb(0xB2, 0x8D, 0xDB);
pub const CAT_OTHERS: Color32 = Color32::from_rgb(0x80, 0x84, 0x8D);

pub const GPU_OPAQUE: Color32 = Color32::from_rgb(0x6F, 0xA8, 0xDC);
pub const GPU_TRANSPARENT: Color32 = Color32::from_rgb(0x5E, 0xC4, 0xC0);
pub const GPU_SHADOWS: Color32 = Color32::from_rgb(0x8F, 0x9B, 0xD9);
pub const GPU_GI: Color32 = Color32::from_rgb(0xE3, 0x9B, 0x5B);
pub const GPU_POST: Color32 = Color32::from_rgb(0xD9, 0x7F, 0xA6);
pub const GPU_UI: Color32 = Color32::from_rgb(0xB2, 0x8D, 0xDB);
pub const GPU_OTHERS: Color32 = Color32::from_rgb(0x80, 0x84, 0x8D);

pub const MEM_GPU: Color32 = Color32::from_rgb(0x6F, 0xA8, 0xDC);
pub const MEM_PROCESS: Color32 = Color32::from_rgb(0xE5, 0x60, 0x5A);
pub const MEM_TEXTURE: Color32 = Color32::from_rgb(0xA0, 0x86, 0x56);

pub fn category(category: Category) -> Color32 {
    match category {
        Category::Rendering => CAT_RENDERING,
        Category::Scripts => CAT_SCRIPTS,
        Category::Streaming => CAT_STREAMING,
        Category::Networking => CAT_NETWORKING,
        Category::Ui => CAT_UI,
        Category::Others => CAT_OTHERS,
    }
}

pub fn gpu_category(category: GpuCategory) -> Color32 {
    match category {
        GpuCategory::Opaque => GPU_OPAQUE,
        GpuCategory::Transparent => GPU_TRANSPARENT,
        GpuCategory::ShadowsAndDepth => GPU_SHADOWS,
        GpuCategory::GlobalIllumination => GPU_GI,
        GpuCategory::PostProcessing => GPU_POST,
        GpuCategory::Ui => GPU_UI,
        GpuCategory::Others => GPU_OTHERS,
    }
}
