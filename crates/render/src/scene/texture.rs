use crate::device::TEXTURE_SLOTS;

pub(crate) const BLOCK_SIDE: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureFormat {
    Bc7Srgb,
    Bc5,
    Bc4,
}

impl TextureFormat {
    pub(crate) fn wgpu(self) -> wgpu::TextureFormat {
        match self {
            Self::Bc7Srgb => wgpu::TextureFormat::Bc7RgbaUnormSrgb,
            Self::Bc5 => wgpu::TextureFormat::Bc5RgUnorm,
            Self::Bc4 => wgpu::TextureFormat::Bc4RUnorm,
        }
    }

    pub(crate) fn block_bytes(self) -> u64 {
        match self {
            Self::Bc7Srgb | Self::Bc5 => 16,
            Self::Bc4 => 8,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextureLevel {
    pub width: u32,
    pub height: u32,
    pub blocks: Vec<u8>,
}

impl TextureLevel {
    pub(crate) fn bytes_per_row(&self, format: TextureFormat) -> u32 {
        self.width.div_ceil(BLOCK_SIDE).saturating_mul(format.block_bytes() as u32)
    }

    pub(crate) fn block_rows(&self) -> u32 {
        self.height.div_ceil(BLOCK_SIDE)
    }

    pub(crate) fn row_extent(&self, rows: u32) -> wgpu::Extent3d {
        wgpu::Extent3d {
            width: self.width.div_ceil(BLOCK_SIDE).saturating_mul(BLOCK_SIDE),
            height: rows.saturating_mul(BLOCK_SIDE),
            depth_or_array_layers: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Texture {
    pub format: TextureFormat,
    pub levels: Vec<TextureLevel>,
}

impl Texture {
    pub const MAX_PER_SCENE: usize = (TEXTURE_SLOTS - 1) as usize;

    pub(crate) fn checked_bytes(&self, max_dimension: u32) -> Option<u64> {
        let first = self.levels.first()?;
        if first.width == 0
            || first.height == 0
            || first.width % BLOCK_SIDE != 0
            || first.height % BLOCK_SIDE != 0
            || first.width > max_dimension
            || first.height > max_dimension
        {
            return None;
        }
        let mut total = checked_level_bytes(self.format, first)?;
        let mut previous = (first.width, first.height);
        for level in self.levels.iter().skip(1) {
            if previous == (1, 1) {
                return None;
            }
            let expected = ((previous.0 / 2).max(1), (previous.1 / 2).max(1));
            if (level.width, level.height) != expected {
                return None;
            }
            let bytes = checked_level_bytes(self.format, level)?;
            total = total.checked_add(bytes)?;
            previous = expected;
        }
        Some(total)
    }
}

fn checked_level_bytes(format: TextureFormat, level: &TextureLevel) -> Option<u64> {
    let blocks_x = u64::from(level.width.div_ceil(BLOCK_SIDE));
    let blocks_y = u64::from(level.height.div_ceil(BLOCK_SIDE));
    let expected = blocks_x.checked_mul(blocks_y)?.checked_mul(format.block_bytes())?;
    (u64::try_from(level.blocks.len()).ok()? == expected).then_some(expected)
}
