use std::{env, fs};

use assets::{
    CancelToken, Channel, ChannelSource, CompiledTexture, CpuBudget, Importer, TextureJob,
    compress, decode_png, process_base_color, process_normal, process_roughness_metallic,
};
use divan::{Bencher, black_box};
use png::{BitDepth, ColorType, Encoder};

const SIDE: u32 = 4096;
const DECODE_LIMIT: usize = 256 * 1024 * 1024;

fn xorshift32(state: &mut u32) -> u32 {
    let mut x = *state;
    x ^= x << 13;
    x ^= x >> 17;
    x ^= x << 5;
    *state = x;
    x
}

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

fn synthetic_rgba_png() -> Vec<u8> {
    let mut state = 0x51a7_3c9du32;
    let mut data = vec![0u8; (SIDE * SIDE * 4) as usize];
    for y in 0..SIDE {
        let mut r = (y & 0xff) as u8;
        let mut g = ((y >> 4) & 0xff) as u8;
        let mut b = ((y.wrapping_mul(3)) & 0xff) as u8;
        for x in 0..SIDE {
            if x & 15 == 0 {
                let n = xorshift32(&mut state);
                r = r.wrapping_add((n & 7) as u8).wrapping_sub(3);
                g = g.wrapping_add(((n >> 8) & 7) as u8).wrapping_sub(3);
                b = b.wrapping_add(((n >> 16) & 7) as u8).wrapping_sub(3);
            }
            let idx = ((y * SIDE + x) * 4) as usize;
            data[idx] = r;
            data[idx + 1] = g;
            data[idx + 2] = b;
            data[idx + 3] = 255;
        }
    }
    encode_png(SIDE, SIDE, ColorType::Rgba, &data)
}

fn synthetic_normal_png() -> Vec<u8> {
    let mut state = 0x9e37_79b9u32;
    let mut data = vec![0u8; (SIDE * SIDE * 3) as usize];
    for y in 0..SIDE {
        let mut nx = 128u8;
        let mut ny = 128u8;
        for x in 0..SIDE {
            if x & 15 == 0 {
                let n = xorshift32(&mut state);
                nx = 128u8.wrapping_add(((n & 31) as u8).wrapping_sub(15));
                ny = 128u8.wrapping_add((((n >> 8) & 31) as u8).wrapping_sub(15));
            }
            let idx = ((y * SIDE + x) * 3) as usize;
            data[idx] = nx;
            data[idx + 1] = ny;
            data[idx + 2] = 240;
        }
    }
    encode_png(SIDE, SIDE, ColorType::Rgb, &data)
}

#[divan::bench(sample_count = 3, sample_size = 1)]
fn base_color_4k(bencher: Bencher) {
    let png = synthetic_rgba_png();
    bencher.bench(|| {
        let img = decode_png(black_box(&png), DECODE_LIMIT).expect("4K RGBA decodes");
        process_base_color(&img).expect("4K base color processes")
    });
}

#[divan::bench(sample_count = 3, sample_size = 1)]
fn normal_4k(bencher: Bencher) {
    let png = synthetic_normal_png();
    bencher.bench(|| {
        let img = decode_png(black_box(&png), DECODE_LIMIT).expect("4K normal decodes");
        process_normal(&img).expect("4K normal processes")
    });
}

#[divan::bench(sample_count = 3, sample_size = 1)]
fn roughness_metallic_4k(bencher: Bencher) {
    let rgba_png = synthetic_rgba_png();
    let normal_png = synthetic_normal_png();
    bencher.bench(|| {
        let rm_img = decode_png(black_box(&rgba_png), DECODE_LIMIT).expect("4K RGBA decodes");
        let normal_img =
            decode_png(black_box(&normal_png), DECODE_LIMIT).expect("4K normal decodes");
        let normal = process_normal(&normal_img).expect("4K normal processes");
        let r_src = ChannelSource { image: &rm_img, channel: Channel::G };
        let m_src = ChannelSource { image: &rm_img, channel: Channel::B };
        process_roughness_metallic(r_src, m_src, Some(&normal.lengths))
            .expect("4K roughness/metallic processes")
    });
}

#[divan::bench(sample_count = 3, sample_size = 1)]
fn compress_bc7_2k(bencher: Bencher) {
    let png = synthetic_rgba_png();
    let img = decode_png(&png, DECODE_LIMIT).expect("4K RGBA decodes");
    let chain = process_base_color(&img).expect("4K base color processes");
    let cancel = CancelToken::new();
    bencher.bench(|| compress(black_box(&chain), &cancel).expect("2K BC7 compresses"));
}

#[divan::bench(sample_count = 3, sample_size = 1)]
fn compress_bc5_2k(bencher: Bencher) {
    let png = synthetic_normal_png();
    let img = decode_png(&png, DECODE_LIMIT).expect("4K normal decodes");
    let normal = process_normal(&img).expect("4K normal processes");
    let cancel = CancelToken::new();
    bencher.bench(|| compress(black_box(&normal.chain), &cancel).expect("2K BC5 compresses"));
}

#[divan::bench]
fn texture_from_bytes_2k(bencher: Bencher) {
    let png = synthetic_rgba_png();
    let img = decode_png(&png, DECODE_LIMIT).expect("4K RGBA decodes");
    let chain = process_base_color(&img).expect("4K base color processes");
    let cancel = CancelToken::new();
    let compiled = compress(&chain, &cancel).expect("2K BC7 compresses");
    let bytes = compiled.to_bytes().expect("2K BC7 serializes");
    bencher.bench(|| CompiledTexture::from_bytes(black_box(&bytes)).expect("2K BC7 deserializes"));
}

#[divan::bench(sample_count = 3, sample_size = 1)]
fn import_base_color_4k(bencher: Bencher) {
    let dir = env::temp_dir().join("assets-bench-import");
    fs::create_dir_all(&dir).expect("creating bench temp folder failed");
    let image = dir.join("base_color_4k.png");
    fs::write(&image, synthetic_rgba_png()).expect("writing bench 4K PNG failed");
    let importer = Importer::new(None, CpuBudget::new(u64::MAX));
    let job = TextureJob::BaseColor { image };
    let cancel = CancelToken::new();
    bencher
        .bench(|| importer.import_texture(black_box(&job), &cancel).expect("4K import succeeds"));
}
