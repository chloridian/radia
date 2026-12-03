use intel_tex_2::{RgSurface, RgbaSurface, bc5, bc7};

use super::{
    BLOCK, BlockFormat, CompiledLevel, CompiledTexture, MipChain, MipLevel, TexelFormat,
    TextureError, size,
};

pub fn compress(chain: &MipChain) -> Result<CompiledTexture, TextureError> {
    validate_chain(chain)?;
    match chain.format {
        TexelFormat::Rgba8Srgb => {
            let settings = if has_alpha(chain) {
                bc7::alpha_basic_settings()
            } else {
                bc7::opaque_basic_settings()
            };
            let levels =
                chain.levels.iter().map(|level| compress_bc7_level(level, &settings)).collect();
            Ok(CompiledTexture { format: BlockFormat::Bc7Srgb, levels })
        }
        TexelFormat::Rg8 => {
            let levels = chain.levels.iter().map(compress_bc5_level).collect();
            Ok(CompiledTexture { format: BlockFormat::Bc5, levels })
        }
    }
}

fn validate_chain(chain: &MipChain) -> Result<(), TextureError> {
    let Some(first) = chain.levels.first() else {
        return Err(TextureError::InvalidChain);
    };
    if !size::valid_level0_side(first.width) || !size::valid_level0_side(first.height) {
        return Err(TextureError::InvalidChain);
    }
    let expected = size::mip_sizes(first.width, first.height);
    if chain.levels.len() != expected.len() {
        return Err(TextureError::InvalidChain);
    }
    let bpp = bytes_per_texel(chain.format);
    for (level, (width, height)) in chain.levels.iter().zip(expected) {
        if level.width != width || level.height != height {
            return Err(TextureError::InvalidChain);
        }
        let expected_bytes = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
            .and_then(|texels| texels.checked_mul(bpp));
        if expected_bytes != Some(level.bytes.len()) {
            return Err(TextureError::InvalidChain);
        }
    }
    Ok(())
}

fn bytes_per_texel(format: TexelFormat) -> usize {
    match format {
        TexelFormat::Rgba8Srgb => 4,
        TexelFormat::Rg8 => 2,
    }
}

fn has_alpha(chain: &MipChain) -> bool {
    chain
        .levels
        .iter()
        .any(|level| level.bytes.as_chunks::<4>().0.iter().any(|texel| texel[3] < 255))
}

fn padded_size(side: u32) -> u32 {
    side.div_ceil(BLOCK) * BLOCK
}

fn pad_level(bytes: &[u8], width: u32, height: u32, bpp: usize) -> Vec<u8> {
    let pw = padded_size(width) as usize;
    let ph = padded_size(height) as usize;
    let w = width as usize;
    let h = height as usize;
    let src_stride = w * bpp;
    let dst_stride = pw * bpp;
    let mut out = vec![0u8; pw * ph * bpp];
    for y in 0..h {
        let src_start = y * src_stride;
        let src_end = src_start + src_stride;
        let dst_start = y * dst_stride;
        out[dst_start..dst_start + src_stride].copy_from_slice(&bytes[src_start..src_end]);
        let last_texel = &bytes[src_end - bpp..src_end];
        for x in w..pw {
            let offset = dst_start + x * bpp;
            out[offset..offset + bpp].copy_from_slice(last_texel);
        }
    }
    let last_row_start = (h - 1) * dst_stride;
    let last_row_end = h * dst_stride;
    for y in h..ph {
        out.copy_within(last_row_start..last_row_end, y * dst_stride);
    }
    out
}

fn compress_bc7_level(level: &MipLevel, settings: &bc7::EncodeSettings) -> CompiledLevel {
    let pw = padded_size(level.width);
    let ph = padded_size(level.height);
    let padded;
    let data = if pw == level.width && ph == level.height {
        level.bytes.as_slice()
    } else {
        padded = pad_level(&level.bytes, level.width, level.height, 4);
        padded.as_slice()
    };
    let surface = RgbaSurface { data, width: pw, height: ph, stride: pw * 4 };
    let blocks = bc7::compress_blocks(settings, &surface);
    CompiledLevel { width: level.width, height: level.height, blocks }
}

fn compress_bc5_level(level: &MipLevel) -> CompiledLevel {
    let pw = padded_size(level.width);
    let ph = padded_size(level.height);
    let padded;
    let data = if pw == level.width && ph == level.height {
        level.bytes.as_slice()
    } else {
        padded = pad_level(&level.bytes, level.width, level.height, 2);
        padded.as_slice()
    };
    let surface = RgSurface { data, width: pw, height: ph, stride: pw * 2 };
    let blocks = bc5::compress_blocks(&surface);
    CompiledLevel { width: level.width, height: level.height, blocks }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn constant_chain(width: u32, height: u32, format: TexelFormat) -> MipChain {
        let bpp = bytes_per_texel(format);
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

    #[test]
    fn compress_sizes_every_level_in_whole_blocks() {
        let sizes = [(4, 4), (12, 12), (1000, 600)];
        let formats =
            [(TexelFormat::Rgba8Srgb, BlockFormat::Bc7Srgb), (TexelFormat::Rg8, BlockFormat::Bc5)];
        for (width, height) in sizes {
            for (texel_format, expected_format) in formats {
                let chain = constant_chain(width, height, texel_format);
                let compiled = compress(&chain).expect("valid chain compresses");
                assert_eq!(compiled.format, expected_format);
                assert_eq!(compiled.levels.len(), chain.levels.len());
                for (src, dst) in chain.levels.iter().zip(&compiled.levels) {
                    assert_eq!(dst.width, src.width);
                    assert_eq!(dst.height, src.height);
                    let blocks_x = padded_size(src.width) / BLOCK;
                    let blocks_y = padded_size(src.height) / BLOCK;
                    assert_eq!(dst.blocks.len(), (blocks_x * blocks_y * 16) as usize);
                }
            }
        }
    }

    #[test]
    fn compress_rejects_invalid_chain() {
        let empty = MipChain { format: TexelFormat::Rgba8Srgb, levels: Vec::new() };
        let bad_l0 = MipChain {
            format: TexelFormat::Rgba8Srgb,
            levels: vec![MipLevel { width: 6, height: 6, bytes: vec![0; 6 * 6 * 4] }],
        };
        let mut missing_last = constant_chain(8, 8, TexelFormat::Rg8);
        missing_last.levels.pop();
        let mut short_bytes = constant_chain(8, 8, TexelFormat::Rgba8Srgb);
        short_bytes.levels[0].bytes.pop();

        for chain in [empty, bad_l0, missing_last, short_bytes] {
            let err = compress(&chain).expect_err("invalid chain is rejected");
            assert!(matches!(err, TextureError::InvalidChain));
        }
    }
}
