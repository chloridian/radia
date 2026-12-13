use glam::Vec3;

use super::{
    DecodedImage, MipChain, MipLevel, TexelFormat, TextureError,
    filter::{Plane, resample, resample_from_rows},
    size::mip_sizes,
};

const MIN_NORMAL_LENGTH: f32 = 1e-6;

#[derive(Debug, Clone, PartialEq)]
pub struct NormalLengths {
    levels: Vec<NormalLengthLevel>,
}

impl NormalLengths {
    pub(super) fn level0_size(&self) -> (u32, u32) {
        self.levels.first().map_or((0, 0), |level| (level.width, level.height))
    }

    pub(super) fn level(&self, index: usize) -> &[f32] {
        self.levels.get(index).map_or(&[], |level| &level.lengths)
    }
}

#[derive(Debug, Clone, PartialEq)]
struct NormalLengthLevel {
    width: u32,
    height: u32,
    lengths: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProcessedNormal {
    pub chain: MipChain,
    pub lengths: NormalLengths,
}

pub fn process_normal(image: &DecodedImage) -> Result<ProcessedNormal, TextureError> {
    let header = image.header();
    if header.channels < 3 {
        return Err(TextureError::NormalChannels { channels: header.channels });
    }
    let sizes = mip_sizes(header.width, header.height);
    let (l0_w, l0_h) = sizes[0];
    let mut texel_row = vec![[0.0f32; 4]; header.width as usize];
    let mut plane = resample_from_rows(header.width, header.height, l0_w, l0_h, 3, |y, dst| {
        image.row(y, &mut texel_row);
        for (src, out) in texel_row.iter().zip(dst.as_chunks_mut::<3>().0) {
            let v = Vec3::new(src[0] * 2.0 - 1.0, src[1] * 2.0 - 1.0, src[2] * 2.0 - 1.0);
            let len = v.length();
            let unit = if len < MIN_NORMAL_LENGTH { Vec3::Z } else { v / len };
            out[0] = unit.x;
            out[1] = unit.y;
            out[2] = unit.z;
        }
    });
    let mut levels = Vec::with_capacity(sizes.len());
    let mut length_levels = Vec::with_capacity(sizes.len());
    let (mip, lengths) = encode_level(&plane);
    levels.push(mip);
    length_levels.push(lengths);
    for &(w, h) in &sizes[1..] {
        let next = resample(&plane, w, h);
        let (mip, lengths) = encode_level(&next);
        levels.push(mip);
        length_levels.push(lengths);
        plane = next;
    }
    Ok(ProcessedNormal {
        chain: MipChain { format: TexelFormat::Rg8, levels },
        lengths: NormalLengths { levels: length_levels },
    })
}

fn encode_level(plane: &Plane) -> (MipLevel, NormalLengthLevel) {
    let texels = (plane.width as usize) * (plane.height as usize);
    let mut bytes = Vec::with_capacity(texels * 2);
    let mut lengths = Vec::with_capacity(texels);
    for n in plane.data.as_chunks::<3>().0 {
        let v = Vec3::new(n[0], n[1], n[2]);
        let len = v.length();
        lengths.push(len.min(1.0));
        let unit = if len < MIN_NORMAL_LENGTH { Vec3::Z } else { v / len };
        bytes.push(encode_component(unit.x));
        bytes.push(encode_component(unit.y));
    }
    (
        MipLevel { width: plane.width, height: plane.height, bytes },
        NormalLengthLevel { width: plane.width, height: plane.height, lengths },
    )
}

fn encode_component(v: f32) -> u8 {
    ((v * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, f32::consts::TAU};

    use png::{BitDepth, ColorType, Encoder};

    use super::{TexelFormat, TextureError, encode_component, process_normal};
    use crate::texture::decode_png;

    fn encode_png(width: u32, height: u32, color_type: ColorType, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(color_type);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(data).expect("valid PNG data");
        drop(writer);
        out
    }

    fn xorshift32(state: &mut u32) -> u32 {
        let mut x = *state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        *state = x;
        x
    }

    #[test]
    fn normal_chain_stores_unit_vectors() {
        let mut state = 0x1234_5678u32;
        let max_tilt = 40.0f32.to_radians();
        let mut data = Vec::with_capacity(64 * 64 * 3);
        for _ in 0..(64 * 64) {
            let u = (xorshift32(&mut state) as f32) / (u32::MAX as f32);
            let v = (xorshift32(&mut state) as f32) / (u32::MAX as f32);
            let tilt = u * max_tilt;
            let phi = v * TAU;
            let (sin_t, cos_t) = tilt.sin_cos();
            let (sin_p, cos_p) = phi.sin_cos();
            data.push(encode_component(sin_t * cos_p));
            data.push(encode_component(sin_t * sin_p));
            data.push(encode_component(cos_t));
        }
        let png = encode_png(64, 64, ColorType::Rgb, &data);
        let image = decode_png(&png, 1024 * 1024).expect("normal PNG decodes");
        let processed = process_normal(&image).expect("normal map processes");
        assert_eq!(processed.chain.format, TexelFormat::Rg8);
        for level in &processed.chain.levels {
            for pixel in level.bytes.as_chunks::<2>().0 {
                let x = f32::from(pixel[0]) / 255.0 * 2.0 - 1.0;
                let y = f32::from(pixel[1]) / 255.0 * 2.0 - 1.0;
                assert!(x * x + y * y <= 1.02);
            }
        }
    }

    #[test]
    fn normal_lengths_shrink_on_bumpy_map() {
        let tilt = 30.0f32.to_radians();
        let (sin_t, cos_t) = tilt.sin_cos();
        let pos = [encode_component(sin_t), encode_component(0.0), encode_component(cos_t)];
        let neg = [encode_component(-sin_t), encode_component(0.0), encode_component(cos_t)];
        let mut data = Vec::with_capacity(64 * 64 * 3);
        for y in 0..64 {
            for x in 0..64 {
                let n = if (x + y) % 2 == 0 { pos } else { neg };
                data.extend_from_slice(&n);
            }
        }
        let png = encode_png(64, 64, ColorType::Rgb, &data);
        let image = decode_png(&png, 1024 * 1024).expect("checkerboard PNG decodes");
        let processed = process_normal(&image).expect("checkerboard normal processes");
        for &r in processed.lengths.level(0) {
            assert!((r - 1.0).abs() < 1e-3);
        }
        for level_index in 1..processed.chain.levels.len() {
            for &r in processed.lengths.level(level_index) {
                assert!(r < 0.95);
            }
        }
    }

    #[test]
    fn normal_rejects_gray_image() {
        let png = encode_png(4, 4, ColorType::Grayscale, &[128; 16]);
        let image = decode_png(&png, 1024).expect("gray PNG decodes");
        let err = process_normal(&image).expect_err("gray normal map must fail");
        assert_matches!(err, TextureError::NormalChannels { channels: 1 });
    }
}
