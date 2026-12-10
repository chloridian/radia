use std::io::{BufRead, Cursor, Seek};

use png::{BitDepth, ColorType, Decoder, Limits, Transformations};

use super::{MAX_SOURCE_SIDE, TextureError};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleDepth {
    Eight,
    Sixteen,
}

impl SampleDepth {
    pub(super) fn bytes_per_sample(self) -> usize {
        match self {
            Self::Eight => 1,
            Self::Sixteen => 2,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageHeader {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub depth: SampleDepth,
}

impl ImageHeader {
    pub(crate) fn byte_len(self) -> u64 {
        u64::from(self.width)
            .saturating_mul(u64::from(self.height))
            .saturating_mul(u64::from(self.channels))
            .saturating_mul(self.depth.bytes_per_sample() as u64)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedImage {
    header: ImageHeader,
    bytes: Vec<u8>,
}

impl DecodedImage {
    pub(super) fn row_bytes(&self, y: u32) -> &[u8] {
        let stride = self.row_stride();
        let start = (y as usize).saturating_mul(stride);
        let end = start.saturating_add(stride).min(self.bytes.len());
        self.bytes.get(start..end).unwrap_or(&[])
    }

    #[cfg(test)]
    pub(super) fn texel(&self, x: u32, y: u32) -> [f32; 4] {
        let row = self.row_bytes(y);
        let pixel_bytes = usize::from(self.header.channels) * self.header.depth.bytes_per_sample();
        let offset = (x as usize).saturating_mul(pixel_bytes);
        let slice = row.get(offset..offset.saturating_add(pixel_bytes)).unwrap_or(&[]);
        decode_pixel(slice, self.header.channels, self.header.depth)
    }

    pub(super) fn row(&self, y: u32, out: &mut [[f32; 4]]) {
        let row = self.row_bytes(y);
        let channels = self.header.channels;
        let depth = self.header.depth;
        let pixel_bytes = usize::from(channels) * depth.bytes_per_sample();
        for (pixel, dst) in row.chunks_exact(pixel_bytes).zip(out.iter_mut()) {
            *dst = decode_pixel(pixel, channels, depth);
        }
    }

    #[must_use]
    pub fn header(&self) -> ImageHeader {
        self.header
    }

    fn row_stride(&self) -> usize {
        (self.header.width as usize)
            * usize::from(self.header.channels)
            * self.header.depth.bytes_per_sample()
    }
}

pub fn read_header<R: BufRead + Seek>(source: R) -> Result<ImageHeader, TextureError> {
    let mut decoder = Decoder::new_with_limits(source, Limits { bytes: usize::MAX });
    decoder.set_transformations(Transformations::EXPAND);
    let reader = decoder.read_info().map_err(|err| TextureError::Decode(err.to_string()))?;
    header_from_reader(&reader)
}

pub fn decode_png(png: &[u8], limit_bytes: usize) -> Result<DecodedImage, TextureError> {
    let mut decoder = Decoder::new_with_limits(Cursor::new(png), Limits { bytes: limit_bytes });
    decoder.set_transformations(Transformations::EXPAND);
    let mut reader = decoder.read_info().map_err(|err| TextureError::Decode(err.to_string()))?;
    let header = header_from_reader(&reader)?;
    let needed = match reader.output_buffer_size() {
        Some(size) if size <= limit_bytes => size,
        Some(size) => {
            return Err(TextureError::OverLimit { needed: size as u64, limit: limit_bytes as u64 });
        }
        None => {
            return Err(TextureError::OverLimit {
                needed: header.byte_len(),
                limit: limit_bytes as u64,
            });
        }
    };
    let mut bytes = vec![0u8; needed];
    let info =
        reader.next_frame(&mut bytes).map_err(|err| TextureError::Decode(err.to_string()))?;
    bytes.truncate(info.buffer_size());
    Ok(DecodedImage { header, bytes })
}

fn header_from_reader<R: BufRead + Seek>(
    reader: &png::Reader<R>,
) -> Result<ImageHeader, TextureError> {
    let info = reader.info();
    if info.width == 0
        || info.height == 0
        || info.width > MAX_SOURCE_SIDE
        || info.height > MAX_SOURCE_SIDE
    {
        return Err(TextureError::TooLarge { width: info.width, height: info.height });
    }
    let (color_type, bit_depth) = reader.output_color_type();
    let channels = match color_type {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        ColorType::Indexed => {
            return Err(TextureError::Decode("unexpected indexed output after EXPAND".to_owned()));
        }
    };
    let depth = match bit_depth {
        BitDepth::Eight => SampleDepth::Eight,
        BitDepth::Sixteen => SampleDepth::Sixteen,
        other => {
            return Err(TextureError::Decode(format!(
                "unexpected bit depth {other:?} after EXPAND"
            )));
        }
    };
    Ok(ImageHeader { width: info.width, height: info.height, channels, depth })
}

fn decode_pixel(slice: &[u8], channels: u8, depth: SampleDepth) -> [f32; 4] {
    match depth {
        SampleDepth::Eight => {
            let inv = 1.0 / 255.0;
            let s = |i: usize| f32::from(slice.get(i).copied().unwrap_or(0)) * inv;
            match channels {
                1 => {
                    let g = s(0);
                    [g, g, g, 1.0]
                }
                2 => {
                    let g = s(0);
                    [g, g, g, s(1)]
                }
                3 => [s(0), s(1), s(2), 1.0],
                _ => [s(0), s(1), s(2), s(3)],
            }
        }
        SampleDepth::Sixteen => {
            let inv = 1.0 / 65535.0;
            let s = |i: usize| {
                let b0 = slice.get(i * 2).copied().unwrap_or(0);
                let b1 = slice.get(i * 2 + 1).copied().unwrap_or(0);
                f32::from(u16::from_be_bytes([b0, b1])) * inv
            };
            match channels {
                1 => {
                    let g = s(0);
                    [g, g, g, 1.0]
                }
                2 => {
                    let g = s(0);
                    [g, g, g, s(1)]
                }
                3 => [s(0), s(1), s(2), 1.0],
                _ => [s(0), s(1), s(2), s(3)],
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        assert_matches,
        fs::{self, File},
        io::BufReader,
    };

    use png::{BitDepth, ColorType, Encoder};

    use super::{SampleDepth, TextureError, decode_png, read_header};
    use crate::test_dir::TempDir;

    fn encode_png(
        width: u32,
        height: u32,
        color_type: ColorType,
        bit_depth: BitDepth,
        data: &[u8],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        let mut encoder = Encoder::new(&mut out, width, height);
        encoder.set_color(color_type);
        encoder.set_depth(bit_depth);
        let mut writer = encoder.write_header().expect("valid PNG header");
        writer.write_image_data(data).expect("valid PNG image data");
        drop(writer);
        out
    }

    fn crc32(bytes: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for (i, entry) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *entry = c;
        }
        let mut crc = 0xffff_ffffu32;
        for &b in bytes {
            crc = table[((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
        }
        !crc
    }

    #[test]
    fn decode_png_rejects_oversized_header() {
        let mut png = encode_png(1, 1, ColorType::Rgba, BitDepth::Eight, &[10, 20, 30, 255]);
        png[16..20].copy_from_slice(&20_000u32.to_be_bytes());
        let crc = crc32(&png[12..29]);
        png[29..33].copy_from_slice(&crc.to_be_bytes());
        let err = decode_png(&png, 1024 * 1024).expect_err("oversized header must fail");
        assert_matches!(err, TextureError::TooLarge { width: 20_000, height: 1 });
    }

    #[test]
    fn decode_png_rejects_truncated_file() {
        let png = encode_png(8, 8, ColorType::Rgba, BitDepth::Eight, &vec![128; 8 * 8 * 4]);
        let truncated = &png[..png.len() / 2];
        let err = decode_png(truncated, 1024 * 1024).expect_err("truncated PNG must fail");
        assert_matches!(err, TextureError::Decode(_));
    }

    #[test]
    fn decode_png_rejects_over_limit() {
        let png = encode_png(64, 64, ColorType::Rgba, BitDepth::Eight, &vec![0; 64 * 64 * 4]);
        let err = decode_png(&png, 1000).expect_err("over-limit PNG must fail");
        assert_matches!(err, TextureError::OverLimit { needed: 16_384, limit: 1000 });
    }

    #[test]
    fn texel_normalizes_bit_depths() {
        struct Case {
            color_type: ColorType,
            bit_depth: BitDepth,
            data: &'static [u8],
            expected: [f32; 4],
            channels: u8,
            depth: SampleDepth,
        }
        let cases = [
            Case {
                color_type: ColorType::Grayscale,
                bit_depth: BitDepth::Eight,
                data: &[51],
                expected: [51.0 / 255.0, 51.0 / 255.0, 51.0 / 255.0, 1.0],
                channels: 1,
                depth: SampleDepth::Eight,
            },
            Case {
                color_type: ColorType::Grayscale,
                bit_depth: BitDepth::Sixteen,
                data: &[0xff, 0xff],
                expected: [1.0, 1.0, 1.0, 1.0],
                channels: 1,
                depth: SampleDepth::Sixteen,
            },
            Case {
                color_type: ColorType::GrayscaleAlpha,
                bit_depth: BitDepth::Eight,
                data: &[102, 204],
                expected: [102.0 / 255.0, 102.0 / 255.0, 102.0 / 255.0, 204.0 / 255.0],
                channels: 2,
                depth: SampleDepth::Eight,
            },
            Case {
                color_type: ColorType::Rgb,
                bit_depth: BitDepth::Eight,
                data: &[255, 128, 0],
                expected: [1.0, 128.0 / 255.0, 0.0, 1.0],
                channels: 3,
                depth: SampleDepth::Eight,
            },
            Case {
                color_type: ColorType::Rgba,
                bit_depth: BitDepth::Eight,
                data: &[10, 20, 30, 40],
                expected: [10.0 / 255.0, 20.0 / 255.0, 30.0 / 255.0, 40.0 / 255.0],
                channels: 4,
                depth: SampleDepth::Eight,
            },
        ];
        for case in cases {
            let png = encode_png(1, 1, case.color_type, case.bit_depth, case.data);
            let image = decode_png(&png, 1024).expect("test PNG decodes");
            assert_eq!(image.header().channels, case.channels);
            assert_eq!(image.header().depth, case.depth);
            let actual = image.texel(0, 0);
            for i in 0..4 {
                assert!((actual[i] - case.expected[i]).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn read_header_reads_from_a_file() {
        let dir = TempDir::new();
        let path = dir.0.join("sample.png");
        let png = encode_png(4, 3, ColorType::Rgb, BitDepth::Eight, &[64; 4 * 3 * 3]);
        fs::write(&path, png).expect("write test PNG");
        let file = File::open(&path).expect("open test PNG");
        let header = read_header(BufReader::new(file)).expect("read PNG header from file");
        assert_eq!(header.width, 4);
        assert_eq!(header.height, 3);
        assert_eq!(header.channels, 3);
    }
}
