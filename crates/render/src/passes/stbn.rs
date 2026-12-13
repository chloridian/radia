use thiserror::Error;

use crate::{
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
};

pub(crate) const STBN_WIDTH: u32 = 128;
pub(crate) const STBN_HEIGHT: u32 = 128;
pub(crate) const STBN_DEPTH: u32 = 64;
pub(crate) const STBN_BYTES: u64 = 3 * 1024 * 1024;

const STBN_NAME: &str = "STBN 3D textures";
const SCALAR_BYTES: &[u8] = include_bytes!("../../assets/stbn/scalar_128x128x64.bin");
const VEC2_BYTES: &[u8] = include_bytes!("../../assets/stbn/vec2_128x128x64.bin");

#[derive(Debug, Error)]
pub(crate) enum StbnError {
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("creating {STBN_NAME} failed: {0}")]
    Create(String),
}

struct StbnTargets {
    _scalar: wgpu::Texture,
    scalar_view: wgpu::TextureView,
    _vec2: wgpu::Texture,
    vec2_view: wgpu::TextureView,
    reservation: Reservation,
}

#[derive(Default)]
pub(crate) struct StbnResources {
    targets: Option<StbnTargets>,
}

impl StbnResources {
    pub(crate) fn ensure(&mut self, gpu: &Gpu, memory: &mut GpuMemory) -> Result<bool, StbnError> {
        if self.targets.is_some() {
            return Ok(false);
        }
        let reservation = memory.reserve(STBN_NAME, MemoryCategory::Textures, STBN_BYTES)?;
        let size = wgpu::Extent3d {
            width: STBN_WIDTH,
            height: STBN_HEIGHT,
            depth_or_array_layers: STBN_DEPTH,
        };
        let usage = wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST;
        let scope = ErrorScope::push(&gpu.device);
        let scalar = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("stbn scalar 3d"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::R8Unorm,
            usage,
            view_formats: &[],
        });
        let vec2 = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("stbn vec2 3d"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rg8Unorm,
            usage,
            view_formats: &[],
        });
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &scalar,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            SCALAR_BYTES,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(STBN_WIDTH),
                rows_per_image: Some(STBN_HEIGHT),
            },
            size,
        );
        gpu.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &vec2,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            VEC2_BYTES,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(STBN_WIDTH * 2),
                rows_per_image: Some(STBN_HEIGHT),
            },
            size,
        );
        let scalar_view = scalar.create_view(&wgpu::TextureViewDescriptor {
            label: Some("stbn scalar 3d view"),
            format: Some(wgpu::TextureFormat::R8Unorm),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..wgpu::TextureViewDescriptor::default()
        });
        let vec2_view = vec2.create_view(&wgpu::TextureViewDescriptor {
            label: Some("stbn vec2 3d view"),
            format: Some(wgpu::TextureFormat::Rg8Unorm),
            dimension: Some(wgpu::TextureViewDimension::D3),
            ..wgpu::TextureViewDescriptor::default()
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(StbnError::Create(error.to_string()));
        }
        self.targets =
            Some(StbnTargets { _scalar: scalar, scalar_view, _vec2: vec2, vec2_view, reservation });
        Ok(true)
    }

    pub(crate) fn release(&mut self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(old) = self.targets.take() {
            memory.release_after(old.reservation, after);
        }
    }

    #[must_use]
    pub(crate) fn scalar_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.scalar_view)
    }

    #[must_use]
    pub(crate) fn vec2_view(&self) -> Option<&wgpu::TextureView> {
        self.targets.as_ref().map(|targets| &targets.vec2_view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: usize = STBN_WIDTH as usize;
    const HEIGHT: usize = STBN_HEIGHT as usize;
    const DEPTH: usize = STBN_DEPTH as usize;
    const SLICE_PIXELS: usize = WIDTH * HEIGHT;
    const TOTAL_VOXELS: usize = SLICE_PIXELS * DEPTH;
    const WHITE_NOISE_SPATIAL_3X3_VAR: f64 = (1.0 / 12.0) / 9.0;
    const WHITE_NOISE_TEMPORAL_3_VAR: f64 = (1.0 / 12.0) / 3.0;

    fn voxel_index(x: usize, y: usize, z: usize) -> usize {
        z * SLICE_PIXELS + y * WIDTH + x
    }

    fn channel_neighborhood_variances(data: &[u8], stride: usize, offset: usize) -> (f64, f64) {
        let mean = 0.5f64;
        let mut spatial_var = 0.0f64;
        let mut temporal_var = 0.0f64;
        for z in 0..DEPTH {
            for y in 0..HEIGHT {
                for x in 0..WIDTH {
                    let mut s_avg = 0.0f64;
                    for dy in [HEIGHT - 1, 0, 1] {
                        let ny = (y + dy) & (HEIGHT - 1);
                        for dx in [WIDTH - 1, 0, 1] {
                            let nx = (x + dx) & (WIDTH - 1);
                            let idx = voxel_index(nx, ny, z);
                            s_avg += f64::from(data[idx * stride + offset]) / 255.0;
                        }
                    }
                    s_avg /= 9.0;
                    spatial_var += (s_avg - mean) * (s_avg - mean);

                    let mut t_avg = 0.0f64;
                    for dz in [DEPTH - 1, 0, 1] {
                        let nz = (z + dz) & (DEPTH - 1);
                        let idx = voxel_index(x, y, nz);
                        t_avg += f64::from(data[idx * stride + offset]) / 255.0;
                    }
                    t_avg /= 3.0;
                    temporal_var += (t_avg - mean) * (t_avg - mean);
                }
            }
        }
        (spatial_var / TOTAL_VOXELS as f64, temporal_var / TOTAL_VOXELS as f64)
    }

    #[test]
    fn embedded_volumes_have_exact_byte_lengths() {
        assert_eq!(SCALAR_BYTES.len(), TOTAL_VOXELS);
        assert_eq!(VEC2_BYTES.len(), TOTAL_VOXELS * 2);
        assert_eq!((SCALAR_BYTES.len() + VEC2_BYTES.len()) as u64, STBN_BYTES);
    }

    #[test]
    fn every_slice_has_uniform_histogram_and_half_mean() {
        let cases: &[(&str, &[u8], usize, usize)] = &[
            ("scalar", SCALAR_BYTES, 1, 0),
            ("vec2.x", VEC2_BYTES, 2, 0),
            ("vec2.y", VEC2_BYTES, 2, 1),
        ];
        let expected_per_bin = (SLICE_PIXELS / 256) as u32;
        for &(label, data, stride, offset) in cases {
            for z in 0..DEPTH {
                let mut histogram = [0u32; 256];
                let mut sum = 0.0f64;
                let base = z * SLICE_PIXELS;
                for p in 0..SLICE_PIXELS {
                    let value = data[(base + p) * stride + offset];
                    histogram[usize::from(value)] += 1;
                    sum += f64::from(value) / 255.0;
                }
                let mean = sum / SLICE_PIXELS as f64;
                assert!(
                    (mean - 0.5).abs() < 1e-6,
                    "{label} slice {z} mean {mean} deviated from 0.5"
                );
                for (bin, &count) in histogram.iter().enumerate() {
                    assert_eq!(
                        count, expected_per_bin,
                        "{label} slice {z} bin {bin} had {count}, expected {expected_per_bin}"
                    );
                }
            }
        }
    }

    struct VarianceCase {
        label: &'static str,
        data: &'static [u8],
        stride: usize,
        offset: usize,
        spatial_ratio_max: f64,
        temporal_ratio_max: f64,
    }

    #[test]
    fn volumes_suppress_spatial_and_temporal_low_frequency_variance() {
        let cases = [
            VarianceCase {
                label: "scalar",
                data: SCALAR_BYTES,
                stride: 1,
                offset: 0,
                spatial_ratio_max: 0.50,
                temporal_ratio_max: 0.35,
            },
            VarianceCase {
                label: "vec2.x",
                data: VEC2_BYTES,
                stride: 2,
                offset: 0,
                spatial_ratio_max: 0.75,
                temporal_ratio_max: 0.60,
            },
            VarianceCase {
                label: "vec2.y",
                data: VEC2_BYTES,
                stride: 2,
                offset: 1,
                spatial_ratio_max: 0.75,
                temporal_ratio_max: 0.60,
            },
        ];
        for case in cases {
            let (spatial_var, temporal_var) =
                channel_neighborhood_variances(case.data, case.stride, case.offset);
            let spatial_ratio = spatial_var / WHITE_NOISE_SPATIAL_3X3_VAR;
            let temporal_ratio = temporal_var / WHITE_NOISE_TEMPORAL_3_VAR;
            assert!(
                spatial_ratio < case.spatial_ratio_max,
                "{} spatial 3x3 variance ratio {spatial_ratio:.4} >= {}",
                case.label,
                case.spatial_ratio_max
            );
            assert!(
                temporal_ratio < case.temporal_ratio_max,
                "{} temporal 3-frame variance ratio {temporal_ratio:.4} >= {}",
                case.label,
                case.temporal_ratio_max
            );
        }
    }
}
