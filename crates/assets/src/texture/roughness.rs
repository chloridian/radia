use std::ptr;

use super::{
    DecodedImage, MAX_ADDED_ALPHA_SQUARED, MipChain, MipLevel, NormalLengths, TexelFormat,
    TextureError,
    filter::{Plane, resample, resample_from_rows},
    size::mip_sizes,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    R,
    G,
    B,
    A,
}

impl Channel {
    fn index(self) -> usize {
        match self {
            Self::R => 0,
            Self::G => 1,
            Self::B => 2,
            Self::A => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelSource<'a> {
    pub image: &'a DecodedImage,
    pub channel: Channel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bake {
    Applied,
    NoNormalMap,
    SizeMismatch { normal: (u32, u32), roughness: (u32, u32) },
}

pub fn process_roughness_metallic(
    roughness: ChannelSource<'_>,
    metallic: ChannelSource<'_>,
    normal: Option<&NormalLengths>,
) -> Result<(MipChain, Bake), TextureError> {
    let r_header = roughness.image.header();
    let m_header = metallic.image.header();
    if r_header.width != m_header.width || r_header.height != m_header.height {
        return Err(TextureError::ChannelSizes {
            roughness: (r_header.width, r_header.height),
            metallic: (m_header.width, m_header.height),
        });
    }
    let sizes = mip_sizes(r_header.width, r_header.height);
    let (l0_w, l0_h) = sizes[0];
    let bake = match normal {
        None => Bake::NoNormalMap,
        Some(lengths) => {
            let normal_size = lengths.level0_size();
            if normal_size == (l0_w, l0_h) {
                Bake::Applied
            } else {
                Bake::SizeMismatch { normal: normal_size, roughness: (l0_w, l0_h) }
            }
        }
    };
    let active_normal = if bake == Bake::Applied { normal } else { None };
    let mut plane = build_level0(roughness, metallic, l0_w, l0_h);
    if l0_w != r_header.width || l0_h != r_header.height {
        plane.clamp_unit();
    }
    let mut levels = Vec::with_capacity(sizes.len());
    levels.push(encode_level(&plane, active_normal.map(|n| n.level(0))));
    for (index, &(w, h)) in sizes.iter().enumerate().skip(1) {
        let mut next = resample(&plane, w, h);
        next.clamp_unit();
        levels.push(encode_level(&next, active_normal.map(|n| n.level(index))));
        plane = next;
    }
    Ok((MipChain { format: TexelFormat::Rg8, levels }, bake))
}

fn build_level0(
    roughness: ChannelSource<'_>,
    metallic: ChannelSource<'_>,
    dst_w: u32,
    dst_h: u32,
) -> Plane {
    let header = roughness.image.header();
    let r_idx = roughness.channel.index();
    let m_idx = metallic.channel.index();
    let same_image = ptr::eq(roughness.image, metallic.image);
    let mut r_row = vec![[0.0f32; 4]; header.width as usize];
    let mut m_row = if same_image { Vec::new() } else { vec![[0.0f32; 4]; header.width as usize] };
    resample_from_rows(header.width, header.height, dst_w, dst_h, 2, |y, dst| {
        roughness.image.row(y, &mut r_row);
        if same_image {
            for (src, out) in r_row.iter().zip(dst.as_chunks_mut::<2>().0) {
                out[0] = src[r_idx];
                out[1] = src[m_idx];
            }
        } else {
            metallic.image.row(y, &mut m_row);
            for ((r_px, m_px), out) in
                r_row.iter().zip(m_row.iter()).zip(dst.as_chunks_mut::<2>().0)
            {
                out[0] = r_px[r_idx];
                out[1] = m_px[m_idx];
            }
        }
    })
}

fn encode_level(plane: &Plane, normal_lengths: Option<&[f32]>) -> MipLevel {
    let mut bytes = Vec::with_capacity(plane.data.len());
    match normal_lengths {
        Some(lengths) => {
            for (pixel, &r) in plane.data.as_chunks::<2>().0.iter().zip(lengths.iter()) {
                let baked = bake_roughness(pixel[0], r);
                bytes.push(to_u8(baked));
                bytes.push(to_u8(pixel[1]));
            }
        }
        None => {
            for pixel in plane.data.as_chunks::<2>().0 {
                bytes.push(to_u8(pixel[0]));
                bytes.push(to_u8(pixel[1]));
            }
        }
    }
    MipLevel { width: plane.width, height: plane.height, bytes }
}

fn bake_roughness(p: f32, r: f32) -> f32 {
    let added = added_alpha_squared(r);
    if added == 0.0 {
        return p;
    }
    let alpha = p * p;
    let alpha_sq = alpha * alpha + added;
    alpha_sq.powf(0.25).min(1.0)
}

fn added_alpha_squared(r: f32) -> f32 {
    if r >= 1.0 {
        0.0
    } else if r <= 0.0 {
        MAX_ADDED_ALPHA_SQUARED
    } else {
        let kappa = (3.0 * r - r * r * r) / (1.0 - r * r);
        (2.0 / kappa).min(MAX_ADDED_ALPHA_SQUARED)
    }
}

fn to_u8(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use png::{BitDepth, ColorType, Encoder};

    use super::{
        Bake, Channel, ChannelSource, MAX_ADDED_ALPHA_SQUARED, TextureError, added_alpha_squared,
        process_roughness_metallic,
    };
    use crate::texture::{decode_png, process_normal};

    fn encode_rgb(width: u32, height: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(ColorType::Rgb);
        encoder.set_depth(BitDepth::Eight);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(data).expect("valid PNG data");
        drop(writer);
        out
    }

    fn constant_rgb(width: u32, height: u32, color: [u8; 3]) -> Vec<u8> {
        let mut data = Vec::with_capacity((width * height * 3) as usize);
        for _ in 0..(width * height) {
            data.extend_from_slice(&color);
        }
        encode_rgb(width, height, &data)
    }

    fn encode_normal_component(v: f32) -> u8 {
        ((v * 0.5 + 0.5).clamp(0.0, 1.0) * 255.0).round() as u8
    }

    #[test]
    fn added_alpha_squared_follows_vmf_fit() {
        let cases = [
            (1.0f32, 0.0f32, 1e-6f32),
            (1.2, 0.0, 1e-6),
            (0.0, MAX_ADDED_ALPHA_SQUARED, 1e-6),
            (0.99, 0.0199, 1e-4),
            (0.5, MAX_ADDED_ALPHA_SQUARED, 1e-6),
        ];
        for (r, expected, tol) in cases {
            let actual = added_alpha_squared(r);
            assert!((actual - expected).abs() < tol);
        }
    }

    #[test]
    fn flat_normals_leave_roughness_unchanged() {
        let rm_png = constant_rgb(64, 64, [0, 102, 200]);
        let rm_img = decode_png(&rm_png, 1024 * 1024).expect("rm PNG decodes");
        let normal_png = constant_rgb(64, 64, [128, 128, 255]);
        let normal_img = decode_png(&normal_png, 1024 * 1024).expect("normal PNG decodes");
        let normal = process_normal(&normal_img).expect("flat normal processes");
        let r_src = ChannelSource { image: &rm_img, channel: Channel::G };
        let m_src = ChannelSource { image: &rm_img, channel: Channel::B };
        let (unbaked, unbaked_state) =
            process_roughness_metallic(r_src, m_src, None).expect("unbaked processes");
        let (baked, baked_state) = process_roughness_metallic(r_src, m_src, Some(&normal.lengths))
            .expect("baked processes");
        assert_eq!(unbaked_state, Bake::NoNormalMap);
        assert_eq!(baked_state, Bake::Applied);
        assert_eq!(baked, unbaked);
    }

    #[test]
    fn baked_roughness_never_drops() {
        let tilt = 30.0f32.to_radians();
        let (sin_t, cos_t) = tilt.sin_cos();
        let pos = [
            encode_normal_component(sin_t),
            encode_normal_component(0.0),
            encode_normal_component(cos_t),
        ];
        let neg = [
            encode_normal_component(-sin_t),
            encode_normal_component(0.0),
            encode_normal_component(cos_t),
        ];
        let mut normal_data = Vec::with_capacity(64 * 64 * 3);
        for y in 0..64 {
            for x in 0..64 {
                let n = if (x + y) % 2 == 0 { pos } else { neg };
                normal_data.extend_from_slice(&n);
            }
        }
        let normal_png = encode_rgb(64, 64, &normal_data);
        let normal_img = decode_png(&normal_png, 1024 * 1024).expect("normal PNG decodes");
        let normal = process_normal(&normal_img).expect("checkerboard normal processes");

        let rm_png = constant_rgb(64, 64, [0, 26, 0]);
        let rm_img = decode_png(&rm_png, 1024 * 1024).expect("rm PNG decodes");
        let r_src = ChannelSource { image: &rm_img, channel: Channel::G };
        let m_src = ChannelSource { image: &rm_img, channel: Channel::B };
        let (unbaked, _) = process_roughness_metallic(r_src, m_src, None).expect("unbaked");
        let (baked, state) =
            process_roughness_metallic(r_src, m_src, Some(&normal.lengths)).expect("baked");
        assert_eq!(state, Bake::Applied);
        let mut any_strictly_greater = false;
        for (level_idx, (b_lvl, u_lvl)) in
            baked.levels.iter().zip(unbaked.levels.iter()).enumerate()
        {
            for (b_px, u_px) in
                b_lvl.bytes.as_chunks::<2>().0.iter().zip(u_lvl.bytes.as_chunks::<2>().0.iter())
            {
                assert!(b_px[0] >= u_px[0]);
                if level_idx >= 1 && b_px[0] > u_px[0] {
                    any_strictly_greater = true;
                }
            }
        }
        assert!(any_strictly_greater);
    }

    #[test]
    fn bake_skips_mismatched_sizes() {
        let normal_png = constant_rgb(64, 64, [128, 128, 255]);
        let normal_img = decode_png(&normal_png, 1024 * 1024).expect("normal PNG decodes");
        let normal = process_normal(&normal_img).expect("normal processes");
        let rm_png = constant_rgb(32, 32, [0, 120, 50]);
        let rm_img = decode_png(&rm_png, 1024 * 1024).expect("rm PNG decodes");
        let r_src = ChannelSource { image: &rm_img, channel: Channel::G };
        let m_src = ChannelSource { image: &rm_img, channel: Channel::B };
        let (unbaked, _) = process_roughness_metallic(r_src, m_src, None).expect("unbaked");
        let (skipped, state) =
            process_roughness_metallic(r_src, m_src, Some(&normal.lengths)).expect("skipped");
        assert_eq!(state, Bake::SizeMismatch { normal: (64, 64), roughness: (32, 32) });
        assert_eq!(skipped, unbaked);
    }

    #[test]
    fn roughness_rejects_mismatched_channels() {
        let r_png = constant_rgb(64, 64, [0, 128, 0]);
        let m_png = constant_rgb(32, 32, [0, 0, 255]);
        let r_img = decode_png(&r_png, 1024 * 1024).expect("r PNG decodes");
        let m_img = decode_png(&m_png, 1024 * 1024).expect("m PNG decodes");
        let err = process_roughness_metallic(
            ChannelSource { image: &r_img, channel: Channel::G },
            ChannelSource { image: &m_img, channel: Channel::B },
            None,
        )
        .expect_err("mismatched channel sizes must fail");
        assert_matches!(
            err,
            TextureError::ChannelSizes { roughness: (64, 64), metallic: (32, 32) }
        );
    }
}
