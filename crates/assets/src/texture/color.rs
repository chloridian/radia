use super::{
    DecodedImage, MipChain, MipLevel, SampleDepth, TexelFormat, TextureError,
    filter::{Plane, resample, resample_from_rows},
    size::mip_sizes,
};

pub fn process_base_color(image: &DecodedImage) -> Result<MipChain, TextureError> {
    let header = image.header();
    let sizes = mip_sizes(header.width, header.height);
    let (l0_w, l0_h) = sizes[0];
    let mut plane = build_level0(image, l0_w, l0_h);
    if l0_w != header.width || l0_h != header.height {
        plane.clamp_unit();
    }
    let mut levels = Vec::with_capacity(sizes.len());
    levels.push(encode_level(&plane));
    for &(w, h) in &sizes[1..] {
        let mut next = resample(&plane, w, h);
        next.clamp_unit();
        levels.push(encode_level(&next));
        plane = next;
    }
    Ok(MipChain { format: TexelFormat::Rgba8Srgb, levels })
}

fn build_level0(image: &DecodedImage, dst_w: u32, dst_h: u32) -> Plane {
    let header = image.header();
    match header.depth {
        SampleDepth::Eight => {
            let lut = srgb_u8_lut();
            let inv = 1.0 / 255.0;
            let channels = usize::from(header.channels);
            resample_from_rows(header.width, header.height, dst_w, dst_h, 4, |y, dst| {
                let row = image.row_bytes(y);
                for (src, out) in row.chunks_exact(channels).zip(dst.as_chunks_mut::<4>().0) {
                    match channels {
                        1 => {
                            let g = lut[usize::from(src[0])];
                            out[0] = g;
                            out[1] = g;
                            out[2] = g;
                            out[3] = 1.0;
                        }
                        2 => {
                            let g = lut[usize::from(src[0])];
                            out[0] = g;
                            out[1] = g;
                            out[2] = g;
                            out[3] = f32::from(src[1]) * inv;
                        }
                        3 => {
                            out[0] = lut[usize::from(src[0])];
                            out[1] = lut[usize::from(src[1])];
                            out[2] = lut[usize::from(src[2])];
                            out[3] = 1.0;
                        }
                        _ => {
                            out[0] = lut[usize::from(src[0])];
                            out[1] = lut[usize::from(src[1])];
                            out[2] = lut[usize::from(src[2])];
                            out[3] = f32::from(src[3]) * inv;
                        }
                    }
                }
            })
        }
        SampleDepth::Sixteen => {
            let mut texel_row = vec![[0.0f32; 4]; header.width as usize];
            resample_from_rows(header.width, header.height, dst_w, dst_h, 4, |y, dst| {
                image.row(y, &mut texel_row);
                for (src, out) in texel_row.iter().zip(dst.as_chunks_mut::<4>().0) {
                    out[0] = srgb_to_linear(src[0]);
                    out[1] = srgb_to_linear(src[1]);
                    out[2] = srgb_to_linear(src[2]);
                    out[3] = src[3];
                }
            })
        }
    }
}

fn encode_level(plane: &Plane) -> MipLevel {
    let mut bytes = Vec::with_capacity(plane.data.len());
    for pixel in plane.data.as_chunks::<4>().0 {
        bytes.push(linear_to_srgb_u8(pixel[0]));
        bytes.push(linear_to_srgb_u8(pixel[1]));
        bytes.push(linear_to_srgb_u8(pixel[2]));
        bytes.push(linear_to_u8(pixel[3]));
    }
    MipLevel { width: plane.width, height: plane.height, bytes }
}

fn srgb_u8_lut() -> [f32; 256] {
    let mut lut = [0.0f32; 256];
    for (i, entry) in lut.iter_mut().enumerate() {
        *entry = srgb_to_linear(i as f32 / 255.0);
    }
    lut
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

fn linear_to_srgb_u8(l: f32) -> u8 {
    let l = l.clamp(0.0, 1.0);
    let c = if l <= 0.003_130_8 { 12.92 * l } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
    (c * 255.0).round().clamp(0.0, 255.0) as u8
}

fn linear_to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use png::{BitDepth, ColorType, Encoder};

    use super::{TexelFormat, linear_to_srgb_u8, process_base_color, srgb_to_linear};
    use crate::texture::decode_png;

    fn encode_rgba(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..(width * height) {
            data.extend_from_slice(&color);
        }
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(ColorType::Rgba);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(&data).expect("valid PNG data");
        drop(writer);
        out
    }

    #[test]
    fn srgb_round_trips_every_byte() {
        for b in 0u8..=255 {
            let linear = srgb_to_linear(f32::from(b) / 255.0);
            assert_eq!(linear_to_srgb_u8(linear), b);
        }
    }

    #[test]
    fn base_color_chain_keeps_constant_color() {
        let color = [200u8, 100, 30, 128];
        let png = encode_rgba(64, 64, color);
        let image = decode_png(&png, 1024 * 1024).expect("constant PNG decodes");
        let chain = process_base_color(&image).expect("base color processes");
        assert_eq!(chain.format, TexelFormat::Rgba8Srgb);
        assert_eq!(chain.levels.len(), 7);
        let mut expected_side = 64u32;
        for level in &chain.levels {
            assert_eq!(level.width, expected_side);
            assert_eq!(level.height, expected_side);
            assert_eq!(level.bytes.len(), (expected_side * expected_side * 4) as usize);
            for pixel in level.bytes.as_chunks::<4>().0 {
                assert_eq!(*pixel, color);
            }
            expected_side = (expected_side / 2).max(1);
        }
    }
}
