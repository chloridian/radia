use super::{
    DecodedImage, MipChain, MipLevel, TexelFormat, TextureError,
    filter::{Plane, resample, resample_from_rows},
    size::mip_sizes,
};

pub fn process_occlusion(image: &DecodedImage) -> Result<MipChain, TextureError> {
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
    Ok(MipChain { format: TexelFormat::R8, levels })
}

fn build_level0(image: &DecodedImage, dst_w: u32, dst_h: u32) -> Plane {
    let header = image.header();
    let mut row = vec![[0.0f32; 4]; header.width as usize];
    resample_from_rows(header.width, header.height, dst_w, dst_h, 1, |y, dst| {
        image.row(y, &mut row);
        for (src, out) in row.iter().zip(dst.iter_mut()) {
            *out = src[0];
        }
    })
}

fn encode_level(plane: &Plane) -> MipLevel {
    let bytes = plane.data.iter().map(|&v| to_u8(v)).collect();
    MipLevel { width: plane.width, height: plane.height, bytes }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use png::{BitDepth, ColorType, Encoder};

    use super::{TexelFormat, process_occlusion};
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

    #[test]
    fn occlusion_extracts_red_channel_linearly() {
        let mut rgb = Vec::with_capacity(16 * 16 * 3);
        for _ in 0..(16 * 16) {
            rgb.extend_from_slice(&[90, 200, 15]);
        }
        let png = encode_png(16, 16, ColorType::Rgb, &rgb);
        let image = decode_png(&png, 1024 * 1024).expect("RGB PNG decodes");
        let chain = process_occlusion(&image).expect("occlusion processes");
        assert_eq!(chain.format, TexelFormat::R8);
        assert_eq!(chain.levels.len(), 5);
        for level in &chain.levels {
            assert_eq!(level.bytes.len(), (level.width * level.height) as usize);
            assert!(level.bytes.iter().all(|&b| b == 90));
        }
    }

    #[test]
    fn occlusion_supports_grayscale_png() {
        let png = encode_png(8, 8, ColorType::Grayscale, &[175; 8 * 8]);
        let image = decode_png(&png, 1024 * 1024).expect("grayscale PNG decodes");
        let chain = process_occlusion(&image).expect("occlusion processes");
        assert_eq!(chain.format, TexelFormat::R8);
        assert!(chain.levels[0].bytes.iter().all(|&b| b == 175));
    }
}
