use bytemuck::{Pod, Zeroable};
use glam::{
    Mat4, Vec3, Vec4,
    camera::rh::{proj::directx, view},
};

use crate::{
    camera::Camera,
    passes::culling::{INDIRECT_ARGS_SIZE, MAX_OBJECTS, extract_frustum_planes},
    settings::{CascadeSettings, ContactShadowSettings, ShadowSettings},
};

pub(crate) const MAX_SHADOW_CASCADES: usize = 4;
pub(crate) const CACHED_CASCADE_START: usize = 2;
pub(crate) const CACHED_CASCADE_COUNT: usize = MAX_SHADOW_CASCADES - CACHED_CASCADE_START;
pub(crate) const SHADOW_INDIRECT_LIST_COUNT: usize = MAX_SHADOW_CASCADES * 2;
pub(crate) const SHADOW_DRAW_COUNTS_BYTES: u64 =
    (SHADOW_INDIRECT_LIST_COUNT * size_of::<u32>()) as u64;
pub(crate) const CONTACT_SHADOW_WORKGROUP_SIZE: u32 = 64;
pub(crate) const MAX_BEND_DISPATCHES: usize = 8;

const VERTICAL_SUN_THRESHOLD: f32 = 0.99;
const SUN_DIR_EPSILON_SQ: f32 = 1e-8;
const BEND_WAVE_SIZE: i32 = CONTACT_SHADOW_WORKGROUP_SIZE as i32;
const CONTACT_NEAR_DEPTH: f32 = 1.0;
const CONTACT_FAR_DEPTH: f32 = 0.0;

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ShadowMaskParams {
    pub(crate) inv_view_projection: [[f32; 4]; 4],
    pub(crate) camera_position: [f32; 3],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) blocker_samples: u32,
    pub(crate) pcf_samples: u32,
    pub(crate) max_penumbra: f32,
    pub(crate) min_filter_texels: f32,
    pub(crate) cone_tan: f32,
    pub(crate) blocker_distance_scale: f32,
    pub(crate) max_compare_offset: f32,
    pub(crate) max_compare_offset_fraction: f32,
    pub(crate) normal_bias_texels: f32,
    pub(crate) normal_slope_bias_texels: f32,
    pub(crate) depth_bias_texels: f32,
    pub(crate) fade_fraction: f32,
    pub(crate) _pad: [u32; 3],
}

impl ShadowMaskParams {
    #[must_use]
    pub(crate) fn new(
        inv_view_projection: Mat4,
        camera_position: Vec3,
        width: u32,
        height: u32,
        settings: &ShadowSettings,
    ) -> Self {
        Self {
            inv_view_projection: inv_view_projection.to_cols_array_2d(),
            camera_position: camera_position.to_array(),
            width,
            height,
            blocker_samples: settings.filter.blocker_samples,
            pcf_samples: settings.filter.pcf_samples,
            max_penumbra: settings.filter.max_penumbra,
            min_filter_texels: settings.filter.min_texels,
            cone_tan: settings.filter.cone_angle.to_radians().tan(),
            blocker_distance_scale: settings.filter.blocker_distance_scale,
            max_compare_offset: settings.filter.max_compare_offset,
            max_compare_offset_fraction: settings.filter.max_compare_offset_fraction,
            normal_bias_texels: settings.bias.normal,
            normal_slope_bias_texels: settings.bias.normal_slope,
            depth_bias_texels: settings.bias.depth,
            fade_fraction: settings.csm.fade_fraction,
            _pad: [0; 3],
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ShadowUniforms {
    pub(crate) view_projections: [[[f32; 4]; 4]; MAX_SHADOW_CASCADES],
    pub(crate) cascade_splits: [f32; MAX_SHADOW_CASCADES],
    pub(crate) texel_sizes: [f32; MAX_SHADOW_CASCADES],
    pub(crate) depth_ranges: [f32; MAX_SHADOW_CASCADES],
    pub(crate) camera_forward: [f32; 3],
    pub(crate) enabled: u32,
    pub(crate) resolution: u32,
    pub(crate) sun_angular_radius: f32,
    pub(crate) blend_fraction: f32,
    pub(crate) contact_enabled: u32,
    pub(crate) temporal_frame: u32,
    pub(crate) max_cascades: u32,
    pub(crate) _pad: [u32; 2],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ContactShadowParams {
    pub(crate) light_coordinate: [f32; 4],
    pub(crate) inv_depth_texture_size: [f32; 2],
    pub(crate) wave_offset: [i32; 2],
    pub(crate) surface_thickness: f32,
    pub(crate) bilinear_threshold: f32,
    pub(crate) shadow_contrast: f32,
    pub(crate) near_depth_value: f32,
    pub(crate) far_depth_value: f32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) sample_count: u32,
    pub(crate) opacity: f32,
    pub(crate) _pad: [u32; 3],
}

impl ContactShadowParams {
    #[must_use]
    pub(crate) fn for_dispatch(
        list: &BendDispatchList,
        dispatch: &BendDispatch,
        settings: &ContactShadowSettings,
        width: u32,
        height: u32,
    ) -> Self {
        Self {
            light_coordinate: list.light_coordinate,
            inv_depth_texture_size: [1.0 / (width.max(1) as f32), 1.0 / (height.max(1) as f32)],
            wave_offset: dispatch.wave_offset,
            surface_thickness: settings.thickness,
            bilinear_threshold: settings.bilinear_threshold,
            shadow_contrast: settings.contrast,
            near_depth_value: CONTACT_NEAR_DEPTH,
            far_depth_value: CONTACT_FAR_DEPTH,
            width,
            height,
            sample_count: settings.step_count,
            opacity: settings.opacity,
            _pad: [0; 3],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct BendDispatch {
    pub(crate) wave_count: [u32; 3],
    pub(crate) wave_offset: [i32; 2],
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BendDispatchList {
    pub(crate) light_coordinate: [f32; 4],
    dispatches: [BendDispatch; MAX_BEND_DISPATCHES],
    count: usize,
}

impl BendDispatchList {
    #[must_use]
    pub(crate) fn as_slice(&self) -> &[BendDispatch] {
        &self.dispatches[..self.count]
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ShadowCascadeUniform {
    pub(crate) view_projection: [[f32; 4]; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub(crate) enum CascadeCullMode {
    #[default]
    Skip = 0,
    All = 1,
    StaticOnly = 2,
    DynamicOnly = 3,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Pod, Zeroable)]
pub(crate) struct ShadowCullParams {
    pub(crate) planes: [[[f32; 4]; 6]; MAX_SHADOW_CASCADES],
    pub(crate) texel_sizes: [f32; MAX_SHADOW_CASCADES],
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) flags: u32,
    pub(crate) cascade_modes: u32,
}

pub(crate) struct ShadowFrameInput<'a> {
    pub(crate) camera: &'a Camera,
    pub(crate) aspect: f32,
    pub(crate) to_sun: Vec3,
    pub(crate) sun_angular_radius: f32,
    pub(crate) enabled: bool,
    pub(crate) contact_enabled: bool,
    pub(crate) temporal_frame: u32,
    pub(crate) static_revision: u64,
    pub(crate) has_dynamic: bool,
    pub(crate) csm: CascadeSettings,
}

pub(crate) struct ShadowFrame {
    pub(crate) uniforms: ShadowUniforms,
    pub(crate) cascades: [ShadowCascadeUniform; MAX_SHADOW_CASCADES],
    pub(crate) planes: [[[f32; 4]; 6]; MAX_SHADOW_CASCADES],
    pub(crate) primary_modes: [CascadeCullMode; MAX_SHADOW_CASCADES],
    pub(crate) dynamic_modes: [CascadeCullMode; MAX_SHADOW_CASCADES],
    pub(crate) static_rebuild: [bool; CACHED_CASCADE_COUNT],
    pub(crate) copy_static: [bool; CACHED_CASCADE_COUNT],
}

impl ShadowFrame {
    #[must_use]
    pub(crate) fn has_dynamic_overlay(&self) -> bool {
        self.dynamic_modes.iter().any(|&mode| mode != CascadeCullMode::Skip)
    }
}

#[derive(Debug, Clone, Copy)]
struct CachedCascade {
    snapped_center: Vec3,
    padded_radius: f32,
    view_projection: [[f32; 4]; 4],
    texel_size: f32,
    depth_range: f32,
    planes: [[f32; 4]; 6],
}

#[derive(Debug, Clone, Default)]
pub(crate) struct ShadowCache {
    cascades: [Option<CachedCascade>; CACHED_CASCADE_COUNT],
    last_static_revision: u64,
    last_sun_dir: Vec3,
    last_csm: CascadeSettings,
    prev_had_dynamic: [bool; CACHED_CASCADE_COUNT],
}

impl ShadowCache {
    pub(crate) fn invalidate(&mut self) {
        self.cascades = [None; CACHED_CASCADE_COUNT];
        self.prev_had_dynamic = [false; CACHED_CASCADE_COUNT];
    }

    #[must_use]
    pub(crate) fn compute(&mut self, input: &ShadowFrameInput<'_>) -> ShadowFrame {
        let forward = (input.camera.rotation * Vec3::NEG_Z).normalize_or(Vec3::NEG_Z);
        let csm = input.csm;
        let cascade_count = csm.max_cascades.clamp(1, MAX_SHADOW_CASCADES as u32);
        let splits = compute_split_distances(cascade_count, csm.distance, csm.split_lambda);
        if !input.enabled {
            let identity = Mat4::IDENTITY.to_cols_array_2d();
            return ShadowFrame {
                uniforms: ShadowUniforms {
                    view_projections: [identity; MAX_SHADOW_CASCADES],
                    cascade_splits: splits,
                    texel_sizes: [1.0; MAX_SHADOW_CASCADES],
                    depth_ranges: [1.0; MAX_SHADOW_CASCADES],
                    camera_forward: forward.to_array(),
                    enabled: 0,
                    resolution: csm.resolution,
                    sun_angular_radius: input.sun_angular_radius.max(0.0),
                    blend_fraction: csm.blend_fraction,
                    contact_enabled: 0,
                    temporal_frame: input.temporal_frame,
                    max_cascades: cascade_count,
                    _pad: [0; 2],
                },
                cascades: [ShadowCascadeUniform { view_projection: identity }; MAX_SHADOW_CASCADES],
                planes: [[[0.0; 4]; 6]; MAX_SHADOW_CASCADES],
                primary_modes: [CascadeCullMode::Skip; MAX_SHADOW_CASCADES],
                dynamic_modes: [CascadeCullMode::Skip; MAX_SHADOW_CASCADES],
                static_rebuild: [false; CACHED_CASCADE_COUNT],
                copy_static: [false; CACHED_CASCADE_COUNT],
            };
        }

        let sun_dir = input.to_sun.normalize_or(Vec3::Y);
        let up = if sun_dir.y.abs() > VERTICAL_SUN_THRESHOLD { Vec3::Z } else { Vec3::Y };
        let light_right = up.cross(sun_dir).normalize();
        let light_up = sun_dir.cross(light_right);
        let tan_half_fov = (input.camera.fov_y * 0.5).tan();

        let cache_margin = if csm.cache { csm.cache_margin } else { 1.0 };
        let global_invalid = input.static_revision != self.last_static_revision
            || (sun_dir - self.last_sun_dir).length_squared() > SUN_DIR_EPSILON_SQ
            || csm != self.last_csm;

        let mut view_projections = [[[0.0; 4]; 4]; MAX_SHADOW_CASCADES];
        let mut texel_sizes = [0.0; MAX_SHADOW_CASCADES];
        let mut depth_ranges = [0.0; MAX_SHADOW_CASCADES];
        let mut cascades =
            [ShadowCascadeUniform { view_projection: [[0.0; 4]; 4] }; MAX_SHADOW_CASCADES];
        let mut planes = [[[0.0; 4]; 6]; MAX_SHADOW_CASCADES];
        let mut primary_modes = [CascadeCullMode::Skip; MAX_SHADOW_CASCADES];
        let mut dynamic_modes = [CascadeCullMode::Skip; MAX_SHADOW_CASCADES];
        let mut static_rebuild = [false; CACHED_CASCADE_COUNT];
        let mut copy_static = [false; CACHED_CASCADE_COUNT];

        for c in 0..cascade_count as usize {
            let split_near = if c == 0 { Camera::NEAR } else { splits[c - 1] };
            let split_far = splits[c];

            let z_mid = 0.5 * (split_near + split_far);
            let dz = 0.5 * (split_far - split_near);
            let half_h_far = split_far * tan_half_fov;
            let half_w_far = half_h_far * input.aspect;
            let fresh_radius = (half_w_far * half_w_far + half_h_far * half_h_far + dz * dz).sqrt();
            let world_center = input.camera.position + forward * z_mid;

            let built = if c < CACHED_CASCADE_START {
                primary_modes[c] = CascadeCullMode::All;
                build_cascade(
                    world_center,
                    fresh_radius,
                    light_right,
                    light_up,
                    sun_dir,
                    up,
                    csm.resolution,
                    csm.caster_padding,
                )
            } else {
                let slot = c - CACHED_CASCADE_START;
                let existing = self.cascades[slot];
                let invalid = global_invalid
                    || !csm.cache
                    || match existing {
                        None => true,
                        Some(cached) => {
                            let delta = world_center - cached.snapped_center;
                            let ls_center_delta = Vec3::new(
                                light_right.dot(delta),
                                light_up.dot(delta),
                                sun_dir.dot(delta),
                            );
                            ls_center_delta.abs().max_element() + fresh_radius
                                > cached.padded_radius
                        }
                    };
                let dynamic_mode = if input.has_dynamic {
                    CascadeCullMode::DynamicOnly
                } else {
                    CascadeCullMode::Skip
                };
                if invalid {
                    let padded_radius = fresh_radius * cache_margin;
                    let rebuilt = build_cascade(
                        world_center,
                        padded_radius,
                        light_right,
                        light_up,
                        sun_dir,
                        up,
                        csm.resolution,
                        csm.caster_padding,
                    );
                    self.cascades[slot] = Some(rebuilt);
                    primary_modes[c] = CascadeCullMode::StaticOnly;
                    static_rebuild[slot] = true;
                    copy_static[slot] = true;
                    dynamic_modes[c] = dynamic_mode;
                    self.prev_had_dynamic[slot] = input.has_dynamic;
                    rebuilt
                } else {
                    let cached = existing.unwrap_or_else(|| {
                        build_cascade(
                            world_center,
                            fresh_radius * cache_margin,
                            light_right,
                            light_up,
                            sun_dir,
                            up,
                            csm.resolution,
                            csm.caster_padding,
                        )
                    });
                    if input.has_dynamic || self.prev_had_dynamic[slot] {
                        copy_static[slot] = true;
                        dynamic_modes[c] = dynamic_mode;
                        self.prev_had_dynamic[slot] = input.has_dynamic;
                    }
                    cached
                }
            };

            view_projections[c] = built.view_projection;
            texel_sizes[c] = built.texel_size;
            depth_ranges[c] = built.depth_range;
            cascades[c] = ShadowCascadeUniform { view_projection: built.view_projection };
            planes[c] = built.planes;
        }

        self.last_static_revision = input.static_revision;
        self.last_sun_dir = sun_dir;
        self.last_csm = csm;

        ShadowFrame {
            uniforms: ShadowUniforms {
                view_projections,
                cascade_splits: splits,
                texel_sizes,
                depth_ranges,
                camera_forward: forward.to_array(),
                enabled: 1,
                resolution: csm.resolution,
                sun_angular_radius: input.sun_angular_radius.max(0.0),
                blend_fraction: csm.blend_fraction,
                contact_enabled: u32::from(input.contact_enabled),
                temporal_frame: input.temporal_frame,
                max_cascades: cascade_count,
                _pad: [0; 2],
            },
            cascades,
            planes,
            primary_modes,
            dynamic_modes,
            static_rebuild,
            copy_static,
        }
    }
}

#[must_use]
pub(crate) fn pack_cascade_modes(modes: [CascadeCullMode; MAX_SHADOW_CASCADES]) -> u32 {
    let mut packed = 0u32;
    for (index, mode) in modes.into_iter().enumerate() {
        packed |= (mode as u32) << (index * 2);
    }
    packed
}

#[must_use]
pub(crate) fn compute_split_distances(
    count: u32,
    distance: f32,
    lambda: f32,
) -> [f32; MAX_SHADOW_CASCADES] {
    let count = count.clamp(1, MAX_SHADOW_CASCADES as u32) as usize;
    let near = Camera::NEAR;
    let mut splits = [distance; MAX_SHADOW_CASCADES];
    for (index, slot) in splits.iter_mut().take(count).enumerate() {
        let p = (index + 1) as f32 / count as f32;
        let log_split = near * (distance / near).powf(p);
        let uniform_split = near + (distance - near) * p;
        *slot = lambda * log_split + (1.0 - lambda) * uniform_split;
    }
    splits
}

fn build_cascade(
    world_center: Vec3,
    radius: f32,
    light_right: Vec3,
    light_up: Vec3,
    sun_dir: Vec3,
    up: Vec3,
    resolution: u32,
    caster_padding: f32,
) -> CachedCascade {
    let texel_size = (2.0 * radius) / resolution as f32;
    let ls_x = light_right.dot(world_center);
    let ls_y = light_up.dot(world_center);
    let ls_z = sun_dir.dot(world_center);
    let snapped_x = (ls_x / texel_size).round() * texel_size;
    let snapped_y = (ls_y / texel_size).round() * texel_size;
    let snapped_center = light_right * snapped_x + light_up * snapped_y + sun_dir * ls_z;

    let eye = snapped_center + sun_dir * (radius + caster_padding);
    let depth_range = 2.0 * radius + caster_padding;
    let light_view = view::look_to_mat4(eye, -sun_dir, up);
    let light_proj = directx::orthographic(-radius, radius, -radius, radius, 0.0, depth_range);
    let view_proj = light_proj * light_view;
    CachedCascade {
        snapped_center,
        padded_radius: radius,
        view_projection: view_proj.to_cols_array_2d(),
        texel_size,
        depth_range,
        planes: extract_frustum_planes(view_proj),
    }
}

#[must_use]
pub(crate) fn build_bend_dispatches(
    view_projection: Mat4,
    to_light: Vec3,
    width: u32,
    height: u32,
) -> BendDispatchList {
    let mut dispatches = [BendDispatch::default(); MAX_BEND_DISPATCHES];

    let sun_dir = to_light.normalize_or(Vec3::Y);
    let light_projection = view_projection * Vec4::new(sun_dir.x, sun_dir.y, sun_dir.z, 0.0);
    let wave_size = BEND_WAVE_SIZE;

    let mut xy_light_w = light_projection.w;
    let fp_limit = 0.000_002 * wave_size as f32;
    if xy_light_w >= 0.0 && xy_light_w < fp_limit {
        xy_light_w = fp_limit;
    } else if xy_light_w < 0.0 && xy_light_w > -fp_limit {
        xy_light_w = -fp_limit;
    }

    let light_coordinate = [
        ((light_projection.x / xy_light_w) * 0.5 + 0.5) * width as f32,
        ((light_projection.y / xy_light_w) * -0.5 + 0.5) * height as f32,
        if light_projection.w == 0.0 { 0.0 } else { light_projection.z / light_projection.w },
        if light_projection.w > 0.0 { 1.0 } else { -1.0 },
    ];

    if width == 0 || height == 0 {
        return BendDispatchList { light_coordinate, dispatches, count: 0 };
    }

    let light_xy = [(light_coordinate[0] + 0.5) as i32, (light_coordinate[1] + 0.5) as i32];
    let min_bounds = [0_i32, 0_i32];
    let max_bounds = [width as i32, height as i32];
    let biased_bounds = [
        min_bounds[0] - light_xy[0],
        -(max_bounds[1] - light_xy[1]),
        max_bounds[0] - light_xy[0],
        -(min_bounds[1] - light_xy[1]),
    ];

    let mut raw_dispatches = [([0_i32; 3], [0_i32; 2]); MAX_BEND_DISPATCHES];
    let mut count = 0;

    for q in 0..4 {
        let vertical = q == 0 || q == 3;
        let bounds = [
            0.max(if (q & 1) != 0 { biased_bounds[0] } else { -biased_bounds[2] }) / wave_size,
            0.max(if (q & 2) != 0 { biased_bounds[1] } else { -biased_bounds[3] }) / wave_size,
            0.max(
                (if (q & 1) != 0 { biased_bounds[2] } else { -biased_bounds[0] })
                    + wave_size * if vertical { 1 } else { 2 }
                    - 1,
            ) / wave_size,
            0.max(
                (if (q & 2) != 0 { biased_bounds[3] } else { -biased_bounds[1] })
                    + wave_size * if vertical { 2 } else { 1 }
                    - 1,
            ) / wave_size,
        ];

        if (bounds[2] - bounds[0]) > 0 && (bounds[3] - bounds[1]) > 0 {
            let bias_x = i32::from(q == 2 || q == 3);
            let bias_y = i32::from(q == 1 || q == 3);

            let disp_idx = count;
            count += 1;
            let mut disp = (
                [wave_size, bounds[2] - bounds[0], bounds[3] - bounds[1]],
                [
                    (if (q & 1) != 0 { bounds[0] } else { -bounds[2] }) + bias_x,
                    (if (q & 2) != 0 { -bounds[3] } else { bounds[1] }) + bias_y,
                ],
            );

            let mut axis_delta = match q {
                0 => biased_bounds[0] - biased_bounds[1],
                1 => biased_bounds[2] + biased_bounds[1],
                2 => -biased_bounds[0] - biased_bounds[3],
                _ => -biased_bounds[2] + biased_bounds[3],
            };
            axis_delta = (axis_delta + wave_size - 1) / wave_size;

            if axis_delta > 0 {
                let disp2_idx = count;
                count += 1;
                let mut disp2 = disp;

                match q {
                    0 => {
                        disp2.0[2] = disp.0[2].min(axis_delta);
                        disp.0[2] -= disp2.0[2];
                        disp2.1[1] = disp.1[1] + disp.0[2];
                        disp2.1[0] -= 1;
                        disp2.0[1] += 1;
                    }
                    1 => {
                        disp2.0[1] = disp.0[1].min(axis_delta);
                        disp.0[1] -= disp2.0[1];
                        disp2.1[0] = disp.1[0] + disp.0[1];
                        disp2.0[2] += 1;
                    }
                    2 => {
                        disp2.0[1] = disp.0[1].min(axis_delta);
                        disp.0[1] -= disp2.0[1];
                        disp.1[0] += disp2.0[1];
                        disp2.0[2] += 1;
                        disp2.1[1] -= 1;
                    }
                    _ => {
                        disp2.0[2] = disp.0[2].min(axis_delta);
                        disp.0[2] -= disp2.0[2];
                        disp.1[1] += disp2.0[2];
                        disp2.0[1] += 1;
                    }
                }

                raw_dispatches[disp_idx] = disp;
                raw_dispatches[disp2_idx] = disp2;

                if raw_dispatches[disp2_idx].0[1] <= 0 || raw_dispatches[disp2_idx].0[2] <= 0 {
                    count -= 1;
                    raw_dispatches[disp2_idx] = raw_dispatches[count];
                }
                if raw_dispatches[disp_idx].0[1] <= 0 || raw_dispatches[disp_idx].0[2] <= 0 {
                    count -= 1;
                    raw_dispatches[disp_idx] = raw_dispatches[count];
                }
            } else {
                raw_dispatches[disp_idx] = disp;
            }
        }
    }

    for (dst, &(wc, wo)) in dispatches.iter_mut().zip(&raw_dispatches[..count]) {
        *dst = BendDispatch {
            wave_count: [wc[0] as u32, wc[1] as u32, wc[2] as u32],
            wave_offset: [wo[0] * wave_size, wo[1] * wave_size],
        };
    }

    BendDispatchList { light_coordinate, dispatches, count }
}

#[must_use]
pub(crate) fn shadow_indirect_buffer_bytes(object_capacity: usize) -> Option<u64> {
    if object_capacity > MAX_OBJECTS {
        return None;
    }
    u64::try_from(object_capacity)
        .ok()?
        .checked_mul(SHADOW_INDIRECT_LIST_COUNT as u64)?
        .checked_mul(INDIRECT_ARGS_SIZE)
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_3, FRAC_PI_4};

    use glam::{Quat, Vec4};

    use super::*;
    use crate::settings::{CelestialBody, ShadowBiasSettings, ShadowFilterSettings, SkyBodies};

    const RESOLUTION: u32 = 2048;
    const CSM: CascadeSettings = CascadeSettings {
        resolution: RESOLUTION,
        max_cascades: 4,
        distance: 160.0,
        split_lambda: 0.85,
        blend_fraction: 0.15,
        fade_fraction: 0.15,
        cache: true,
        cache_margin: 1.2,
        caster_padding: 150.0,
    };

    fn compute_cascades(
        camera: &Camera,
        aspect: f32,
        to_sun: Vec3,
        enabled: bool,
        contact_enabled: bool,
        temporal_frame: u32,
    ) -> ShadowFrame {
        let mut cache = ShadowCache::default();
        cache.compute(&ShadowFrameInput {
            camera,
            aspect,
            to_sun,
            sun_angular_radius: 0.533_f32.to_radians() * 0.5,
            enabled,
            contact_enabled,
            temporal_frame,
            static_revision: 1,
            has_dynamic: false,
            csm: CSM,
        })
    }

    #[test]
    fn split_distances_end_at_distance() {
        for count in 1..=MAX_SHADOW_CASCADES as u32 {
            for distance in [40.0, 160.0] {
                let splits = compute_split_distances(count, distance, 0.85);
                let used = count as usize;
                assert!(splits[0] > Camera::NEAR, "{count} {distance}: {splits:?}");
                assert!(
                    (splits[used - 1] - distance).abs() < 1e-3,
                    "{count} {distance}: {splits:?}"
                );
                for pair in splits[..used].windows(2) {
                    assert!(pair[1] > pair[0], "{count} {distance}: {splits:?}");
                }
                assert!(
                    splits[used..].iter().all(|&split| split == distance),
                    "{count} {distance}: {splits:?}"
                );
            }
        }
    }

    #[test]
    fn split_distances_match_previous_constants() {
        let splits = compute_split_distances(4, 160.0, 0.85);
        let expected = [6.325_276, 14.407_913, 36.084_08, 160.0];
        for (split, expected) in splits.into_iter().zip(expected) {
            assert!((split - expected).abs() < 1e-3, "{splits:?}");
        }
    }

    #[test]
    fn split_distances_clamp_out_of_range_counts() {
        assert_eq!(
            compute_split_distances(0, 160.0, 0.85),
            compute_split_distances(1, 160.0, 0.85)
        );
        assert_eq!(
            compute_split_distances(9, 160.0, 0.85),
            compute_split_distances(4, 160.0, 0.85)
        );
    }

    #[test]
    fn texel_snapping_is_stable_and_rotation_invariant() {
        let sun = Vec3::new(0.4, 1.0, 0.3).normalize();
        let aspect = 16.0 / 9.0;
        let base_camera =
            Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let rotated_camera = Camera {
            position: Vec3::new(12.3, -4.5, 6.7),
            rotation: Quat::from_euler(glam::EulerRot::YXZ, 1.1, -0.4, 0.2),
            fov_y: FRAC_PI_3,
        };
        let base = compute_cascades(&base_camera, aspect, sun, true, true, 0);
        let rotated = compute_cascades(&rotated_camera, aspect, sun, true, true, 0);

        for c in 0..MAX_SHADOW_CASCADES {
            assert_eq!(base.uniforms.texel_sizes[c], rotated.uniforms.texel_sizes[c]);
            assert_eq!(base.uniforms.depth_ranges[c], rotated.uniforms.depth_ranges[c]);
        }

        let translated_camera = Camera {
            position: Vec3::new(3.17, 1.42, -2.89),
            rotation: Quat::IDENTITY,
            fov_y: FRAC_PI_3,
        };
        let translated = compute_cascades(&translated_camera, aspect, sun, true, true, 0);
        let fixed_world_point = Vec4::new(1.5, 0.25, -4.0, 1.0);
        let res = RESOLUTION as f32;
        for c in 0..MAX_SHADOW_CASCADES {
            let vp_a = Mat4::from_cols_array_2d(&base.uniforms.view_projections[c]);
            let vp_b = Mat4::from_cols_array_2d(&translated.uniforms.view_projections[c]);
            let uv_a = (vp_a * fixed_world_point).truncate() * 0.5;
            let uv_b = (vp_b * fixed_world_point).truncate() * 0.5;
            let delta_texels_x = (uv_b.x - uv_a.x) * res;
            let delta_texels_y = (uv_b.y - uv_a.y) * res;
            assert!(
                (delta_texels_x - delta_texels_x.round()).abs() < 1e-3,
                "cascade {c} x texel drift: {delta_texels_x}"
            );
            assert!(
                (delta_texels_y - delta_texels_y.round()).abs() < 1e-3,
                "cascade {c} y texel drift: {delta_texels_y}"
            );
        }
    }

    #[test]
    fn near_vertical_sun_produces_finite_matrices() {
        let camera = Camera {
            position: Vec3::new(1.0, 2.0, 3.0),
            rotation: Quat::IDENTITY,
            fov_y: FRAC_PI_4,
        };
        for sun in [Vec3::Y, Vec3::NEG_Y, Vec3::new(0.0, 0.9999, 0.0001).normalize()] {
            let frame = compute_cascades(&camera, 16.0 / 9.0, sun, true, true, 0);
            for vp in frame.uniforms.view_projections {
                assert!(vp.iter().flatten().all(|value| value.is_finite()), "non-finite for {sun}");
            }
            for cascade_planes in frame.planes {
                assert!(
                    cascade_planes.iter().flatten().all(|value| value.is_finite()),
                    "non-finite planes for {sun}"
                );
            }
        }
    }

    #[test]
    fn cascade_depth_maps_to_unit_interval() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_2 };
        let sun = Vec3::new(0.4, 1.0, 0.3).normalize();
        let frame = compute_cascades(&camera, 1.0, sun, true, true, 0);
        let vp0 = Mat4::from_cols_array_2d(&frame.uniforms.view_projections[0]);
        let sample = Vec4::new(0.0, 0.0, -1.0, 1.0);
        let ndc = vp0 * sample;
        assert!(ndc.z > 0.0 && ndc.z < 1.0, "expected ndc.z in (0, 1), got {}", ndc.z);
    }

    #[test]
    fn gpu_structs_are_16_byte_aligned() {
        assert_eq!(size_of::<ShadowUniforms>() % 16, 0);
        assert_eq!(size_of::<ShadowCascadeUniform>() % 16, 0);
        assert_eq!(size_of::<ShadowCullParams>() % 16, 0);
        assert_eq!(size_of::<ContactShadowParams>() % 16, 0);
        assert_eq!(size_of::<ContactShadowParams>(), 80);
        assert_eq!(size_of::<ShadowMaskParams>() % 16, 0);
        assert_eq!(size_of::<ShadowMaskParams>(), 144);
    }

    #[test]
    fn contact_enabled_tracks_shadow_and_contact_toggles() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let sun = Vec3::new(0.4, 1.0, 0.3).normalize();
        let cases =
            [(true, true, 1, 1), (true, false, 1, 0), (false, true, 0, 0), (false, false, 0, 0)];
        for (shadows, contact, expected_enabled, expected_contact) in cases {
            let frame = compute_cascades(&camera, 16.0 / 9.0, sun, shadows, contact, 7);
            assert_eq!(frame.uniforms.enabled, expected_enabled);
            assert_eq!(frame.uniforms.contact_enabled, expected_contact);
            assert_eq!(frame.uniforms.temporal_frame, 7);
        }
    }

    fn simulate_bend_pixel(
        light_coordinate: [f32; 4],
        wave_offset: [i32; 2],
        wg: [i32; 3],
        tid: u32,
    ) -> [i32; 2] {
        let xy = [wg[1] * BEND_WAVE_SIZE + wave_offset[0], wg[2] * BEND_WAVE_SIZE + wave_offset[1]];
        let light_xy = [light_coordinate[0].floor() + 0.5, light_coordinate[1].floor() + 0.5];
        let light_xy_fraction =
            [light_coordinate[0] - light_xy[0], light_coordinate[1] - light_xy[1]];
        let reverse_direction = light_coordinate[3] > 0.0;

        let sign_xy = [xy[0].signum(), xy[1].signum()];
        let horizontal = (xy[0] + sign_xy[1]).abs() < (xy[1] - sign_xy[0]).abs();
        let axis = if horizontal { [sign_xy[1], 0] } else { [0, -sign_xy[0]] };

        let stepped_xy = [axis[0] * wg[0] + xy[0], axis[1] * wg[0] + xy[1]];
        let xy_f = [stepped_xy[0] as f32, stepped_xy[1] as f32];

        let x_axis_major = xy_f[0].abs() > xy_f[1].abs();
        let major_axis = if x_axis_major { xy_f[0] } else { xy_f[1] };

        let major_axis_start = major_axis.abs();
        let major_axis_end = major_axis_start - BEND_WAVE_SIZE as f32;

        let mut ma_light_frac =
            if x_axis_major { light_xy_fraction[0] } else { light_xy_fraction[1] };
        if major_axis > 0.0 {
            ma_light_frac = -ma_light_frac;
        }

        let start_xy = [xy_f[0] + light_xy[0], xy_f[1] + light_xy[1]];
        let t_end = (major_axis_end + ma_light_frac) / (major_axis_start + ma_light_frac);
        let end_xy = [
            light_coordinate[0] + (start_xy[0] - light_coordinate[0]) * t_end,
            light_coordinate[1] + (start_xy[1] - light_coordinate[1]) * t_end,
        ];

        let thread_step =
            (tid ^ if reverse_direction { 0 } else { CONTACT_SHADOW_WORKGROUP_SIZE - 1 }) as f32;
        let t_px = thread_step / BEND_WAVE_SIZE as f32;
        let pixel_xy = [
            start_xy[0] + (end_xy[0] - start_xy[0]) * t_px,
            start_xy[1] + (end_xy[1] - start_xy[1]) * t_px,
        ];
        [pixel_xy[0].floor() as i32, pixel_xy[1].floor() as i32]
    }

    #[test]
    fn build_bend_dispatches_covers_every_pixel_for_all_sun_directions() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let width = 160u32;
        let height = 90u32;
        let aspect = width as f32 / height as f32;
        let vp = camera.view_projection(aspect);

        let directions = [
            ("in front center", Vec3::new(0.0, 0.0, -1.0)),
            ("in front offset", Vec3::new(0.25, 0.15, -1.0).normalize()),
            ("behind camera", Vec3::new(0.2, 0.3, 1.0).normalize()),
            ("behind center", Vec3::new(0.0, 0.0, 1.0)),
            ("overhead", Vec3::Y),
            ("side right", Vec3::X),
            ("side left", Vec3::NEG_X),
            ("horizon diagonal", Vec3::new(0.8, 0.01, -0.6).normalize()),
        ];

        for (label, sun_dir) in directions {
            let list = build_bend_dispatches(vp, sun_dir, width, height);
            assert!(
                list.light_coordinate.iter().all(|v| v.is_finite()),
                "{label}: non-finite light_coordinate {:?}",
                list.light_coordinate
            );
            assert!(
                !list.as_slice().is_empty() && list.as_slice().len() <= MAX_BEND_DISPATCHES,
                "{label}: unexpected dispatch count {}",
                list.as_slice().len()
            );

            let mut covered = vec![false; (width * height) as usize];
            for &dispatch in list.as_slice() {
                assert!(dispatch.wave_count[0] > 0 && dispatch.wave_count[0] <= 65535);
                assert!(dispatch.wave_count[1] > 0 && dispatch.wave_count[1] <= 65535);
                assert!(dispatch.wave_count[2] > 0 && dispatch.wave_count[2] <= 65535);

                for wg_x in 0..dispatch.wave_count[0] {
                    for wg_y in 0..dispatch.wave_count[1] {
                        for wg_z in 0..dispatch.wave_count[2] {
                            for tid in 0..CONTACT_SHADOW_WORKGROUP_SIZE {
                                let coord = simulate_bend_pixel(
                                    list.light_coordinate,
                                    dispatch.wave_offset,
                                    [wg_x as i32, wg_y as i32, wg_z as i32],
                                    tid,
                                );
                                if coord[0] >= 0
                                    && coord[0] < width as i32
                                    && coord[1] >= 0
                                    && coord[1] < height as i32
                                {
                                    let idx = (coord[1] as u32 * width + coord[0] as u32) as usize;
                                    covered[idx] = true;
                                }
                            }
                        }
                    }
                }
            }

            let light_pixel =
                [list.light_coordinate[0].floor() as i32, list.light_coordinate[1].floor() as i32];
            let missed: Vec<[i32; 2]> = covered
                .iter()
                .enumerate()
                .filter_map(|(idx, &hit)| {
                    if hit {
                        None
                    } else {
                        Some([(idx as u32 % width) as i32, (idx as u32 / width) as i32])
                    }
                })
                .filter(|&coord| coord != light_pixel)
                .collect();
            assert!(
                missed.is_empty(),
                "{label}: missed {} non-center pixels {:?} (light_coordinate={:?})",
                missed.len(),
                &missed[..missed.len().min(8)],
                list.light_coordinate
            );
        }
    }

    fn cache_input(camera: &Camera) -> ShadowFrameInput<'_> {
        ShadowFrameInput {
            camera,
            aspect: 16.0 / 9.0,
            to_sun: Vec3::new(0.4, 1.0, 0.3).normalize(),
            sun_angular_radius: 0.533_f32.to_radians() * 0.5,
            enabled: true,
            contact_enabled: true,
            temporal_frame: 0,
            static_revision: 1,
            has_dynamic: false,
            csm: CSM,
        }
    }

    #[test]
    fn shadow_cache_initial_frame_builds_all_cascades_and_copies_static() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let frame = cache.compute(&cache_input(&camera));

        assert_eq!(
            frame.primary_modes,
            [
                CascadeCullMode::All,
                CascadeCullMode::All,
                CascadeCullMode::StaticOnly,
                CascadeCullMode::StaticOnly,
            ]
        );
        assert_eq!(frame.dynamic_modes, [CascadeCullMode::Skip; MAX_SHADOW_CASCADES]);
        assert_eq!(frame.static_rebuild, [true, true]);
        assert_eq!(frame.copy_static, [true, true]);
        assert!(!frame.has_dynamic_overlay());
    }

    #[test]
    fn unused_cascades_skip_culling() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let input = ShadowFrameInput {
            csm: CascadeSettings { max_cascades: 2, ..CSM },
            has_dynamic: true,
            ..cache_input(&camera)
        };
        let frame = cache.compute(&input);

        assert_eq!(frame.uniforms.max_cascades, 2);
        assert_eq!(frame.primary_modes[..2], [CascadeCullMode::All; 2]);
        assert_eq!(frame.primary_modes[2..], [CascadeCullMode::Skip; 2]);
        assert_eq!(frame.dynamic_modes, [CascadeCullMode::Skip; MAX_SHADOW_CASCADES]);
        assert_eq!(frame.static_rebuild, [false; CACHED_CASCADE_COUNT]);
        assert_eq!(frame.copy_static, [false; CACHED_CASCADE_COUNT]);
    }

    #[test]
    fn shadow_cache_rebuilds_cached_cascades_when_cascade_settings_change() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let cases = [
            ("distance", CascadeSettings { distance: 80.0, ..CSM }),
            ("cache_margin", CascadeSettings { cache_margin: 1.5, ..CSM }),
            ("caster_padding", CascadeSettings { caster_padding: 300.0, ..CSM }),
        ];
        for (field, changed_csm) in cases {
            let mut cache = ShadowCache::default();
            let base = cache_input(&camera);
            assert_eq!(cache.compute(&base).static_rebuild, [true, true], "{field}");
            let steady = cache.compute(&base);
            assert_eq!(steady.static_rebuild, [false, false], "{field}");

            let changed = cache.compute(&ShadowFrameInput { csm: changed_csm, ..base });
            assert_eq!(changed.static_rebuild, [true, true], "{field}");
        }
    }

    #[test]
    fn disabled_cache_rebuilds_cached_cascades_every_frame() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let input = ShadowFrameInput {
            csm: CascadeSettings { cache: false, ..CSM },
            ..cache_input(&camera)
        };
        for frame in 0..2 {
            let computed = cache.compute(&input);
            assert_eq!(computed.static_rebuild, [true, true], "frame {frame}");
            assert_eq!(computed.copy_static, [true, true], "frame {frame}");
            assert_eq!(
                computed.primary_modes[CACHED_CASCADE_START..],
                [CascadeCullMode::StaticOnly; CACHED_CASCADE_COUNT],
                "frame {frame}"
            );
        }
    }

    #[test]
    fn shadow_cache_stationary_and_small_moves_stay_cached() {
        let base_camera =
            Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let first = cache.compute(&cache_input(&base_camera));

        let stationary = cache.compute(&cache_input(&base_camera));
        assert_eq!(
            stationary.primary_modes,
            [
                CascadeCullMode::All,
                CascadeCullMode::All,
                CascadeCullMode::Skip,
                CascadeCullMode::Skip,
            ]
        );
        assert_eq!(stationary.static_rebuild, [false, false]);
        assert_eq!(stationary.copy_static, [false, false]);
        assert_eq!(stationary.dynamic_modes, [CascadeCullMode::Skip; MAX_SHADOW_CASCADES]);
        assert_eq!(stationary.uniforms.view_projections[2], first.uniforms.view_projections[2]);
        assert_eq!(stationary.uniforms.view_projections[3], first.uniforms.view_projections[3]);

        let small_move = Camera { position: Vec3::new(1.5, 0.5, -1.0), ..base_camera };
        let moved = cache.compute(&cache_input(&small_move));
        assert_eq!(moved.static_rebuild, [false, false]);
        assert_eq!(moved.copy_static, [false, false]);
        assert_eq!(moved.uniforms.view_projections[2], first.uniforms.view_projections[2]);
        assert_eq!(moved.uniforms.view_projections[3], first.uniforms.view_projections[3]);
    }

    #[test]
    fn shadow_cache_camera_exit_rebuilds_only_exited_cascade() {
        let base_camera =
            Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let first = cache.compute(&cache_input(&base_camera));

        let exited_c2_inside_c3_margin =
            Camera { position: Vec3::new(20.0, 0.0, 0.0), ..base_camera };
        let frame = cache.compute(&cache_input(&exited_c2_inside_c3_margin));

        assert_eq!(frame.static_rebuild, [true, false]);
        assert_eq!(frame.copy_static, [true, false]);
        assert_eq!(
            frame.primary_modes,
            [
                CascadeCullMode::All,
                CascadeCullMode::All,
                CascadeCullMode::StaticOnly,
                CascadeCullMode::Skip,
            ]
        );
        assert_ne!(frame.uniforms.view_projections[2], first.uniforms.view_projections[2]);
        assert_eq!(frame.uniforms.view_projections[3], first.uniforms.view_projections[3]);
    }

    #[test]
    fn shadow_cache_invalidates_on_revision_and_sun_changes() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let base = cache_input(&camera);
        let initial = cache.compute(&base);
        assert_eq!(initial.static_rebuild, [true, true]);

        let rev_bumped = ShadowFrameInput { static_revision: 2, ..base };
        let frame = cache.compute(&rev_bumped);
        assert_eq!(frame.static_rebuild, [true, true]);
        assert_eq!(frame.copy_static, [true, true]);

        let sun_moved =
            ShadowFrameInput { to_sun: Vec3::new(0.5, 1.0, 0.2).normalize(), ..rev_bumped };
        let frame = cache.compute(&sun_moved);
        assert_eq!(frame.static_rebuild, [true, true]);
        assert_eq!(frame.copy_static, [true, true]);

        let steady = cache.compute(&sun_moved);
        assert_eq!(steady.static_rebuild, [false, false]);
        assert_eq!(steady.copy_static, [false, false]);
    }

    #[test]
    fn shadow_cache_dynamic_overlay_copies_and_clears_after_removal() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let static_input = cache_input(&camera);
        let initial = cache.compute(&static_input);
        assert_eq!(initial.static_rebuild, [true, true]);

        let dynamic_input = ShadowFrameInput { has_dynamic: true, ..static_input };
        let with_dynamic = cache.compute(&dynamic_input);
        assert_eq!(with_dynamic.static_rebuild, [false, false]);
        assert_eq!(with_dynamic.copy_static, [true, true]);
        assert_eq!(
            with_dynamic.primary_modes,
            [
                CascadeCullMode::All,
                CascadeCullMode::All,
                CascadeCullMode::Skip,
                CascadeCullMode::Skip,
            ]
        );
        assert_eq!(
            with_dynamic.dynamic_modes,
            [
                CascadeCullMode::Skip,
                CascadeCullMode::Skip,
                CascadeCullMode::DynamicOnly,
                CascadeCullMode::DynamicOnly,
            ]
        );
        assert!(with_dynamic.has_dynamic_overlay());

        let final_static_copy_frame = cache.compute(&static_input);
        assert_eq!(final_static_copy_frame.static_rebuild, [false, false]);
        assert_eq!(final_static_copy_frame.copy_static, [true, true]);
        assert_eq!(
            final_static_copy_frame.dynamic_modes,
            [CascadeCullMode::Skip; MAX_SHADOW_CASCADES]
        );
        assert!(!final_static_copy_frame.has_dynamic_overlay());

        let frame_without_copy_or_dynamic_draw = cache.compute(&static_input);
        assert_eq!(frame_without_copy_or_dynamic_draw.static_rebuild, [false, false]);
        assert_eq!(frame_without_copy_or_dynamic_draw.copy_static, [false, false]);
        assert_eq!(
            frame_without_copy_or_dynamic_draw.dynamic_modes,
            [CascadeCullMode::Skip; MAX_SHADOW_CASCADES]
        );
    }

    #[test]
    fn pack_cascade_modes_encodes_two_bits_per_cascade() {
        let packed = pack_cascade_modes([
            CascadeCullMode::All,
            CascadeCullMode::Skip,
            CascadeCullMode::StaticOnly,
            CascadeCullMode::DynamicOnly,
        ]);
        assert_eq!(packed & 3, 1);
        assert_eq!((packed >> 2) & 3, 0);
        assert_eq!((packed >> 4) & 3, 2);
        assert_eq!((packed >> 6) & 3, 3);
    }

    #[test]
    fn mask_params_carry_filter_bias_and_fade_settings() {
        let settings = ShadowSettings {
            csm: CascadeSettings { fade_fraction: 0.3, ..CSM },
            filter: ShadowFilterSettings {
                blocker_samples: 24,
                pcf_samples: 16,
                penumbra_scale: 1.0,
                max_penumbra: 0.8,
                min_texels: 2.0,
                cone_angle: 6.0,
                blocker_distance_scale: 0.7,
                max_compare_offset: 0.4,
                max_compare_offset_fraction: 0.2,
            },
            bias: ShadowBiasSettings { normal: 0.5, normal_slope: 2.0, depth: 0.6 },
            ..ShadowSettings::default()
        };
        let params = ShadowMaskParams::new(Mat4::IDENTITY, Vec3::ZERO, 160, 90, &settings);
        assert_eq!((params.width, params.height), (160, 90));
        assert_eq!(params.blocker_samples, 24);
        assert_eq!(params.pcf_samples, 16);
        assert_eq!(params.max_penumbra, 0.8);
        assert_eq!(params.min_filter_texels, 2.0);
        assert!((params.cone_tan - 0.105_104_24).abs() < 1e-6, "{}", params.cone_tan);
        assert_eq!(params.blocker_distance_scale, 0.7);
        assert_eq!(params.max_compare_offset, 0.4);
        assert_eq!(params.max_compare_offset_fraction, 0.2);
        assert_eq!(params.normal_bias_texels, 0.5);
        assert_eq!(params.normal_slope_bias_texels, 2.0);
        assert_eq!(params.depth_bias_texels, 0.6);
        assert_eq!(params.fade_fraction, 0.3);
    }

    #[test]
    fn shadow_sun_angular_radius_tracks_sun_diameter_and_penumbra_scale() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let bodies = SkyBodies::from_scene([CelestialBody {
            direction: Vec3::Y,
            angular_diameter_degrees: 2.0,
            lit: true,
        }]);
        let penumbra_scale = 1.5;
        let expected = bodies.lit_angular_radius_radians() * penumbra_scale;
        let mut cache = ShadowCache::default();
        let frame = cache
            .compute(&ShadowFrameInput { sun_angular_radius: expected, ..cache_input(&camera) });
        assert!((frame.uniforms.sun_angular_radius - expected).abs() < 1e-7);
    }

    #[test]
    fn contact_params_carry_settings() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let list = build_bend_dispatches(camera.view_projection(16.0 / 9.0), Vec3::Y, 160, 90);
        let settings = ContactShadowSettings {
            enabled: true,
            step_count: 100,
            thickness: 0.004,
            contrast: 8.0,
            bilinear_threshold: 0.5,
            opacity: 0.25,
        };
        let params =
            ContactShadowParams::for_dispatch(&list, &BendDispatch::default(), &settings, 160, 90);
        assert_eq!(params.sample_count, 100);
        assert_eq!(params.surface_thickness, 0.004);
        assert_eq!(params.shadow_contrast, 8.0);
        assert_eq!(params.bilinear_threshold, 0.5);
        assert_eq!(params.opacity, 0.25);
    }
}
