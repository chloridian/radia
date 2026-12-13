use std::io::Cursor;

use exr::{
    meta::MetaData,
    prelude::{ReadChannels, ReadLayers, f16, read},
};
use thiserror::Error;

pub const MAX_HDR_BYTES: usize = 64 * 1024 * 1024;
pub const MAX_HDR_WIDTH: u32 = 8192;
pub const MAX_HDR_HEIGHT: u32 = 4096;

const MAX_HDR_PIXELS: u64 = MAX_HDR_WIDTH as u64 * MAX_HDR_HEIGHT as u64;
const MAX_HDR_RADIANCE: f32 = 65_000.0;
const MAX_RADIANCE_HEADER_BYTES: usize = 4096;
const MAX_RESOLUTION_LINE_BYTES: usize = 128;
const EXR_MAGIC: [u8; 4] = [0x76, 0x2F, 0x31, 0x01];
const RADIANCE_MAGIC: &[u8] = b"#?RADIANCE";
const RGBE_MAGIC: &[u8] = b"#?RGBE";
const ALPHA_ONE_F16: [u8; 2] = 0x3C00_u16.to_le_bytes();

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedHdr {
    pub width: u32,
    pub height: u32,
    pub rgba16f: Vec<u8>,
}

#[derive(Debug, Error)]
pub enum HdrError {
    #[error("environment map is {bytes} bytes, over the {limit}-byte limit")]
    TooLarge { bytes: usize, limit: usize },
    #[error("unsupported environment map format (expected Radiance .hdr or OpenEXR .exr)")]
    UnsupportedFormat,
    #[error("invalid environment map dimensions {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("invalid environment map header: {0}")]
    InvalidHeader(String),
    #[error("decoding environment map failed: {0}")]
    Decode(String),
}

pub fn decode_environment_map(bytes: &[u8]) -> Result<DecodedHdr, HdrError> {
    if bytes.len() > MAX_HDR_BYTES {
        return Err(HdrError::TooLarge { bytes: bytes.len(), limit: MAX_HDR_BYTES });
    }
    if bytes.starts_with(&EXR_MAGIC) {
        decode_exr(bytes)
    } else if bytes.starts_with(RADIANCE_MAGIC) || bytes.starts_with(RGBE_MAGIC) {
        decode_radiance_hdr(bytes)
    } else {
        Err(HdrError::UnsupportedFormat)
    }
}

fn decode_exr(bytes: &[u8]) -> Result<DecodedHdr, HdrError> {
    let meta = MetaData::read_from_buffered(Cursor::new(bytes), false)
        .map_err(|error| HdrError::InvalidHeader(error.to_string()))?;
    let Some(header) = meta.headers.first() else {
        return Err(HdrError::InvalidHeader("OpenEXR file has no layers".to_owned()));
    };
    if header.deep {
        return Err(HdrError::InvalidHeader("deep OpenEXR data isn't supported".to_owned()));
    }
    let width = u32::try_from(header.layer_size.x()).unwrap_or(u32::MAX);
    let height = u32::try_from(header.layer_size.y()).unwrap_or(u32::MAX);
    validate_dimensions(width, height)?;

    let has_channel = |target: u8| {
        header.channels.list.iter().any(|channel| {
            let name = channel.name.as_slice();
            name.len() == 1 && name[0].eq_ignore_ascii_case(&target)
        })
    };
    if !has_channel(b'R') || !has_channel(b'G') || !has_channel(b'B') {
        return Err(HdrError::InvalidHeader(
            "OpenEXR first layer must contain R, G, and B channels".to_owned(),
        ));
    }

    let width_usize = width as usize;
    let height_usize = height as usize;
    let expected_bytes = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(8))
        .ok_or(HdrError::InvalidDimensions { width, height })?;

    let image = read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            move |_resolution, _channels| vec![0u8; expected_bytes],
            move |pixels, position, (r, g, b, _a): (f32, f32, f32, f32)| {
                let Some(row_start) = position.y().checked_mul(width_usize) else {
                    return;
                };
                let Some(pixel_index) = row_start.checked_add(position.x()) else {
                    return;
                };
                let Some(offset) = pixel_index.checked_mul(8) else {
                    return;
                };
                if let Some(slot) = pixels.get_mut(offset..offset + 8) {
                    write_rgba16f(slot, r, g, b);
                }
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_buffered(Cursor::new(bytes))
        .map_err(|error| HdrError::Decode(error.to_string()))?;

    let decoded_size = image.layer_data.size;
    if decoded_size.x() != width_usize || decoded_size.y() != height_usize {
        return Err(HdrError::Decode("OpenEXR layer dimensions didn't match header".to_owned()));
    }
    Ok(DecodedHdr { width, height, rgba16f: image.layer_data.channel_data.pixels })
}

fn decode_radiance_hdr(bytes: &[u8]) -> Result<DecodedHdr, HdrError> {
    let header_limit = bytes.len().min(MAX_RADIANCE_HEADER_BYTES);
    let mut pos = 0usize;
    let mut first_line = true;
    let mut format_ok = false;
    let mut header_terminated = false;

    while pos < header_limit {
        let Some(rel_nl) = bytes[pos..header_limit].iter().position(|&byte| byte == b'\n') else {
            break;
        };
        let mut line = &bytes[pos..pos + rel_nl];
        if line.ends_with(b"\r") {
            line = &line[..line.len() - 1];
        }
        pos += rel_nl + 1;

        if first_line {
            first_line = false;
            if !line.starts_with(RADIANCE_MAGIC) && !line.starts_with(RGBE_MAGIC) {
                return Err(HdrError::UnsupportedFormat);
            }
            continue;
        }
        if line.is_empty() {
            header_terminated = true;
            break;
        }
        if line.starts_with(b"#") {
            continue;
        }
        if let Ok(text) = str::from_utf8(line)
            && let Some((key, value)) = text.split_once('=')
            && key.trim() == "FORMAT"
        {
            if value.trim() == "32-bit_rle_rgbe" {
                format_ok = true;
            } else {
                return Err(HdrError::InvalidHeader(
                    "only FORMAT=32-bit_rle_rgbe is supported".to_owned(),
                ));
            }
        }
    }

    if !header_terminated {
        return Err(HdrError::InvalidHeader(
            "Radiance header exceeds 4 KiB or is missing blank terminator".to_owned(),
        ));
    }
    if !format_ok {
        return Err(HdrError::InvalidHeader(
            "Radiance header is missing FORMAT=32-bit_rle_rgbe".to_owned(),
        ));
    }

    let res_limit = bytes.len().min(pos + MAX_RESOLUTION_LINE_BYTES);
    let Some(rel_nl) = bytes[pos..res_limit].iter().position(|&byte| byte == b'\n') else {
        return Err(HdrError::InvalidHeader("missing Radiance resolution line".to_owned()));
    };
    let mut res_line = &bytes[pos..pos + rel_nl];
    if res_line.ends_with(b"\r") {
        res_line = &res_line[..res_line.len() - 1];
    }
    pos += rel_nl + 1;

    let res_text = str::from_utf8(res_line)
        .map_err(|_| HdrError::InvalidHeader("resolution line isn't valid UTF-8".to_owned()))?;
    let tokens: Vec<&str> = res_text.split_ascii_whitespace().collect();
    if tokens.len() != 4 || tokens[0] != "-Y" || tokens[2] != "+X" {
        return Err(HdrError::InvalidHeader(
            "Radiance resolution must use standard -Y <height> +X <width> orientation".to_owned(),
        ));
    }
    let height: u32 = tokens[1]
        .parse()
        .map_err(|_| HdrError::InvalidHeader("invalid Radiance height".to_owned()))?;
    let width: u32 = tokens[3]
        .parse()
        .map_err(|_| HdrError::InvalidHeader("invalid Radiance width".to_owned()))?;
    validate_dimensions(width, height)?;

    let width_usize = width as usize;
    let height_usize = height as usize;
    let expected_bytes = width_usize
        .checked_mul(height_usize)
        .and_then(|pixels| pixels.checked_mul(8))
        .ok_or(HdrError::InvalidDimensions { width, height })?;

    let mut data = &bytes[pos..];
    let mut scanline = vec![[0u8; 4]; width_usize];
    let mut rgba16f = Vec::with_capacity(expected_bytes);

    for _ in 0..height_usize {
        if is_adaptive_rle(data, width_usize) {
            data = &data[4..];
            decode_adaptive_rle_scanline(&mut data, &mut scanline)?;
        } else {
            decode_legacy_or_raw_scanline(&mut data, &mut scanline)?;
        }
        for &[r, g, b, e] in &scanline {
            let (rf, gf, bf) = rgbe_to_rgb(r, g, b, e);
            let mut texel = [0u8; 8];
            write_rgba16f(&mut texel, rf, gf, bf);
            rgba16f.extend_from_slice(&texel);
        }
    }

    Ok(DecodedHdr { width, height, rgba16f })
}

fn is_adaptive_rle(data: &[u8], width: usize) -> bool {
    if !(8..=0x7FFF).contains(&width) || data.len() < 4 {
        return false;
    }
    data[0] == 2
        && data[1] == 2
        && (data[2] & 0x80) == 0
        && ((usize::from(data[2]) << 8) | usize::from(data[3])) == width
}

fn decode_adaptive_rle_scanline(
    data: &mut &[u8],
    scanline: &mut [[u8; 4]],
) -> Result<(), HdrError> {
    let width = scanline.len();
    for channel in 0..4 {
        let mut x = 0usize;
        while x < width {
            let code = take_byte(data)?;
            if code > 128 {
                let run = usize::from(code - 128);
                let value = take_byte(data)?;
                let end = x
                    .checked_add(run)
                    .filter(|&end| end <= width)
                    .ok_or_else(|| HdrError::Decode("RLE run exceeds scanline width".to_owned()))?;
                for pixel in &mut scanline[x..end] {
                    pixel[channel] = value;
                }
                x = end;
            } else if code > 0 {
                let count = usize::from(code);
                let end = x.checked_add(count).filter(|&end| end <= width).ok_or_else(|| {
                    HdrError::Decode("RLE literal exceeds scanline width".to_owned())
                })?;
                let literals = take_bytes(data, count)?;
                for (pixel, &value) in scanline[x..end].iter_mut().zip(literals) {
                    pixel[channel] = value;
                }
                x = end;
            } else {
                return Err(HdrError::Decode("zero-length RLE packet in scanline".to_owned()));
            }
        }
    }
    Ok(())
}

fn decode_legacy_or_raw_scanline(
    data: &mut &[u8],
    scanline: &mut [[u8; 4]],
) -> Result<(), HdrError> {
    let width = scanline.len();
    let mut x = 0usize;
    let mut rshift = 0u32;
    while x < width {
        let tuple = take_bytes(data, 4)?;
        let pixel = [tuple[0], tuple[1], tuple[2], tuple[3]];
        if pixel[0] == 1 && pixel[1] == 1 && pixel[2] == 1 {
            if x == 0 || rshift >= 24 {
                return Err(HdrError::Decode("invalid legacy RLE marker in scanline".to_owned()));
            }
            let repeat = usize::from(pixel[3]) << rshift;
            let end = x.checked_add(repeat).filter(|&end| repeat > 0 && end <= width).ok_or_else(
                || HdrError::Decode("legacy RLE run exceeds scanline width".to_owned()),
            )?;
            let prev = scanline[x - 1];
            scanline[x..end].fill(prev);
            x = end;
            rshift += 8;
        } else {
            scanline[x] = pixel;
            x += 1;
            rshift = 0;
        }
    }
    Ok(())
}

fn take_byte(data: &mut &[u8]) -> Result<u8, HdrError> {
    let Some((&first, rest)) = data.split_first() else {
        return Err(HdrError::Decode("unexpected end of Radiance pixel data".to_owned()));
    };
    *data = rest;
    Ok(first)
}

fn take_bytes<'a>(data: &mut &'a [u8], count: usize) -> Result<&'a [u8], HdrError> {
    let Some((head, tail)) = data.split_at_checked(count) else {
        return Err(HdrError::Decode("unexpected end of Radiance pixel data".to_owned()));
    };
    *data = tail;
    Ok(head)
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), HdrError> {
    if width == 0
        || height == 0
        || width > MAX_HDR_WIDTH
        || height > MAX_HDR_HEIGHT
        || u64::from(width) * u64::from(height) > MAX_HDR_PIXELS
    {
        return Err(HdrError::InvalidDimensions { width, height });
    }
    Ok(())
}

fn rgbe_to_rgb(r: u8, g: u8, b: u8, e: u8) -> (f32, f32, f32) {
    if e == 0 {
        return (0.0, 0.0, 0.0);
    }
    let scale = (f32::from(e) - 136.0).exp2();
    (f32::from(r) * scale, f32::from(g) * scale, f32::from(b) * scale)
}

fn sanitize_radiance(value: f32) -> f32 {
    if value.is_finite() { value.clamp(0.0, MAX_HDR_RADIANCE) } else { 0.0 }
}

fn write_rgba16f(dst: &mut [u8], r: f32, g: f32, b: f32) {
    let r16 = f16::from_f32(sanitize_radiance(r)).to_le_bytes();
    let g16 = f16::from_f32(sanitize_radiance(g)).to_le_bytes();
    let b16 = f16::from_f32(sanitize_radiance(b)).to_le_bytes();
    dst[0..2].copy_from_slice(&r16);
    dst[2..4].copy_from_slice(&g16);
    dst[4..6].copy_from_slice(&b16);
    dst[6..8].copy_from_slice(&ALPHA_ONE_F16);
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use exr::prelude::{Image, SpecificChannels, Vec2, WritableImage};

    use super::*;

    fn decode_f16_pixel(bytes: &[u8], index: usize) -> [f32; 4] {
        let offset = index * 8;
        [
            f16::from_le_bytes([bytes[offset], bytes[offset + 1]]).to_f32(),
            f16::from_le_bytes([bytes[offset + 2], bytes[offset + 3]]).to_f32(),
            f16::from_le_bytes([bytes[offset + 4], bytes[offset + 5]]).to_f32(),
            f16::from_le_bytes([bytes[offset + 6], bytes[offset + 7]]).to_f32(),
        ]
    }

    fn build_uncompressed_hdr(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes =
            format!("#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y {height} +X {width}\n").into_bytes();
        for pixel in pixels {
            bytes.extend_from_slice(pixel);
        }
        bytes
    }

    fn build_adaptive_rle_hdr(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
        let mut bytes =
            format!("#?RGBE\n# comment\nFORMAT=32-bit_rle_rgbe\n\n-Y {height} +X {width}\n")
                .into_bytes();
        let w = width as usize;
        for row in 0..height as usize {
            bytes.extend_from_slice(&[2, 2, (width >> 8) as u8, (width & 0xFF) as u8]);
            for channel in 0..4 {
                let first = pixels[row * w][channel];
                if (0..w).all(|x| pixels[row * w + x][channel] == first) && w <= 127 {
                    bytes.push(128 + w as u8);
                    bytes.push(first);
                } else {
                    bytes.push(w as u8);
                    for x in 0..w {
                        bytes.push(pixels[row * w + x][channel]);
                    }
                }
            }
        }
        bytes
    }

    fn write_exr_bytes(width: usize, height: usize, pixels: &[[f32; 3]]) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        let image = Image::from_channels(
            (width, height),
            SpecificChannels::rgb(|position: Vec2<usize>| {
                let [r, g, b] = pixels[position.y() * width + position.x()];
                (r, g, b)
            }),
        );
        image.write().to_buffered(&mut out).expect("encoding test EXR failed");
        out.into_inner()
    }

    #[test]
    fn decode_uncompressed_and_rle_hdr_matches_expected_radiance() {
        let rgbe_one_half_quarter = [128, 64, 32, 129];
        let rgbe_eight = [128, 128, 128, 132];
        let raw_pixels = [rgbe_one_half_quarter, rgbe_eight, [0, 0, 0, 0], rgbe_one_half_quarter];
        let raw = build_uncompressed_hdr(2, 2, &raw_pixels);
        let decoded_raw = decode_environment_map(&raw).expect("uncompressed hdr decode failed");
        assert_eq!(decoded_raw.width, 2);
        assert_eq!(decoded_raw.height, 2);
        assert_eq!(decoded_raw.rgba16f.len(), 2 * 2 * 8);
        assert_eq!(decode_f16_pixel(&decoded_raw.rgba16f, 0), [1.0, 0.5, 0.25, 1.0]);
        assert_eq!(decode_f16_pixel(&decoded_raw.rgba16f, 1), [8.0, 8.0, 8.0, 1.0]);
        assert_eq!(decode_f16_pixel(&decoded_raw.rgba16f, 2), [0.0, 0.0, 0.0, 1.0]);

        let rle_pixels: Vec<[u8; 4]> = (0..16)
            .map(|index| if index < 8 { rgbe_one_half_quarter } else { rgbe_eight })
            .collect();
        let rle = build_adaptive_rle_hdr(8, 2, &rle_pixels);
        let decoded_rle = decode_environment_map(&rle).expect("adaptive rle hdr decode failed");
        assert_eq!(decoded_rle.width, 8);
        assert_eq!(decoded_rle.height, 2);
        assert_eq!(decoded_rle.rgba16f.len(), 8 * 2 * 8);
        assert_eq!(decode_f16_pixel(&decoded_rle.rgba16f, 0), [1.0, 0.5, 0.25, 1.0]);
        assert_eq!(decode_f16_pixel(&decoded_rle.rgba16f, 8), [8.0, 8.0, 8.0, 1.0]);
    }

    #[test]
    fn decode_exr_round_trip_matches_expected_radiance() {
        let pixels =
            [[1.0, 0.5, 0.25], [12.5, 0.0, 4.0], [100.0, 200.0, 300.0], [0.125, 2.0, 16.0]];
        let exr_bytes = write_exr_bytes(2, 2, &pixels);
        let decoded = decode_environment_map(&exr_bytes).expect("EXR decode failed");
        assert_eq!(decoded.width, 2);
        assert_eq!(decoded.height, 2);
        assert_eq!(decoded.rgba16f.len(), 2 * 2 * 8);
        for (index, [er, eg, eb]) in pixels.into_iter().enumerate() {
            let [r, g, b, a] = decode_f16_pixel(&decoded.rgba16f, index);
            assert!((r - er).abs() <= 0.1, "pixel {index} r: {r} vs {er}");
            assert!((g - eg).abs() <= 0.1, "pixel {index} g: {g} vs {eg}");
            assert!((b - eb).abs() <= 0.1, "pixel {index} b: {b} vs {eb}");
            assert_eq!(a, 1.0);
        }
    }

    #[test]
    fn decode_rejects_corrupt_oversized_and_unknown_magic() {
        assert_matches!(decode_environment_map(b"not an hdr"), Err(HdrError::UnsupportedFormat));

        let oversized = vec![0u8; MAX_HDR_BYTES + 1];
        assert_matches!(decode_environment_map(&oversized), Err(HdrError::TooLarge { .. }));

        let missing_format = b"#?RADIANCE\n\n-Y 1 +X 1\n\x80\x80\x80\x81";
        assert_matches!(decode_environment_map(missing_format), Err(HdrError::InvalidHeader(_)));

        let bad_dims = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 4097 +X 8192\n";
        assert_matches!(
            decode_environment_map(bad_dims),
            Err(HdrError::InvalidDimensions { width: 8192, height: 4097 })
        );

        let truncated = b"#?RADIANCE\nFORMAT=32-bit_rle_rgbe\n\n-Y 2 +X 2\n\x80\x80\x80\x81";
        assert_matches!(decode_environment_map(truncated), Err(HdrError::Decode(_)));

        let mut corrupt_exr = EXR_MAGIC.to_vec();
        corrupt_exr.extend_from_slice(&[0xFF; 32]);
        assert_matches!(decode_environment_map(&corrupt_exr), Err(HdrError::InvalidHeader(_)));
    }

    #[test]
    fn decode_clamps_non_finite_and_negative_values() {
        let pixels = [[-5.0, f32::NAN, f32::INFINITY], [f32::NEG_INFINITY, 100_000.0, 2.0]];
        let exr_bytes = write_exr_bytes(2, 1, &pixels);
        let decoded = decode_environment_map(&exr_bytes).expect("EXR decode failed");
        let p0 = decode_f16_pixel(&decoded.rgba16f, 0);
        let p1 = decode_f16_pixel(&decoded.rgba16f, 1);
        assert_eq!(p0, [0.0, 0.0, 0.0, 1.0]);
        assert_eq!(p1[0], 0.0);
        assert!(
            p1[1].is_finite() && p1[1] <= MAX_HDR_RADIANCE && p1[1] >= 64_900.0,
            "p1[1]={}",
            p1[1]
        );
        assert_eq!(p1[2], 2.0);
        assert_eq!(p1[3], 1.0);

        let hdr_with_maximum_exponent = build_uncompressed_hdr(1, 1, &[[255, 128, 0, 255]]);
        let decoded_maximum_exponent =
            decode_environment_map(&hdr_with_maximum_exponent).expect("HDR clamp decode failed");
        let clamped_pixel = decode_f16_pixel(&decoded_maximum_exponent.rgba16f, 0);
        assert!(
            clamped_pixel[0].is_finite()
                && clamped_pixel[0] <= MAX_HDR_RADIANCE
                && clamped_pixel[0] >= 64_900.0
        );
        assert!(
            clamped_pixel[1].is_finite()
                && clamped_pixel[1] <= MAX_HDR_RADIANCE
                && clamped_pixel[1] >= 64_900.0
        );
        assert_eq!(clamped_pixel[2], 0.0);
        assert_eq!(clamped_pixel[3], 1.0);
    }
}
