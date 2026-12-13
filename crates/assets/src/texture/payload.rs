use thiserror::Error;

use super::{BLOCK, BlockFormat, CompiledLevel, CompiledTexture, size};
use crate::le_bytes::LeBytes;

const FORMAT_BC7_SRGB: u32 = 1;
const FORMAT_BC5: u32 = 2;
const FORMAT_BC4: u32 = 3;
const HEADER_BYTES: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TexturePayloadError {
    #[error("the texture payload ends early")]
    Truncated,
    #[error("the texture payload has bytes after its end")]
    TrailingBytes,
    #[error("the texture payload has an unknown block format")]
    BadFormat,
    #[error("the texture payload has invalid dimensions or block lengths")]
    BadSize,
}

impl CompiledTexture {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, TexturePayloadError> {
        let mut reader = LeBytes(bytes);
        let format_tag = reader.u32().ok_or(TexturePayloadError::Truncated)?;
        let width = reader.u32().ok_or(TexturePayloadError::Truncated)?;
        let height = reader.u32().ok_or(TexturePayloadError::Truncated)?;
        let level_count = reader.u32().ok_or(TexturePayloadError::Truncated)?;

        let format = match format_tag {
            FORMAT_BC7_SRGB => BlockFormat::Bc7Srgb,
            FORMAT_BC5 => BlockFormat::Bc5,
            FORMAT_BC4 => BlockFormat::Bc4,
            _ => return Err(TexturePayloadError::BadFormat),
        };
        if !size::valid_level0_side(width) || !size::valid_level0_side(height) {
            return Err(TexturePayloadError::BadSize);
        }
        let expected_sizes = size::mip_sizes(width, height);
        if usize::try_from(level_count).ok() != Some(expected_sizes.len()) {
            return Err(TexturePayloadError::BadSize);
        }
        let mut expected_total = 0usize;
        for &(w, h) in &expected_sizes {
            let level_bytes =
                level_block_bytes(format, w, h).ok_or(TexturePayloadError::BadSize)?;
            expected_total =
                expected_total.checked_add(level_bytes).ok_or(TexturePayloadError::BadSize)?;
        }
        let remaining = reader.rest();
        if remaining.len() < expected_total {
            return Err(TexturePayloadError::Truncated);
        }
        if remaining.len() > expected_total {
            return Err(TexturePayloadError::TrailingBytes);
        }

        let mut levels = Vec::with_capacity(expected_sizes.len());
        let mut cursor = remaining;
        for (w, h) in expected_sizes {
            let level_bytes =
                level_block_bytes(format, w, h).ok_or(TexturePayloadError::BadSize)?;
            let (head, tail) = cursor.split_at(level_bytes);
            cursor = tail;
            levels.push(CompiledLevel { width: w, height: h, blocks: head.to_vec() });
        }
        Ok(Self { format, levels })
    }

    pub fn to_bytes(&self) -> Result<Vec<u8>, TexturePayloadError> {
        let first = self.levels.first().ok_or(TexturePayloadError::BadSize)?;
        if !size::valid_level0_side(first.width) || !size::valid_level0_side(first.height) {
            return Err(TexturePayloadError::BadSize);
        }
        let expected_sizes = size::mip_sizes(first.width, first.height);
        if self.levels.len() != expected_sizes.len() {
            return Err(TexturePayloadError::BadSize);
        }
        let mut total_blocks = 0usize;
        for (level, &(width, height)) in self.levels.iter().zip(&expected_sizes) {
            let expected_len = level_block_bytes(self.format, width, height)
                .ok_or(TexturePayloadError::BadSize)?;
            if level.width != width || level.height != height || level.blocks.len() != expected_len
            {
                return Err(TexturePayloadError::BadSize);
            }
            total_blocks =
                total_blocks.checked_add(expected_len).ok_or(TexturePayloadError::BadSize)?;
        }
        let total_bytes =
            HEADER_BYTES.checked_add(total_blocks).ok_or(TexturePayloadError::BadSize)?;
        let level_count =
            u32::try_from(self.levels.len()).map_err(|_| TexturePayloadError::BadSize)?;
        let format_tag = match self.format {
            BlockFormat::Bc7Srgb => FORMAT_BC7_SRGB,
            BlockFormat::Bc5 => FORMAT_BC5,
            BlockFormat::Bc4 => FORMAT_BC4,
        };
        let mut out = Vec::with_capacity(total_bytes);
        out.extend_from_slice(&format_tag.to_le_bytes());
        out.extend_from_slice(&first.width.to_le_bytes());
        out.extend_from_slice(&first.height.to_le_bytes());
        out.extend_from_slice(&level_count.to_le_bytes());
        for level in &self.levels {
            out.extend_from_slice(&level.blocks);
        }
        Ok(out)
    }
}

fn level_block_bytes(format: BlockFormat, width: u32, height: u32) -> Option<usize> {
    let block_bytes = match format {
        BlockFormat::Bc7Srgb | BlockFormat::Bc5 => 16,
        BlockFormat::Bc4 => 8,
    };
    let bx = usize::try_from(width.div_ceil(BLOCK)).ok()?;
    let by = usize::try_from(height.div_ceil(BLOCK)).ok()?;
    bx.checked_mul(by)?.checked_mul(block_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        cancel::CancelToken,
        texture::{MipChain, MipLevel, TexelFormat, compress},
    };

    type Patch = fn(&mut Vec<u8>);

    fn constant_chain(width: u32, height: u32, format: TexelFormat) -> MipChain {
        let bpp = match format {
            TexelFormat::Rgba8Srgb => 4,
            TexelFormat::Rg8 => 2,
            TexelFormat::R8 => 1,
        };
        let levels = size::mip_sizes(width, height)
            .into_iter()
            .map(|(w, h)| MipLevel {
                width: w,
                height: h,
                bytes: vec![128; (w * h) as usize * bpp],
            })
            .collect();
        MipChain { format, levels }
    }

    fn patch_u32(bytes: &mut [u8], offset: usize, value: u32) {
        bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    #[test]
    fn texture_payload_reads_back_what_was_written() {
        let cancel = CancelToken::new();
        let bc7 = compress(&constant_chain(12, 12, TexelFormat::Rgba8Srgb), &cancel)
            .expect("12x12 BC7 compresses");
        let bc5 = compress(&constant_chain(1000, 600, TexelFormat::Rg8), &cancel)
            .expect("1000x600 BC5 compresses");
        let bc4 = compress(&constant_chain(64, 32, TexelFormat::R8), &cancel)
            .expect("64x32 BC4 compresses");
        for compiled in [bc7, bc5, bc4] {
            let bytes = compiled.to_bytes().expect("compiled texture serializes");
            assert_eq!(CompiledTexture::from_bytes(&bytes), Ok(compiled));
        }
    }

    #[test]
    fn texture_payload_rejects_malformed_bytes() {
        let cancel = CancelToken::new();
        let valid = compress(&constant_chain(12, 12, TexelFormat::Rgba8Srgb), &cancel)
            .expect("12x12 BC7 compresses")
            .to_bytes()
            .expect("valid payload serializes");
        let cases: [(Patch, TexturePayloadError); 7] = [
            (|b| patch_u32(b, 0, 0), TexturePayloadError::BadFormat),
            (|b| patch_u32(b, 0, 4), TexturePayloadError::BadFormat),
            (|b| patch_u32(b, 4, 6), TexturePayloadError::BadSize),
            (|b| patch_u32(b, 4, 4096), TexturePayloadError::BadSize),
            (|b| patch_u32(b, 12, 3), TexturePayloadError::BadSize),
            (
                |b| {
                    b.pop();
                },
                TexturePayloadError::Truncated,
            ),
            (|b| b.push(0), TexturePayloadError::TrailingBytes),
        ];
        for (index, (apply, expected)) in cases.into_iter().enumerate() {
            let mut bytes = valid.clone();
            apply(&mut bytes);
            assert_eq!(CompiledTexture::from_bytes(&bytes), Err(expected), "case {index}");
        }
    }

    #[test]
    fn texture_payload_survives_every_truncation() {
        let cancel = CancelToken::new();
        let valid = compress(&constant_chain(12, 12, TexelFormat::Rgba8Srgb), &cancel)
            .expect("12x12 BC7 compresses")
            .to_bytes()
            .expect("valid payload serializes");
        for len in 0..valid.len() {
            assert!(CompiledTexture::from_bytes(&valid[..len]).is_err(), "len {len}");
        }
    }
}
