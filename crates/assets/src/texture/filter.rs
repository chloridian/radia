use std::f64::consts::PI;

use super::LANCZOS_LOBES;

pub(super) struct Plane {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) channels: usize,
    pub(super) data: Vec<f32>,
}

impl Plane {
    pub(super) fn clamp_unit(&mut self) {
        for value in &mut self.data {
            *value = value.clamp(0.0, 1.0);
        }
    }
}

struct Tap {
    first: i64,
    start: usize,
    len: usize,
}

struct AxisKernel {
    src_len: i64,
    taps: Vec<Tap>,
    weights: Vec<f32>,
}

impl AxisKernel {
    fn new(src: u32, dst: u32) -> Self {
        let scale = f64::from(src) / f64::from(dst);
        let stretch = scale.max(1.0);
        let radius = LANCZOS_LOBES * stretch;
        let mut taps = Vec::with_capacity(dst as usize);
        let mut weights = Vec::new();
        let mut raw = Vec::new();
        for d in 0..dst {
            let u = (f64::from(d) + 0.5) * scale;
            let lo = (u - 0.5 - radius).floor() as i64;
            let hi = (u - 0.5 + radius).ceil() as i64;
            raw.clear();
            let mut first = lo;
            let mut sum = 0.0f64;
            for i in lo..=hi {
                let dist = (i as f64 + 0.5 - u) / stretch;
                if dist.abs() < LANCZOS_LOBES {
                    if raw.is_empty() {
                        first = i;
                    }
                    let w = lanczos3(dist);
                    raw.push(w);
                    sum += w;
                }
            }
            let start = weights.len();
            if sum != 0.0 {
                let inv = 1.0 / sum;
                for &w in &raw {
                    weights.push((w * inv) as f32);
                }
            } else {
                first = u.floor() as i64;
                weights.push(1.0);
            }
            let len = weights.len() - start;
            taps.push(Tap { first, start, len });
        }
        Self { src_len: i64::from(src), taps, weights }
    }

    fn filter_row(&self, src: &[f32], dst: &mut [f32], channels: usize) {
        for (d, tap) in self.taps.iter().enumerate() {
            let dst_base = d * channels;
            for c in 0..channels {
                dst[dst_base + c] = 0.0;
            }
            let tap_weights = &self.weights[tap.start..tap.start + tap.len];
            for (k, &w) in tap_weights.iter().enumerate() {
                let src_idx = (tap.first + k as i64).rem_euclid(self.src_len) as usize;
                let src_base = src_idx * channels;
                for c in 0..channels {
                    dst[dst_base + c] += src[src_base + c] * w;
                }
            }
        }
    }

    fn filter_vertical(&self, src: &[f32], width: usize, channels: usize) -> Vec<f32> {
        let row_len = width * channels;
        let dst_height = self.taps.len();
        let mut out = vec![0.0f32; dst_height * row_len];
        for (d, tap) in self.taps.iter().enumerate() {
            let dst_row = &mut out[d * row_len..(d + 1) * row_len];
            let tap_weights = &self.weights[tap.start..tap.start + tap.len];
            for (k, &w) in tap_weights.iter().enumerate() {
                let src_y = (tap.first + k as i64).rem_euclid(self.src_len) as usize;
                let src_row = &src[src_y * row_len..(src_y + 1) * row_len];
                for (dst_val, &src_val) in dst_row.iter_mut().zip(src_row.iter()) {
                    *dst_val += src_val * w;
                }
            }
        }
        out
    }
}

pub(super) fn resample_from_rows(
    src_width: u32,
    src_height: u32,
    dst_width: u32,
    dst_height: u32,
    channels: usize,
    mut fill_row: impl FnMut(u32, &mut [f32]),
) -> Plane {
    if src_width == dst_width && src_height == dst_height {
        let row_len = dst_width as usize * channels;
        let mut data = vec![0.0f32; dst_height as usize * row_len];
        for y in 0..dst_height {
            let start = y as usize * row_len;
            fill_row(y, &mut data[start..start + row_len]);
        }
        return Plane { width: dst_width, height: dst_height, channels, data };
    }
    let horiz = AxisKernel::new(src_width, dst_width);
    let dst_row_len = dst_width as usize * channels;
    let mut intermediate = vec![0.0f32; src_height as usize * dst_row_len];
    let mut scratch = vec![0.0f32; src_width as usize * channels];
    for y in 0..src_height {
        fill_row(y, &mut scratch);
        let dst_start = y as usize * dst_row_len;
        horiz.filter_row(&scratch, &mut intermediate[dst_start..dst_start + dst_row_len], channels);
    }
    drop(scratch);
    drop(horiz);
    let vert = AxisKernel::new(src_height, dst_height);
    let data = vert.filter_vertical(&intermediate, dst_width as usize, channels);
    Plane { width: dst_width, height: dst_height, channels, data }
}

pub(super) fn resample(plane: &Plane, dst_width: u32, dst_height: u32) -> Plane {
    let horiz = AxisKernel::new(plane.width, dst_width);
    let src_row_len = plane.width as usize * plane.channels;
    let dst_row_len = dst_width as usize * plane.channels;
    let mut intermediate = vec![0.0f32; plane.height as usize * dst_row_len];
    for y in 0..plane.height as usize {
        let src_row = &plane.data[y * src_row_len..(y + 1) * src_row_len];
        let dst_row = &mut intermediate[y * dst_row_len..(y + 1) * dst_row_len];
        horiz.filter_row(src_row, dst_row, plane.channels);
    }
    drop(horiz);
    let vert = AxisKernel::new(plane.height, dst_height);
    let data = vert.filter_vertical(&intermediate, dst_width as usize, plane.channels);
    Plane { width: dst_width, height: dst_height, channels: plane.channels, data }
}

fn lanczos3(x: f64) -> f64 {
    let ax = x.abs();
    if ax == 0.0 {
        1.0
    } else if ax < LANCZOS_LOBES {
        sinc(ax) * sinc(ax / LANCZOS_LOBES)
    } else {
        0.0
    }
}

fn sinc(x: f64) -> f64 {
    let px = PI * x;
    px.sin() / px
}

#[cfg(test)]
mod tests {
    use super::{Plane, resample};

    #[test]
    fn resample_keeps_constant_plane() {
        let color = [0.2f32, 0.5, 0.8, 0.9];
        let cases = [((16, 16), (8, 8)), ((15, 15), (5, 5)), ((5, 5), (2, 2)), ((4, 4), (8, 8))];
        for ((src_w, src_h), (dst_w, dst_h)) in cases {
            let mut data = Vec::with_capacity((src_w * src_h * 4) as usize);
            for _ in 0..(src_w * src_h) {
                data.extend_from_slice(&color);
            }
            let plane = Plane { width: src_w, height: src_h, channels: 4, data };
            let out = resample(&plane, dst_w, dst_h);
            assert_eq!(out.width, dst_w);
            assert_eq!(out.height, dst_h);
            for pixel in out.data.as_chunks::<4>().0 {
                for c in 0..4 {
                    assert!((pixel[c] - color[c]).abs() < 1e-5);
                }
            }
        }
    }
}
