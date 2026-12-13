mod color;
mod compress;
mod decode;
mod filter;
mod normal;
mod occlusion;
mod payload;
mod roughness;
mod size;

pub use color::process_base_color;
pub use compress::compress;
pub use decode::{DecodedImage, ImageHeader, SampleDepth, decode_png, read_header};
pub use normal::{NormalLengths, ProcessedNormal, process_normal};
pub use occlusion::process_occlusion;
pub use payload::TexturePayloadError;
pub use roughness::{Bake, Channel, ChannelSource, process_roughness_metallic};
pub(crate) use size::level0_size;
use thiserror::Error;

pub const TEXTURE_IMPORTER_VERSION: u32 = 1;
const MAX_SOURCE_SIDE: u32 = 16384;
const MAX_SIDE: u32 = 2048;
const BLOCK: u32 = 4;
const LANCZOS_LOBES: f64 = 3.0;
const MAX_ADDED_ALPHA_SQUARED: f32 = 0.18;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextureKind {
    BaseColor,
    Normal,
    RoughnessMetallic,
    Occlusion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TexelFormat {
    Rgba8Srgb,
    Rg8,
    R8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipLevel {
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipChain {
    pub format: TexelFormat,
    pub levels: Vec<MipLevel>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockFormat {
    Bc7Srgb,
    Bc5,
    Bc4,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledLevel {
    pub width: u32,
    pub height: u32,
    pub blocks: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledTexture {
    pub format: BlockFormat,
    pub levels: Vec<CompiledLevel>,
}

#[derive(Debug, Error)]
pub enum TextureError {
    #[error("PNG decoding failed: {0}")]
    Decode(String),
    #[error("texture dimensions {width}x{height} are invalid or exceed {MAX_SOURCE_SIDE}")]
    TooLarge { width: u32, height: u32 },
    #[error("decoded texture requires {needed} bytes, exceeding limit of {limit} bytes")]
    OverLimit { needed: u64, limit: u64 },
    #[error("normal map requires at least 3 channels, got {channels}")]
    NormalChannels { channels: u8 },
    #[error(
        "roughness size {}x{} does not match metallic size {}x{}",
        roughness.0,
        roughness.1,
        metallic.0,
        metallic.1
    )]
    ChannelSizes { roughness: (u32, u32), metallic: (u32, u32) },
    #[error("the mip chain doesn't follow the size rule or its byte counts are wrong")]
    InvalidChain,
    #[error("the texture import was canceled")]
    Canceled,
}

#[must_use]
pub fn peak_bytes(kind: TextureKind, sources: &[ImageHeader]) -> u64 {
    let Some(&primary) = sources.first() else {
        return 0;
    };
    let decoded: u64 = sources.iter().fold(0u64, |acc, h| acc.saturating_add(h.byte_len()));
    let (channels, out_bpp, has_lengths): (u64, u64, bool) = match kind {
        TextureKind::BaseColor => (4, 4, false),
        TextureKind::Normal => (3, 2, true),
        TextureKind::RoughnessMetallic => (2, 2, false),
        TextureKind::Occlusion => (1, 1, false),
    };
    let levels = size::mip_sizes(primary.width, primary.height);
    let (l0_w, l0_h) = levels[0];
    let l0_texels = u64::from(l0_w).saturating_mul(u64::from(l0_h));
    let l0_plane = l0_texels.saturating_mul(channels).saturating_mul(4);
    let l0_inter = if l0_w == primary.width && l0_h == primary.height {
        0
    } else {
        u64::from(l0_w)
            .saturating_mul(u64::from(primary.height))
            .saturating_mul(channels)
            .saturating_mul(4)
    };
    let weight_tables = u64::from(l0_w.max(l0_h)).saturating_mul(128);
    let total_texels: u64 = levels
        .iter()
        .fold(0u64, |acc, &(w, h)| acc.saturating_add(u64::from(w).saturating_mul(u64::from(h))));
    let chain_bytes = total_texels.saturating_mul(out_bpp);
    let lengths_bytes = if has_lengths { total_texels.saturating_mul(4) } else { 0 };
    let (l1_inter, l1_plane) = if let Some(&(l1_w, l1_h)) = levels.get(1) {
        let inter = u64::from(l1_w)
            .saturating_mul(u64::from(l0_h))
            .saturating_mul(channels)
            .saturating_mul(4);
        let plane = u64::from(l1_w)
            .saturating_mul(u64::from(l1_h))
            .saturating_mul(channels)
            .saturating_mul(4);
        (inter, plane)
    } else {
        (0, 0)
    };
    let phase_l0 =
        decoded.saturating_add(l0_inter).saturating_add(l0_plane).saturating_add(weight_tables);
    let phase_mip = decoded
        .saturating_add(l0_plane)
        .saturating_add(l1_inter)
        .saturating_add(l1_plane)
        .saturating_add(chain_bytes)
        .saturating_add(lengths_bytes)
        .saturating_add(weight_tables);
    let base_peak = phase_l0.max(phase_mip);
    let png_scratch = u64::from(primary.width)
        .saturating_mul(u64::from(primary.channels))
        .saturating_mul(primary.depth.bytes_per_sample() as u64)
        .saturating_mul(4);
    let mut peak = base_peak.saturating_add(png_scratch);
    if kind == TextureKind::RoughnessMetallic
        && let Some(&normal_src) = sources.get(1)
    {
        let normal_levels = size::mip_sizes(normal_src.width, normal_src.height);
        let (nl0_w, nl0_h) = normal_levels[0];
        let nl0_plane = u64::from(nl0_w).saturating_mul(u64::from(nl0_h)).saturating_mul(12);
        let nl0_inter = if nl0_w == normal_src.width && nl0_h == normal_src.height {
            0
        } else {
            u64::from(nl0_w).saturating_mul(u64::from(normal_src.height)).saturating_mul(12)
        };
        let normal_phase = decoded
            .saturating_add(nl0_inter)
            .saturating_add(nl0_plane)
            .saturating_add(weight_tables)
            .saturating_add(png_scratch);
        peak = peak.max(normal_phase);
    }
    peak
}
