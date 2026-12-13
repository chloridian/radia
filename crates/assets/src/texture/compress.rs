use intel_tex_2::{RSurface, RgSurface, RgbaSurface, bc4, bc5, bc7};

use super::{
    BLOCK, BlockFormat, CompiledLevel, CompiledTexture, MipChain, MipLevel, TexelFormat,
    TextureError, size,
};
use crate::cancel::CancelToken;

const STRIP_BLOCK_ROWS: u32 = 32;
const BC7_BC5_BLOCK_BYTES: usize = 16;
const BC4_BLOCK_BYTES: usize = 8;

pub fn compress(chain: &MipChain, cancel: &CancelToken) -> Result<CompiledTexture, TextureError> {
    validate_chain(chain)?;
    match chain.format {
        TexelFormat::Rgba8Srgb => {
            let settings = if has_alpha(chain) {
                bc7::alpha_basic_settings()
            } else {
                bc7::opaque_basic_settings()
            };
            let levels = chain
                .levels
                .iter()
                .map(|level| compress_bc7_level(level, &settings, cancel))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(CompiledTexture { format: BlockFormat::Bc7Srgb, levels })
        }
        TexelFormat::Rg8 => {
            let levels = chain
                .levels
                .iter()
                .map(|level| compress_bc5_level(level, cancel))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(CompiledTexture { format: BlockFormat::Bc5, levels })
        }
        TexelFormat::R8 => {
            let levels = chain
                .levels
                .iter()
                .map(|level| compress_bc4_level(level, cancel))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(CompiledTexture { format: BlockFormat::Bc4, levels })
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
        TexelFormat::R8 => 1,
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

fn compress_strips(
    data: &[u8],
    padded_width: u32,
    bpp: usize,
    block_bytes: usize,
    cancel: &CancelToken,
    mut encode_strip: impl FnMut(&[u8], u32, &mut [u8]),
) -> Result<Vec<u8>, TextureError> {
    let row_bytes = padded_width as usize * bpp;
    let block_row_in = row_bytes * BLOCK as usize;
    let block_row_out = (padded_width / BLOCK) as usize * block_bytes;
    let strip_rows = STRIP_BLOCK_ROWS as usize;
    let mut blocks = vec![0; data.len() / block_row_in * block_row_out];
    for (source, output) in
        data.chunks(block_row_in * strip_rows).zip(blocks.chunks_mut(block_row_out * strip_rows))
    {
        if cancel.is_canceled() {
            return Err(TextureError::Canceled);
        }
        let height =
            u32::try_from(source.len() / row_bytes).map_err(|_| TextureError::InvalidChain)?;
        encode_strip(source, height, output);
    }
    Ok(blocks)
}

fn compress_bc7_level(
    level: &MipLevel,
    settings: &bc7::EncodeSettings,
    cancel: &CancelToken,
) -> Result<CompiledLevel, TextureError> {
    let pw = padded_size(level.width);
    let ph = padded_size(level.height);
    let padded;
    let data = if pw == level.width && ph == level.height {
        level.bytes.as_slice()
    } else {
        padded = pad_level(&level.bytes, level.width, level.height, 4);
        padded.as_slice()
    };
    let stride = pw.checked_mul(4).ok_or(TextureError::InvalidChain)?;
    let blocks = compress_strips(data, pw, 4, BC7_BC5_BLOCK_BYTES, cancel, |src, height, dst| {
        let surface = RgbaSurface { data: src, width: pw, height, stride };
        bc7::compress_blocks_into(settings, &surface, dst);
    })?;
    Ok(CompiledLevel { width: level.width, height: level.height, blocks })
}

fn compress_bc5_level(
    level: &MipLevel,
    cancel: &CancelToken,
) -> Result<CompiledLevel, TextureError> {
    let pw = padded_size(level.width);
    let ph = padded_size(level.height);
    let padded;
    let data = if pw == level.width && ph == level.height {
        level.bytes.as_slice()
    } else {
        padded = pad_level(&level.bytes, level.width, level.height, 2);
        padded.as_slice()
    };
    let stride = pw.checked_mul(2).ok_or(TextureError::InvalidChain)?;
    let blocks = compress_strips(data, pw, 2, BC7_BC5_BLOCK_BYTES, cancel, |src, height, dst| {
        let surface = RgSurface { data: src, width: pw, height, stride };
        bc5::compress_blocks_into(&surface, dst);
    })?;
    Ok(CompiledLevel { width: level.width, height: level.height, blocks })
}

fn compress_bc4_level(
    level: &MipLevel,
    cancel: &CancelToken,
) -> Result<CompiledLevel, TextureError> {
    let pw = padded_size(level.width);
    let ph = padded_size(level.height);
    let padded;
    let data = if pw == level.width && ph == level.height {
        level.bytes.as_slice()
    } else {
        padded = pad_level(&level.bytes, level.width, level.height, 1);
        padded.as_slice()
    };
    let blocks = compress_strips(data, pw, 1, BC4_BLOCK_BYTES, cancel, |src, height, dst| {
        let surface = RSurface { data: src, width: pw, height, stride: pw };
        bc4::compress_blocks_into(&surface, dst);
    })?;
    Ok(CompiledLevel { width: level.width, height: level.height, blocks })
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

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

    fn xorshift32(state: &mut u32) -> u32 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *state = x;
        x
    }

    fn patterned_chain(width: u32, height: u32, format: TexelFormat, seed: u32) -> MipChain {
        let bpp = bytes_per_texel(format);
        let mut state = seed;
        let levels = size::mip_sizes(width, height)
            .into_iter()
            .map(|(w, h)| {
                let mut bytes = vec![0u8; (w * h) as usize * bpp];
                for chunk in bytes.chunks_exact_mut(bpp) {
                    let n = xorshift32(&mut state);
                    for (i, byte) in chunk.iter_mut().enumerate() {
                        *byte = if format == TexelFormat::Rgba8Srgb && i == 3 {
                            255
                        } else {
                            (n >> (i * 8)) as u8
                        };
                    }
                }
                MipLevel { width: w, height: h, bytes }
            })
            .collect();
        MipChain { format, levels }
    }

    #[test]
    fn compress_sizes_every_level_in_whole_blocks() {
        let cancel = CancelToken::new();
        let sizes = [(4, 4), (12, 12), (1000, 600)];
        let formats = [
            (TexelFormat::Rgba8Srgb, BlockFormat::Bc7Srgb, 16),
            (TexelFormat::Rg8, BlockFormat::Bc5, 16),
            (TexelFormat::R8, BlockFormat::Bc4, 8),
        ];
        for (width, height) in sizes {
            for (texel_format, expected_format, block_bytes) in formats {
                let chain = constant_chain(width, height, texel_format);
                let compiled = compress(&chain, &cancel).expect("valid chain compresses");
                assert_eq!(compiled.format, expected_format);
                assert_eq!(compiled.levels.len(), chain.levels.len());
                for (src, dst) in chain.levels.iter().zip(&compiled.levels) {
                    assert_eq!(dst.width, src.width);
                    assert_eq!(dst.height, src.height);
                    let blocks_x = padded_size(src.width) / BLOCK;
                    let blocks_y = padded_size(src.height) / BLOCK;
                    assert_eq!(dst.blocks.len(), (blocks_x * blocks_y * block_bytes) as usize);
                }
            }
        }
    }

    #[test]
    fn compress_rejects_invalid_chain() {
        let cancel = CancelToken::new();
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
            let err = compress(&chain, &cancel).expect_err("invalid chain is rejected");
            assert_matches!(err, TextureError::InvalidChain);
        }
    }

    #[test]
    fn compress_strips_match_whole_levels() {
        let cancel = CancelToken::new();
        let rgba_chain = patterned_chain(256, 200, TexelFormat::Rgba8Srgb, 0x51a7_3c9d);
        let bc7_compiled = compress(&rgba_chain, &cancel).expect("256x200 BC7 compresses");
        let rgba_surface = RgbaSurface {
            data: &rgba_chain.levels[0].bytes,
            width: 256,
            height: 200,
            stride: 256 * 4,
        };
        let bc7_whole = bc7::compress_blocks(&bc7::opaque_basic_settings(), &rgba_surface);
        assert_eq!(bc7_compiled.levels[0].blocks, bc7_whole);

        let rg_chain = patterned_chain(256, 200, TexelFormat::Rg8, 0x9e37_79b9);
        let bc5_compiled = compress(&rg_chain, &cancel).expect("256x200 BC5 compresses");
        let rg_surface =
            RgSurface { data: &rg_chain.levels[0].bytes, width: 256, height: 200, stride: 256 * 2 };
        let bc5_whole = bc5::compress_blocks(&rg_surface);
        assert_eq!(bc5_compiled.levels[0].blocks, bc5_whole);

        let r_chain = patterned_chain(256, 200, TexelFormat::R8, 0x243f_6a88);
        let bc4_compiled = compress(&r_chain, &cancel).expect("256x200 BC4 compresses");
        let r_surface =
            RSurface { data: &r_chain.levels[0].bytes, width: 256, height: 200, stride: 256 };
        let bc4_whole = bc4::compress_blocks(&r_surface);
        assert_eq!(bc4_compiled.levels[0].blocks, bc4_whole);
    }

    #[test]
    fn compress_stops_when_canceled() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let chain = constant_chain(64, 64, TexelFormat::Rgba8Srgb);
        let err = compress(&chain, &cancel).expect_err("canceled compress must fail");
        assert_matches!(err, TextureError::Canceled);
    }
}
