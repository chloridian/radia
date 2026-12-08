use bytemuck::{Pod, Zeroable};
use glam::{Affine3A, Mat4, Vec3, Vec4, Vec4Swizzles, camera::rh::proj::directx};

use crate::{
    camera::Camera,
    pipelines::{HIZ, Layouts, Pipelines},
};

pub const MAX_OBJECTS: usize = 65_536;
pub(crate) const VISIBILITY_WORDS: usize = MAX_OBJECTS.div_ceil(32);
pub(crate) const VISIBILITY_BYTES: u64 = (VISIBILITY_WORDS * size_of::<u32>()) as u64;
pub(crate) const INDIRECT_LIST_COUNT: usize = 6;
pub(crate) const INDIRECT_ARGS_SIZE: u64 = size_of::<DrawIndexedIndirectArgs>() as u64;
pub(crate) const DRAW_COUNTS_BYTES: u64 = (INDIRECT_LIST_COUNT * size_of::<u32>()) as u64;
pub(crate) const CULL_WORKGROUP_SIZE: u32 = 64;
pub(crate) const HIZ_WORKGROUP_SIZE: u32 = 8;

pub(crate) const FLAG_MIRRORED: u32 = 1 << 0;
pub(crate) const FLAG_GROUND: u32 = 1 << 1;
pub(crate) const FLAG_RESIDENT: u32 = 1 << 2;
pub(crate) const FLAG_DYNAMIC: u32 = 1 << 3;

pub(crate) const CULL_SHOW_GROUND: u32 = 1 << 0;
pub(crate) const CULL_MULTI_DRAW_COUNT: u32 = 1 << 1;
pub(crate) const CULL_PHASE_2: u32 = 1 << 2;
pub(crate) const CULL_HIZ_ENABLED: u32 = 1 << 3;

const MIN_PLANE_NORMAL_LEN: f32 = 1e-12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum IndirectList {
    P1Normal = 0,
    P1Mirrored = 1,
    P2Normal = 2,
    P2Mirrored = 3,
    OpaqueNormal = 4,
    OpaqueMirrored = 5,
}

impl IndirectList {
    pub(crate) const fn count_offset(self) -> u64 {
        (self as u64) * size_of::<u32>() as u64
    }

    pub(crate) const fn draws_offset(self, list_stride: u32) -> u64 {
        (self as u64) * (list_stride as u64) * INDIRECT_ARGS_SIZE
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub(crate) struct DrawIndexedIndirectArgs {
    pub(crate) index_count: u32,
    pub(crate) instance_count: u32,
    pub(crate) first_index: u32,
    pub(crate) base_vertex: i32,
    pub(crate) first_instance: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuMeshSpan {
    pub(crate) first_index: u32,
    pub(crate) index_count: u32,
    pub(crate) first_vertex: i32,
    pub(crate) resident: u32,
    pub(crate) bounds_center: [f32; 3],
    pub(crate) bounds_radius: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub(crate) struct GpuCullObject {
    pub(crate) world_bounds: [f32; 4],
    pub(crate) instance_index: u32,
    pub(crate) mesh_index: u32,
    pub(crate) flags: u32,
    pub(crate) _pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct CullParams {
    pub(crate) planes: [[f32; 4]; 6],
    pub(crate) view_projection: [[f32; 4]; 4],
    pub(crate) view: [[f32; 4]; 4],
    pub(crate) proj_00: f32,
    pub(crate) proj_11: f32,
    pub(crate) near: f32,
    pub(crate) hiz_width: u32,
    pub(crate) hiz_height: u32,
    pub(crate) hiz_mips: u32,
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) flags: u32,
    pub(crate) _pad: [u32; 3],
}

pub(crate) struct CullFrameInput<'c> {
    pub(crate) camera: &'c Camera,
    pub(crate) aspect: f32,
    pub(crate) hiz_width: u32,
    pub(crate) hiz_height: u32,
    pub(crate) hiz_mips: u32,
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) show_ground: bool,
    pub(crate) multi_draw_count: bool,
}

impl CullParams {
    pub(crate) fn pair(input: &CullFrameInput<'_>) -> (Self, Self) {
        let view =
            Mat4::from_rotation_translation(input.camera.rotation, input.camera.position).inverse();
        let projection =
            directx::perspective_infinite_reverse(input.camera.fov_y, input.aspect, Camera::NEAR);
        let view_projection = projection * view;
        let planes = extract_frustum_planes(view_projection);
        let mut base_flags = 0u32;
        if input.show_ground {
            base_flags |= CULL_SHOW_GROUND;
        }
        if input.multi_draw_count {
            base_flags |= CULL_MULTI_DRAW_COUNT;
        }
        let phase1 = Self {
            planes,
            view_projection: view_projection.to_cols_array_2d(),
            view: view.to_cols_array_2d(),
            proj_00: projection.x_axis.x,
            proj_11: projection.y_axis.y,
            near: Camera::NEAR,
            hiz_width: input.hiz_width,
            hiz_height: input.hiz_height,
            hiz_mips: input.hiz_mips,
            object_count: input.object_count,
            list_stride: input.list_stride,
            flags: base_flags,
            _pad: [0; 3],
        };
        let phase2 = Self { flags: base_flags | CULL_PHASE_2 | CULL_HIZ_ENABLED, ..phase1 };
        (phase1, phase2)
    }
}

#[derive(Clone)]
pub(crate) struct HiZBuild {
    copy: wgpu::BindGroup,
    downsample: Vec<(wgpu::BindGroup, u32, u32)>,
    width: u32,
    height: u32,
}

impl HiZBuild {
    pub(crate) fn new(
        device: &wgpu::Device,
        layouts: &Layouts,
        depth: &wgpu::TextureView,
        hiz: &wgpu::Texture,
    ) -> Self {
        let (width, height) = (hiz.width(), hiz.height());
        let mip_view = |level| {
            hiz.create_view(&wgpu::TextureViewDescriptor {
                label: Some("hiz mip"),
                format: Some(HIZ),
                dimension: Some(wgpu::TextureViewDimension::D2),
                base_mip_level: level,
                mip_level_count: Some(1),
                base_array_layer: 0,
                array_layer_count: Some(1),
                ..wgpu::TextureViewDescriptor::default()
            })
        };
        let mut source = mip_view(0);
        let copy = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("hiz copy"),
            layout: &layouts.hiz_copy,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(depth),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&source),
                },
            ],
        });
        let mut downsample = Vec::new();
        for level in 1..hiz.mip_level_count() {
            let target = mip_view(level);
            let group = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("hiz downsample"),
                layout: &layouts.hiz_downsample,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&target),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::TextureView(&source),
                    },
                ],
            });
            let (mip_width, mip_height) = hiz_mip_size(width, height, level);
            downsample.push((group, mip_width, mip_height));
            source = target;
        }
        Self { copy, downsample, width, height }
    }

    pub(crate) fn encode(&self, pass: &mut wgpu::ComputePass<'_>, pipelines: &Pipelines) {
        pass.set_pipeline(&pipelines.hiz_copy);
        pass.set_bind_group(0, &self.copy, &[]);
        pass.dispatch_workgroups(
            self.width.div_ceil(HIZ_WORKGROUP_SIZE),
            self.height.div_ceil(HIZ_WORKGROUP_SIZE),
            1,
        );
        if self.downsample.is_empty() {
            return;
        }
        pass.set_pipeline(&pipelines.hiz_downsample);
        for (group, mip_width, mip_height) in &self.downsample {
            pass.set_bind_group(0, group, &[]);
            pass.dispatch_workgroups(
                mip_width.div_ceil(HIZ_WORKGROUP_SIZE),
                mip_height.div_ceil(HIZ_WORKGROUP_SIZE),
                1,
            );
        }
    }
}

#[must_use]
pub(crate) fn world_bounding_sphere(
    transform: &Affine3A,
    local_center: [f32; 3],
    local_radius: f32,
) -> [f32; 4] {
    let center = transform.transform_point3(Vec3::from_array(local_center));
    let matrix = transform.matrix3;
    let max_scale = matrix.x_axis.length().max(matrix.y_axis.length()).max(matrix.z_axis.length());
    [center.x, center.y, center.z, local_radius * max_scale]
}

#[must_use]
pub(crate) fn extract_frustum_planes(view_projection: Mat4) -> [[f32; 4]; 6] {
    let row0 = view_projection.row(0);
    let row1 = view_projection.row(1);
    let row2 = view_projection.row(2);
    let row3 = view_projection.row(3);
    [
        normalize_plane(row3 + row0),
        normalize_plane(row3 - row0),
        normalize_plane(row3 + row1),
        normalize_plane(row3 - row1),
        normalize_plane(row2),
        normalize_plane(row3 - row2),
    ]
}

#[cfg(test)]
#[must_use]
fn sphere_in_frustum(planes: &[[f32; 4]; 6], center: Vec3, radius: f32) -> bool {
    for plane in planes {
        let normal = Vec3::new(plane[0], plane[1], plane[2]);
        if normal.dot(center) + plane[3] < -radius {
            return false;
        }
    }
    true
}

#[must_use]
pub(crate) fn hiz_mip_count(width: u32, height: u32) -> u32 {
    let max_dim = width.max(height).max(1);
    u32::BITS - max_dim.leading_zeros()
}

#[must_use]
pub(crate) fn hiz_mip_size(width: u32, height: u32, mip: u32) -> (u32, u32) {
    let shift = mip.min(u32::BITS - 1);
    ((width >> shift).max(1), (height >> shift).max(1))
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HiZTexels {
    mip: u32,
    min: [u32; 2],
    max: [u32; 2],
}

#[cfg(test)]
#[must_use]
fn hiz_texels(width: u32, height: u32, min_pixel: [u32; 2], max_pixel: [u32; 2]) -> HiZTexels {
    let mips = hiz_mip_count(width, height);
    let extent =
        max_pixel[0].saturating_sub(min_pixel[0]).max(max_pixel[1].saturating_sub(min_pixel[1]));
    let texels_at = |mip| {
        let (mip_width, mip_height) = hiz_mip_size(width, height, mip);
        let texel = |pixel: [u32; 2]| {
            [(pixel[0] >> mip).min(mip_width - 1), (pixel[1] >> mip).min(mip_height - 1)]
        };
        HiZTexels { mip, min: texel(min_pixel), max: texel(max_pixel) }
    };
    let texels = texels_at(extent.max(1).ilog2().min(mips - 1));
    let spans_more_than_two =
        texels.max[0] - texels.min[0] > 1 || texels.max[1] - texels.min[1] > 1;
    if spans_more_than_two && texels.mip + 1 < mips { texels_at(texels.mip + 1) } else { texels }
}

#[must_use]
pub(crate) fn indirect_buffer_bytes(object_capacity: usize) -> Option<u64> {
    if object_capacity > MAX_OBJECTS {
        return None;
    }
    u64::try_from(object_capacity)
        .ok()?
        .checked_mul(INDIRECT_LIST_COUNT as u64)?
        .checked_mul(INDIRECT_ARGS_SIZE)
}

fn normalize_plane(plane: Vec4) -> [f32; 4] {
    let len = plane.xyz().length();
    if len > MIN_PLANE_NORMAL_LEN {
        (plane / len).to_array()
    } else {
        [0.0, 0.0, 0.0, if plane.w >= 0.0 { 1.0 } else { -1.0 }]
    }
}

#[cfg(test)]
#[path = "culling_tests.rs"]
mod tests;
