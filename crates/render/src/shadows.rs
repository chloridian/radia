use bytemuck::{Pod, Zeroable};
use glam::{
    Mat4, Vec3, Vec4,
    camera::rh::{proj::directx, view},
};

use crate::{
    camera::Camera,
    culling::{INDIRECT_ARGS_SIZE, MAX_OBJECTS, extract_frustum_planes},
};

pub(crate) const SHADOW_CASCADES: usize = 4;
pub(crate) const CACHED_CASCADE_START: usize = 2;
pub(crate) const CACHED_CASCADE_COUNT: usize = SHADOW_CASCADES - CACHED_CASCADE_START;
pub(crate) const CACHED_CASCADE_MARGIN: f32 = 1.20;
pub(crate) const SHADOW_RESOLUTION: u32 = 2048;
pub(crate) const SHADOW_MAX_DISTANCE: f32 = 160.0;
pub(crate) const SHADOW_SPLIT_LAMBDA: f32 = 0.85;
pub(crate) const SHADOW_BLEND_FRACTION: f32 = 0.15;
pub(crate) const SUN_ANGULAR_RADIUS: f32 = 0.012;
pub(crate) const SHADOW_CASTER_PADDING: f32 = 150.0;
pub(crate) const SHADOW_INDIRECT_LIST_COUNT: usize = SHADOW_CASCADES * 2;
pub(crate) const SHADOW_DRAW_COUNTS_BYTES: u64 =
    (SHADOW_INDIRECT_LIST_COUNT * size_of::<u32>()) as u64;
pub(crate) const CONTACT_SHADOW_STEPS: u32 = 12;
pub(crate) const CONTACT_SHADOW_WORKGROUP_SIZE: u32 = 64;
pub(crate) const MAX_BEND_DISPATCHES: usize = 4;

const VERTICAL_SUN_THRESHOLD: f32 = 0.99;
const SUN_DIR_EPSILON_SQ: f32 = 1e-8;
const BEND_WAVE_SIZE: i32 = CONTACT_SHADOW_WORKGROUP_SIZE as i32;
const BEND_LIGHT_XY_LIMIT: f32 = 1_000_000.0;
const BEND_PARALLEL_W_EPSILON: f32 = 1e-5;
const CONTACT_SURFACE_THICKNESS: f32 = 0.006;
const CONTACT_BILINEAR_THRESHOLD: f32 = 0.25;
const CONTACT_SHADOW_CONTRAST: f32 = 1.0;

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowUniforms {
    pub(crate) view_projections: [[[f32; 4]; 4]; SHADOW_CASCADES],
    pub(crate) cascade_splits: [f32; SHADOW_CASCADES],
    pub(crate) texel_sizes: [f32; SHADOW_CASCADES],
    pub(crate) depth_ranges: [f32; SHADOW_CASCADES],
    pub(crate) camera_forward: [f32; 3],
    pub(crate) enabled: u32,
    pub(crate) resolution: u32,
    pub(crate) sun_angular_radius: f32,
    pub(crate) blend_fraction: f32,
    pub(crate) contact_enabled: u32,
    pub(crate) temporal_frame: u32,
    pub(crate) _pad: [u32; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ContactShadowParams {
    pub(crate) light_projection: [f32; 4],
    pub(crate) inv_depth_texture_size: [f32; 2],
    pub(crate) near: f32,
    pub(crate) surface_thickness: f32,
    pub(crate) bilinear_threshold: f32,
    pub(crate) shadow_contrast: f32,
    pub(crate) wave_offset: [i32; 2],
    pub(crate) light_xy: [i32; 2],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) steps: u32,
    pub(crate) temporal_frame: u32,
    pub(crate) dispatch_mode: u32,
    pub(crate) _pad: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct BendDispatch {
    pub(crate) wave_offset: [i32; 2],
    pub(crate) wave_count: [u32; 3],
    pub(crate) dispatch_mode: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct BendDispatchList {
    pub(crate) light_projection: [f32; 4],
    pub(crate) light_xy: [i32; 2],
    dispatches: [BendDispatch; MAX_BEND_DISPATCHES],
    count: usize,
}

impl BendDispatchList {
    #[must_use]
    pub(crate) fn as_slice(&self) -> &[BendDispatch] {
        &self.dispatches[..self.count]
    }

    #[must_use]
    pub(crate) fn params(
        &self,
        dispatch: BendDispatch,
        width: u32,
        height: u32,
        temporal_frame: u32,
    ) -> ContactShadowParams {
        ContactShadowParams {
            light_projection: self.light_projection,
            inv_depth_texture_size: [1.0 / (width.max(1) as f32), 1.0 / (height.max(1) as f32)],
            near: Camera::NEAR,
            surface_thickness: CONTACT_SURFACE_THICKNESS,
            bilinear_threshold: CONTACT_BILINEAR_THRESHOLD,
            shadow_contrast: CONTACT_SHADOW_CONTRAST,
            wave_offset: dispatch.wave_offset,
            light_xy: self.light_xy,
            width,
            height,
            steps: CONTACT_SHADOW_STEPS,
            temporal_frame,
            dispatch_mode: dispatch.dispatch_mode,
            _pad: 0,
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowCascadeUniform {
    pub(crate) view_projection: [[f32; 4]; 4],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u32)]
pub(crate) enum CascadeCullMode {
    #[default]
    Skip = 0,
    All = 1,
    StaticOnly = 2,
    DynamicOnly = 3,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub(crate) struct ShadowCullParams {
    pub(crate) planes: [[[f32; 4]; 6]; SHADOW_CASCADES],
    pub(crate) texel_sizes: [f32; SHADOW_CASCADES],
    pub(crate) object_count: u32,
    pub(crate) list_stride: u32,
    pub(crate) flags: u32,
    pub(crate) cascade_modes: u32,
}

pub(crate) struct ShadowFrameInput<'a> {
    pub(crate) camera: &'a Camera,
    pub(crate) aspect: f32,
    pub(crate) to_sun: Vec3,
    pub(crate) enabled: bool,
    pub(crate) contact_enabled: bool,
    pub(crate) temporal_frame: u32,
    pub(crate) static_revision: u64,
    pub(crate) show_ground: bool,
    pub(crate) has_dynamic: bool,
}

pub(crate) struct ShadowFrame {
    pub(crate) uniforms: ShadowUniforms,
    pub(crate) cascades: [ShadowCascadeUniform; SHADOW_CASCADES],
    pub(crate) planes: [[[f32; 4]; 6]; SHADOW_CASCADES],
    pub(crate) primary_modes: [CascadeCullMode; SHADOW_CASCADES],
    pub(crate) dynamic_modes: [CascadeCullMode; SHADOW_CASCADES],
    pub(crate) static_rebuild: [bool; CACHED_CASCADE_COUNT],
    pub(crate) copy_static: [bool; CACHED_CASCADE_COUNT],
}

impl ShadowFrame {
    #[must_use]
    pub(crate) fn has_dynamic_overlay(&self) -> bool {
        self.dynamic_modes.iter().any(|&mode| mode != CascadeCullMode::Skip)
    }
}

#[derive(Clone, Copy, Debug)]
struct CachedCascade {
    snapped_center: Vec3,
    padded_radius: f32,
    view_projection: [[f32; 4]; 4],
    texel_size: f32,
    depth_range: f32,
    planes: [[f32; 4]; 6],
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ShadowCache {
    cascades: [Option<CachedCascade>; CACHED_CASCADE_COUNT],
    last_static_revision: u64,
    last_show_ground: bool,
    last_sun_dir: Vec3,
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
        let splits = compute_split_distances();
        if !input.enabled {
            let identity = Mat4::IDENTITY.to_cols_array_2d();
            return ShadowFrame {
                uniforms: ShadowUniforms {
                    view_projections: [identity; SHADOW_CASCADES],
                    cascade_splits: splits,
                    texel_sizes: [1.0; SHADOW_CASCADES],
                    depth_ranges: [1.0; SHADOW_CASCADES],
                    camera_forward: forward.to_array(),
                    enabled: 0,
                    resolution: SHADOW_RESOLUTION,
                    sun_angular_radius: SUN_ANGULAR_RADIUS,
                    blend_fraction: SHADOW_BLEND_FRACTION,
                    contact_enabled: 0,
                    temporal_frame: input.temporal_frame,
                    _pad: [0; 3],
                },
                cascades: [ShadowCascadeUniform { view_projection: identity }; SHADOW_CASCADES],
                planes: [[[0.0; 4]; 6]; SHADOW_CASCADES],
                primary_modes: [CascadeCullMode::Skip; SHADOW_CASCADES],
                dynamic_modes: [CascadeCullMode::Skip; SHADOW_CASCADES],
                static_rebuild: [false; CACHED_CASCADE_COUNT],
                copy_static: [false; CACHED_CASCADE_COUNT],
            };
        }

        let sun_dir = input.to_sun.normalize_or(Vec3::Y);
        let up = if sun_dir.y.abs() > VERTICAL_SUN_THRESHOLD { Vec3::Z } else { Vec3::Y };
        let light_right = up.cross(sun_dir).normalize();
        let light_up = sun_dir.cross(light_right);
        let tan_half_fov = (input.camera.fov_y * 0.5).tan();

        let global_invalid = input.static_revision != self.last_static_revision
            || input.show_ground != self.last_show_ground
            || (sun_dir - self.last_sun_dir).length_squared() > SUN_DIR_EPSILON_SQ;

        let mut view_projections = [[[0.0; 4]; 4]; SHADOW_CASCADES];
        let mut texel_sizes = [0.0; SHADOW_CASCADES];
        let mut depth_ranges = [0.0; SHADOW_CASCADES];
        let mut cascades =
            [ShadowCascadeUniform { view_projection: [[0.0; 4]; 4] }; SHADOW_CASCADES];
        let mut planes = [[[0.0; 4]; 6]; SHADOW_CASCADES];
        let mut primary_modes = [CascadeCullMode::Skip; SHADOW_CASCADES];
        let mut dynamic_modes = [CascadeCullMode::Skip; SHADOW_CASCADES];
        let mut static_rebuild = [false; CACHED_CASCADE_COUNT];
        let mut copy_static = [false; CACHED_CASCADE_COUNT];

        for c in 0..SHADOW_CASCADES {
            let split_near = if c == 0 { Camera::NEAR } else { splits[c - 1] };
            let split_far = splits[c];

            // Compute the enclosing sphere radius in camera-local space so texel size
            // is invariant to camera rotation and translation.
            let z_mid = 0.5 * (split_near + split_far);
            let dz = 0.5 * (split_far - split_near);
            let half_h_far = split_far * tan_half_fov;
            let half_w_far = half_h_far * input.aspect;
            let fresh_radius = (half_w_far * half_w_far + half_h_far * half_h_far + dz * dz).sqrt();
            let world_center = input.camera.position + forward * z_mid;

            let built = if c < CACHED_CASCADE_START {
                primary_modes[c] = CascadeCullMode::All;
                build_cascade(world_center, fresh_radius, light_right, light_up, sun_dir, up)
            } else {
                let slot = c - CACHED_CASCADE_START;
                let existing = self.cascades[slot];
                let invalid = global_invalid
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
                    let padded_radius = fresh_radius * CACHED_CASCADE_MARGIN;
                    let rebuilt = build_cascade(
                        world_center,
                        padded_radius,
                        light_right,
                        light_up,
                        sun_dir,
                        up,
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
                            fresh_radius * CACHED_CASCADE_MARGIN,
                            light_right,
                            light_up,
                            sun_dir,
                            up,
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
        self.last_show_ground = input.show_ground;
        self.last_sun_dir = sun_dir;

        ShadowFrame {
            uniforms: ShadowUniforms {
                view_projections,
                cascade_splits: splits,
                texel_sizes,
                depth_ranges,
                camera_forward: forward.to_array(),
                enabled: 1,
                resolution: SHADOW_RESOLUTION,
                sun_angular_radius: SUN_ANGULAR_RADIUS,
                blend_fraction: SHADOW_BLEND_FRACTION,
                contact_enabled: u32::from(input.contact_enabled),
                temporal_frame: input.temporal_frame,
                _pad: [0; 3],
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
pub(crate) fn pack_cascade_modes(modes: [CascadeCullMode; SHADOW_CASCADES]) -> u32 {
    let mut packed = 0u32;
    for (index, mode) in modes.into_iter().enumerate() {
        packed |= (mode as u32) << (index * 2);
    }
    packed
}

#[must_use]
pub(crate) fn compute_split_distances() -> [f32; SHADOW_CASCADES] {
    let near = Camera::NEAR;
    let far = SHADOW_MAX_DISTANCE;
    let mut splits = [0.0; SHADOW_CASCADES];
    for (index, slot) in splits.iter_mut().enumerate() {
        let p = (index + 1) as f32 / SHADOW_CASCADES as f32;
        let log_split = near * (far / near).powf(p);
        let uniform_split = near + (far - near) * p;
        *slot = SHADOW_SPLIT_LAMBDA * log_split + (1.0 - SHADOW_SPLIT_LAMBDA) * uniform_split;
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
) -> CachedCascade {
    let texel_size = (2.0 * radius) / SHADOW_RESOLUTION as f32;
    let ls_x = light_right.dot(world_center);
    let ls_y = light_up.dot(world_center);
    let ls_z = sun_dir.dot(world_center);
    let snapped_x = (ls_x / texel_size).round() * texel_size;
    let snapped_y = (ls_y / texel_size).round() * texel_size;
    let snapped_center = light_right * snapped_x + light_up * snapped_y + sun_dir * ls_z;

    let eye = snapped_center + sun_dir * (radius + SHADOW_CASTER_PADDING);
    let depth_range = 2.0 * radius + SHADOW_CASTER_PADDING;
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
    let mut count = 0;

    let sun_dir = to_light.normalize_or(Vec3::Y);
    let light_clip = view_projection * Vec4::new(sun_dir.x, sun_dir.y, sun_dir.z, 0.0);
    let is_parallel = light_clip.w.abs() < BEND_PARALLEL_W_EPSILON;
    let w_safe = if is_parallel { BEND_PARALLEL_W_EPSILON } else { light_clip.w };
    let light_projection = if is_parallel {
        [light_clip.x, light_clip.y, light_clip.z, 0.0]
    } else {
        light_clip.to_array()
    };

    if width == 0 || height == 0 {
        return BendDispatchList { light_projection, light_xy: [0, 0], dispatches, count: 0 };
    }

    let ndc_x = light_clip.x / w_safe;
    let ndc_y = light_clip.y / w_safe;
    let lx = ((ndc_x * 0.5 + 0.5) * width as f32)
        .clamp(-BEND_LIGHT_XY_LIMIT, BEND_LIGHT_XY_LIMIT)
        .round() as i32;
    let ly = ((0.5 - ndc_y * 0.5) * height as f32)
        .clamp(-BEND_LIGHT_XY_LIMIT, BEND_LIGHT_XY_LIMIT)
        .round() as i32;

    let w = width as i32;
    let h = height as i32;

    // West wedge (+X inward): x < lx and |y - ly| <= lx - x.
    let west_x_max = lx.clamp(0, w);
    if west_x_max > 0 {
        let max_dx = lx;
        let y_min = ly.saturating_sub(max_dx).clamp(0, h);
        let y_max = ly.saturating_add(max_dx).saturating_add(1).clamp(0, h);
        if y_min < y_max {
            let y0_min = if y_min < ly { y_min - BEND_WAVE_SIZE } else { y_min };
            let y0_max = if y_max > ly { y_max + BEND_WAVE_SIZE } else { y_max };
            dispatches[count] = BendDispatch {
                wave_offset: [0, y0_min],
                wave_count: [
                    (west_x_max as u32).div_ceil(CONTACT_SHADOW_WORKGROUP_SIZE),
                    (y0_max - y0_min) as u32,
                    1,
                ],
                dispatch_mode: 0,
            };
            count += 1;
        }
    }

    // East wedge (-X inward): x >= lx and |y - ly| <= x - lx.
    let east_x_min = lx.clamp(0, w);
    if east_x_min < w {
        let max_dx = (w - 1).saturating_sub(lx);
        let y_min = ly.saturating_sub(max_dx).clamp(0, h);
        let y_max = ly.saturating_add(max_dx).saturating_add(1).clamp(0, h);
        if y_min < y_max {
            let y0_min = if y_min < ly { y_min - BEND_WAVE_SIZE } else { y_min };
            let y0_max = if y_max > ly { y_max + BEND_WAVE_SIZE } else { y_max };
            dispatches[count] = BendDispatch {
                wave_offset: [w - 1, y0_min],
                wave_count: [
                    ((w - east_x_min) as u32).div_ceil(CONTACT_SHADOW_WORKGROUP_SIZE),
                    (y0_max - y0_min) as u32,
                    1,
                ],
                dispatch_mode: 1,
            };
            count += 1;
        }
    }

    // North wedge (+Y inward): y < ly and |x - lx| < ly - y.
    let north_y_max = ly.clamp(0, h);
    if north_y_max > 0 {
        let max_dy = ly;
        let x_min = lx.saturating_sub(max_dy).clamp(0, w);
        let x_max = lx.saturating_add(max_dy).saturating_add(1).clamp(0, w);
        if x_min < x_max {
            let x0_min = if x_min < lx { x_min - BEND_WAVE_SIZE } else { x_min };
            let x0_max = if x_max > lx { x_max + BEND_WAVE_SIZE } else { x_max };
            dispatches[count] = BendDispatch {
                wave_offset: [x0_min, 0],
                wave_count: [
                    (north_y_max as u32).div_ceil(CONTACT_SHADOW_WORKGROUP_SIZE),
                    (x0_max - x0_min) as u32,
                    1,
                ],
                dispatch_mode: 2,
            };
            count += 1;
        }
    }

    // South wedge (-Y inward): y > ly and |x - lx| < y - ly.
    let south_y_min = ly.saturating_add(1).clamp(0, h);
    if south_y_min < h {
        let max_dy = (h - 1).saturating_sub(ly);
        let x_min = lx.saturating_sub(max_dy).clamp(0, w);
        let x_max = lx.saturating_add(max_dy).saturating_add(1).clamp(0, w);
        if x_min < x_max {
            let x0_min = if x_min < lx { x_min - BEND_WAVE_SIZE } else { x_min };
            let x0_max = if x_max > lx { x_max + BEND_WAVE_SIZE } else { x_max };
            dispatches[count] = BendDispatch {
                wave_offset: [x0_min, h - 1],
                wave_count: [
                    ((h - south_y_min) as u32).div_ceil(CONTACT_SHADOW_WORKGROUP_SIZE),
                    (x0_max - x0_min) as u32,
                    1,
                ],
                dispatch_mode: 3,
            };
            count += 1;
        }
    }

    BendDispatchList { light_projection, light_xy: [lx, ly], dispatches, count }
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
            enabled,
            contact_enabled,
            temporal_frame,
            static_revision: 1,
            show_ground: true,
            has_dynamic: false,
        })
    }

    #[test]
    fn split_distances_are_strictly_increasing_and_span_range() {
        let splits = compute_split_distances();
        assert!(splits[0] > Camera::NEAR);
        assert!(splits[0] < 7.5, "cascade 0 split too wide: {}", splits[0]);
        for pair in splits.windows(2) {
            assert!(pair[1] > pair[0], "splits not strictly increasing: {splits:?}");
        }
        assert!((splits[SHADOW_CASCADES - 1] - SHADOW_MAX_DISTANCE).abs() < 1e-4);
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

        for c in 0..SHADOW_CASCADES {
            assert_eq!(base.uniforms.texel_sizes[c], rotated.uniforms.texel_sizes[c]);
            assert_eq!(base.uniforms.depth_ranges[c], rotated.uniforms.depth_ranges[c]);
        }

        // Translating the camera shifts a fixed world point by exact integer texels.
        let shifted_camera = Camera {
            position: Vec3::new(3.17, 1.42, -2.89),
            rotation: Quat::IDENTITY,
            fov_y: FRAC_PI_3,
        };
        let shifted = compute_cascades(&shifted_camera, aspect, sun, true, true, 0);
        let world_point = Vec4::new(1.5, 0.25, -4.0, 1.0);
        let res = SHADOW_RESOLUTION as f32;
        for c in 0..SHADOW_CASCADES {
            let vp_a = Mat4::from_cols_array_2d(&base.uniforms.view_projections[c]);
            let vp_b = Mat4::from_cols_array_2d(&shifted.uniforms.view_projections[c]);
            let uv_a = (vp_a * world_point).truncate() * 0.5;
            let uv_b = (vp_b * world_point).truncate() * 0.5;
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

    fn simulate_scanline_pixel(
        dispatch: BendDispatch,
        light_xy: [i32; 2],
        wg_x: u32,
        wg_y: u32,
        step_index: i32,
    ) -> [i32; 2] {
        let step_f = step_index as f32;
        match dispatch.dispatch_mode {
            0 => {
                let x_start = dispatch.wave_offset[0] + (wg_x as i32) * BEND_WAVE_SIZE;
                let y0 = dispatch.wave_offset[1] + (wg_y as i32);
                let dist = (light_xy[0] - x_start).max(1);
                let slope = ((light_xy[1] - y0) as f32 / dist as f32).clamp(-2.0, 2.0);
                [x_start + step_index, y0 + (slope * step_f).round_ties_even() as i32]
            }
            1 => {
                let x_start = dispatch.wave_offset[0] - (wg_x as i32) * BEND_WAVE_SIZE;
                let y0 = dispatch.wave_offset[1] + (wg_y as i32);
                let dist = (x_start - light_xy[0]).max(0);
                let slope = if dist > 0 {
                    ((light_xy[1] - y0) as f32 / dist as f32).clamp(-2.0, 2.0)
                } else {
                    0.0
                };
                [x_start - step_index, y0 + (slope * step_f).round_ties_even() as i32]
            }
            2 => {
                let y_start = dispatch.wave_offset[1] + (wg_x as i32) * BEND_WAVE_SIZE;
                let x0 = dispatch.wave_offset[0] + (wg_y as i32);
                let dist = (light_xy[1] - y_start).max(1);
                let slope = ((light_xy[0] - x0) as f32 / dist as f32).clamp(-2.0, 2.0);
                [x0 + (slope * step_f).round_ties_even() as i32, y_start + step_index]
            }
            _ => {
                let y_start = dispatch.wave_offset[1] - (wg_x as i32) * BEND_WAVE_SIZE;
                let x0 = dispatch.wave_offset[0] + (wg_y as i32);
                let dist = (y_start - light_xy[1]).max(1);
                let slope = ((light_xy[0] - x0) as f32 / dist as f32).clamp(-2.0, 2.0);
                [x0 + (slope * step_f).round_ties_even() as i32, y_start - step_index]
            }
        }
    }

    fn pixel_in_wedge(mode: u32, coord: [i32; 2], light_xy: [i32; 2]) -> bool {
        let dx = light_xy[0] - coord[0];
        let dy = light_xy[1] - coord[1];
        match mode {
            0 => dx > 0 && dy.abs() <= dx,
            1 => dx <= 0 && dy.abs() <= -dx,
            2 => dy > 0 && dx.abs() < dy,
            _ => dy < 0 && dx.abs() < -dy,
        }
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
                list.light_projection.iter().all(|v| v.is_finite()),
                "{label}: non-finite light_projection {:?}",
                list.light_projection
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
                assert_eq!(dispatch.wave_count[2], 1);

                for wg_x in 0..dispatch.wave_count[0] {
                    for wg_y in 0..dispatch.wave_count[1] {
                        for tid in 0..BEND_WAVE_SIZE {
                            let coord =
                                simulate_scanline_pixel(dispatch, list.light_xy, wg_x, wg_y, tid);
                            if coord[0] >= 0
                                && coord[0] < width as i32
                                && coord[1] >= 0
                                && coord[1] < height as i32
                                && pixel_in_wedge(dispatch.dispatch_mode, coord, list.light_xy)
                            {
                                let idx = (coord[1] as u32 * width + coord[0] as u32) as usize;
                                covered[idx] = true;
                            }
                        }
                    }
                }
            }

            let missed = covered.iter().filter(|&&hit| !hit).count();
            assert_eq!(missed, 0, "{label}: missed {missed} pixels (light_xy={:?})", list.light_xy);
        }
    }

    fn cache_input(camera: &Camera) -> ShadowFrameInput<'_> {
        ShadowFrameInput {
            camera,
            aspect: 16.0 / 9.0,
            to_sun: Vec3::new(0.4, 1.0, 0.3).normalize(),
            enabled: true,
            contact_enabled: true,
            temporal_frame: 0,
            static_revision: 1,
            show_ground: true,
            has_dynamic: false,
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
        assert_eq!(frame.dynamic_modes, [CascadeCullMode::Skip; SHADOW_CASCADES]);
        assert_eq!(frame.static_rebuild, [true, true]);
        assert_eq!(frame.copy_static, [true, true]);
        assert!(!frame.has_dynamic_overlay());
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
        assert_eq!(stationary.dynamic_modes, [CascadeCullMode::Skip; SHADOW_CASCADES]);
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

        // Move past C2's 20% margin while staying inside C3's 20% margin.
        let exited_c2 = Camera { position: Vec3::new(20.0, 0.0, 0.0), ..base_camera };
        let frame = cache.compute(&cache_input(&exited_c2));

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
    fn shadow_cache_invalidates_on_revision_ground_and_sun_changes() {
        let camera = Camera { position: Vec3::ZERO, rotation: Quat::IDENTITY, fov_y: FRAC_PI_3 };
        let mut cache = ShadowCache::default();
        let base = cache_input(&camera);
        let initial = cache.compute(&base);
        assert_eq!(initial.static_rebuild, [true, true]);

        let rev_bumped = ShadowFrameInput { static_revision: 2, ..base };
        let frame = cache.compute(&rev_bumped);
        assert_eq!(frame.static_rebuild, [true, true]);
        assert_eq!(frame.copy_static, [true, true]);

        let ground_toggled = ShadowFrameInput { show_ground: false, ..rev_bumped };
        let frame = cache.compute(&ground_toggled);
        assert_eq!(frame.static_rebuild, [true, true]);
        assert_eq!(frame.copy_static, [true, true]);

        let sun_moved =
            ShadowFrameInput { to_sun: Vec3::new(0.5, 1.0, 0.2).normalize(), ..ground_toggled };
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

        // Removing the last dynamic object triggers one final static copy with no dynamic draw.
        let cleared = cache.compute(&static_input);
        assert_eq!(cleared.static_rebuild, [false, false]);
        assert_eq!(cleared.copy_static, [true, true]);
        assert_eq!(cleared.dynamic_modes, [CascadeCullMode::Skip; SHADOW_CASCADES]);
        assert!(!cleared.has_dynamic_overlay());

        // Subsequent static frames skip both copy and dynamic draw.
        let steady = cache.compute(&static_input);
        assert_eq!(steady.static_rebuild, [false, false]);
        assert_eq!(steady.copy_static, [false, false]);
        assert_eq!(steady.dynamic_modes, [CascadeCullMode::Skip; SHADOW_CASCADES]);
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
}
