const ATMO_PI: f32 = 3.14159265358979;
const ATMO_MAX_RADIANCE: f32 = 65000.0;

const BOTTOM_RADIUS: f32 = 6360.0;
const TOP_RADIUS: f32 = 6460.0;
const ATMO_RADIUS_EPS: f32 = 1e-3;

const RAYLEIGH_SCATTERING: vec3f = vec3f(5.802e-3, 13.558e-3, 33.1e-3);
const RAYLEIGH_SCALE_HEIGHT: f32 = 8.0;

const MIE_SCATTERING: vec3f = vec3f(3.996e-3);
const MIE_ABSORPTION: vec3f = vec3f(4.40e-3);
const MIE_EXTINCTION: vec3f = vec3f(3.996e-3 + 4.40e-3);
const MIE_SCALE_HEIGHT: f32 = 1.2;
const MIE_PHASE_G: f32 = 0.8;

const OZONE_ABSORPTION: vec3f = vec3f(0.650e-3, 1.881e-3, 0.085e-3);
const OZONE_CENTER_KM: f32 = 25.0;
const OZONE_HALF_WIDTH_KM: f32 = 15.0;

const GROUND_ALBEDO: vec3f = vec3f(0.3, 0.3, 0.3);

const TRANSMITTANCE_DIMS: vec2f = vec2f(256.0, 64.0);
const MULTISCATTER_DIMS: vec2f = vec2f(32.0, 32.0);
const SKY_VIEW_DIMS: vec2f = vec2f(192.0, 108.0);
const AERIAL_DIMS: vec3f = vec3f(32.0, 32.0, 32.0);

struct AtmosphereUniforms {
    inv_view_projection: mat4x4f,
    camera_position: vec3f,
    camera_altitude_km: f32,
    sun_direction: vec3f,
    sun_angular_radius: f32,
    solar_irradiance: vec3f,
    aerial_max_distance_km: f32,
    sky_view_basis_x: vec3f,
    sky_mode: u32,
    sky_view_basis_z: vec3f,
    sky_intensity: f32,
    sky_rotation_radians: f32,
    _pad0: f32,
    _pad1: f32,
    _pad2: f32,
}

struct MediumSample {
    scattering_rayleigh: vec3f,
    scattering_mie: vec3f,
    scattering: vec3f,
    extinction: vec3f,
}

fn atmo_safe_normalize(v: vec3f, fallback: vec3f) -> vec3f {
    let len_sq = dot(v, v);
    if len_sq > 1e-20 {
        return v * inverseSqrt(len_sq);
    }
    return fallback;
}

fn clamp_atmosphere_radius(r: f32) -> f32 {
    return clamp(r, BOTTOM_RADIUS + ATMO_RADIUS_EPS, TOP_RADIUS - ATMO_RADIUS_EPS);
}

fn from_unit_to_sub_uvs(uv: vec2f, resolution: vec2f) -> vec2f {
    return (uv * (resolution - vec2f(1.0)) + vec2f(0.5)) / resolution;
}

fn ray_sphere_intersect(origin: vec3f, dir: vec3f, radius: f32) -> vec2f {
    let r = length(origin);
    let b = dot(origin, dir);
    let c = (r - radius) * (r + radius);
    let discriminant = b * b - c;
    if discriminant < 0.0 {
        return vec2f(-1.0, -1.0);
    }
    let root = sqrt(max(discriminant, 0.0));
    return vec2f(-b - root, -b + root);
}

fn ray_sphere_intersect_nearest(origin: vec3f, dir: vec3f, radius: f32) -> f32 {
    let hit = ray_sphere_intersect(origin, dir, radius);
    if hit.y < 0.0 {
        return -1.0;
    }
    if hit.x >= 0.0 {
        return hit.x;
    }
    return hit.y;
}

fn uv_to_transmittance_params(uv: vec2f) -> vec2f {
    let x_mu = clamp(uv.x, 0.0, 1.0);
    let x_r = clamp(uv.y, 0.0, 1.0);
    let h = sqrt(max((TOP_RADIUS - BOTTOM_RADIUS) * (TOP_RADIUS + BOTTOM_RADIUS), 0.0));
    let rho = h * x_r;
    let r = clamp_atmosphere_radius(sqrt(rho * rho + BOTTOM_RADIUS * BOTTOM_RADIUS));
    let d_min = TOP_RADIUS - r;
    let d_max = rho + h;
    let d = d_min + x_mu * (d_max - d_min);
    let cos_theta = select((h * h - rho * rho - d * d) / max(2.0 * r * d, 1e-6), 1.0, d <= 1e-6);
    return vec2f(r, clamp(cos_theta, -1.0, 1.0));
}

fn transmittance_params_to_uv(r_in: f32, cos_theta_in: f32) -> vec2f {
    let r = clamp_atmosphere_radius(r_in);
    let mu = clamp(cos_theta_in, -1.0, 1.0);
    let h = sqrt(max((TOP_RADIUS - BOTTOM_RADIUS) * (TOP_RADIUS + BOTTOM_RADIUS), 0.0));
    let rho = sqrt(max((r - BOTTOM_RADIUS) * (r + BOTTOM_RADIUS), 0.0));
    let discriminant = max((TOP_RADIUS - r) * (TOP_RADIUS + r) + r * r * mu * mu, 0.0);
    let d = max(0.0, -r * mu + sqrt(discriminant));
    let d_min = TOP_RADIUS - r;
    let d_max = rho + h;
    let x_mu = (d - d_min) / max(d_max - d_min, 1e-6);
    let x_r = rho / max(h, 1e-6);
    return clamp(vec2f(x_mu, x_r), vec2f(0.0), vec2f(1.0));
}

fn sample_transmittance_lut(
    lut: texture_2d<f32>,
    lut_sampler: sampler,
    r: f32,
    cos_theta: f32,
) -> vec3f {
    let uv = from_unit_to_sub_uvs(transmittance_params_to_uv(r, cos_theta), TRANSMITTANCE_DIMS);
    return textureSampleLevel(lut, lut_sampler, uv, 0.0).rgb;
}

fn sample_multiscatter_lut(
    lut: texture_2d<f32>,
    lut_sampler: sampler,
    r: f32,
    cos_sun_zenith: f32,
) -> vec3f {
    let u = clamp(cos_sun_zenith * 0.5 + 0.5, 0.0, 1.0);
    let v = clamp((r - BOTTOM_RADIUS) / (TOP_RADIUS - BOTTOM_RADIUS), 0.0, 1.0);
    let uv = from_unit_to_sub_uvs(vec2f(u, v), MULTISCATTER_DIMS);
    return textureSampleLevel(lut, lut_sampler, uv, 0.0).rgb;
}

fn rayleigh_phase(cos_theta: f32) -> f32 {
    return (3.0 / (16.0 * ATMO_PI)) * (1.0 + cos_theta * cos_theta);
}

fn mie_phase(cos_theta: f32) -> f32 {
    let g = MIE_PHASE_G;
    let g2 = g * g;
    let num = (1.0 - g2) * (1.0 + cos_theta * cos_theta);
    let denom_base = max(1.0 + g2 - 2.0 * g * cos_theta, 1e-5);
    let denom = (2.0 + g2) * pow(denom_base, 1.5);
    return (3.0 / (8.0 * ATMO_PI)) * (num / denom);
}

fn sample_medium(altitude_km: f32) -> MediumSample {
    let h = max(altitude_km, 0.0);
    let rayleigh_density = exp(-h / RAYLEIGH_SCALE_HEIGHT);
    let mie_density = exp(-h / MIE_SCALE_HEIGHT);
    let ozone_density = max(0.0, 1.0 - abs(h - OZONE_CENTER_KM) / OZONE_HALF_WIDTH_KM);

    let scattering_rayleigh = RAYLEIGH_SCATTERING * rayleigh_density;
    let scattering_mie = MIE_SCATTERING * mie_density;
    let extinction_mie = MIE_EXTINCTION * mie_density;
    let absorption_ozone = OZONE_ABSORPTION * ozone_density;

    let scattering = scattering_rayleigh + scattering_mie;
    let extinction = scattering_rayleigh + extinction_mie + absorption_ozone;
    return MediumSample(scattering_rayleigh, scattering_mie, scattering, extinction);
}

fn sky_view_uv_to_dir(r_in: f32, uv: vec2f) -> vec3f {
    let r = clamp_atmosphere_radius(r_in);
    let v_horizon = sqrt(max((r - BOTTOM_RADIUS) * (r + BOTTOM_RADIUS), 0.0));
    let horizon_lat = -asin(clamp(v_horizon / r, 0.0, 1.0));
    let above_range = 0.5 * ATMO_PI - horizon_lat;
    let below_range = 0.5 * ATMO_PI + horizon_lat;

    let clamped_uv = clamp(uv, vec2f(0.0), vec2f(1.0));
    var lat: f32;
    if clamped_uv.y < 0.5 {
        let coord = 1.0 - 2.0 * clamped_uv.y;
        lat = horizon_lat - coord * coord * below_range;
    } else {
        let coord = 2.0 * clamped_uv.y - 1.0;
        lat = horizon_lat + coord * coord * above_range;
    }
    let phi = (clamped_uv.x - 0.5) * 2.0 * ATMO_PI;
    let cos_lat = cos(lat);
    return vec3f(cos_lat * cos(phi), sin(lat), cos_lat * sin(phi));
}

fn sky_view_dir_to_uv(r_in: f32, dir_local: vec3f) -> vec2f {
    let r = clamp_atmosphere_radius(r_in);
    let v_horizon = sqrt(max((r - BOTTOM_RADIUS) * (r + BOTTOM_RADIUS), 0.0));
    let horizon_lat = -asin(clamp(v_horizon / r, 0.0, 1.0));
    let above_range = 0.5 * ATMO_PI - horizon_lat;
    let below_range = 0.5 * ATMO_PI + horizon_lat;

    let lat = asin(clamp(dir_local.y, -1.0, 1.0));
    var v: f32;
    if lat < horizon_lat {
        let t = clamp((horizon_lat - lat) / max(below_range, 1e-6), 0.0, 1.0);
        v = 0.5 - 0.5 * sqrt(t);
    } else {
        let t = clamp((lat - horizon_lat) / max(above_range, 1e-6), 0.0, 1.0);
        v = 0.5 + 0.5 * sqrt(t);
    }

    var phi = 0.0;
    if abs(dir_local.x) > 1e-7 || abs(dir_local.z) > 1e-7 {
        phi = atan2(dir_local.z, dir_local.x);
    }
    let u = clamp(phi / (2.0 * ATMO_PI) + 0.5, 0.0, 1.0);
    return vec2f(u, clamp(v, 0.0, 1.0));
}

fn reconstruct_view_ray(atmosphere: AtmosphereUniforms, uv: vec2f) -> vec3f {
    let ndc = vec2f(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let far = atmosphere.inv_view_projection * vec4f(ndc, 0.0, 1.0);
    if abs(far.w) > 1e-5 {
        return atmo_safe_normalize(far.xyz / far.w - atmosphere.camera_position, vec3f(0.0, 0.0, -1.0));
    }
    return atmo_safe_normalize(far.xyz, vec3f(0.0, 0.0, -1.0));
}

fn equirectangular_uv(dir: vec3f, rotation_radians: f32) -> vec2f {
    let cos_r = cos(rotation_radians);
    let sin_r = sin(rotation_radians);
    let rot_dir = vec3f(
        dir.x * cos_r + dir.z * sin_r,
        dir.y,
        -dir.x * sin_r + dir.z * cos_r,
    );
    var phi = 0.0;
    if abs(rot_dir.x) > 1e-7 || abs(rot_dir.z) > 1e-7 {
        phi = atan2(rot_dir.z, rot_dir.x);
    }
    let u = fract(phi / (2.0 * ATMO_PI) + 0.5);
    let v = acos(clamp(rot_dir.y, -1.0, 1.0)) / ATMO_PI;
    return vec2f(u, v);
}
