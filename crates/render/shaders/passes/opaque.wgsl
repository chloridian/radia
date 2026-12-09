enable wgpu_binding_array;

struct Instance {
    row0: vec4f,
    row1: vec4f,
    row2: vec4f,
    material: u32,
    mesh: u32,
    reserved: vec2u,
}

struct Material {
    base_color: vec3f,
    metallic: f32,
    roughness: f32,
    normal_scale: f32,
    base_color_texture: u32,
    normal_texture: u32,
    roughness_metallic_texture: u32,
    occlusion_texture: u32,
    occlusion_strength: f32,
    reserved0: u32,
}

struct DepthVertexIn {
    @location(0) position: vec3f,
    @location(1) frame: u32,
}

struct DepthVertexOut {
    @invariant @builtin(position) clip: vec4f,
    @location(0) normal: vec3f,
}

struct InstanceVertex {
    world: vec3f,
    normal: vec3f,
    tangent: vec4f,
}

struct VertexIn {
    @location(0) position: vec3f,
    @location(1) frame: u32,
    @location(2) uv: vec2f,
}

struct VertexOut {
    @invariant @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) @interpolate(flat) material: u32,
    @location(3) uv: vec2f,
    @location(4) tangent: vec4f,
}

const DEPTH_VIEW_NEAR: f32 = 0.05;
const DEPTH_VIEW_RANGE: f32 = 10000.0;
const SPECULAR_AA_VARIANCE: f32 = 0.15;
const SPECULAR_AA_THRESHOLD: f32 = 0.2;

@group(1) @binding(0) var<storage, read> instances: array<Instance>;
@group(1) @binding(1) var<storage, read> materials: array<Material>;
@group(2) @binding(0) var textures: binding_array<texture_2d<f32>, 4096>;
@group(2) @binding(1) var material_sampler: sampler;
@group(3) @binding(0) var<uniform> shadows: ShadowUniforms;
@group(3) @binding(1) var sun_shadow_mask: texture_2d<f32>;
@group(3) @binding(2) var contact_shadow_map: texture_2d<f32>;
@group(3) @binding(3) var<uniform> ibl_irradiance: IblIrradiance;
@group(3) @binding(4) var env_cube: texture_cube<f32>;
@group(3) @binding(5) var brdf_lut: texture_2d<f32>;
@group(3) @binding(6) var aerial_perspective_lut: texture_3d<f32>;
@group(3) @binding(7) var env_sampler: sampler;
@group(3) @binding(8) var<uniform> atmosphere: AtmosphereUniforms;
@group(3) @binding(9) var gtao_map: texture_2d<f32>;

fn instance_vertex(instance: Instance, position: vec3f, frame_bits: u32) -> InstanceVertex {
    let local = vec4f(position, 1.0);
    let col0 = vec3f(instance.row0.x, instance.row1.x, instance.row2.x);
    let col1 = vec3f(instance.row0.y, instance.row1.y, instance.row2.y);
    let col2 = vec3f(instance.row0.z, instance.row1.z, instance.row2.z);
    let cofactor = mat3x3f(cross(col1, col2), cross(col2, col0), cross(col0, col1));
    let mirror_sign = select(1.0, -1.0, dot(col0, cross(col1, col2)) < 0.0);
    let tangent_frame = decode_tangent_frame(frame_bits);
    var out: InstanceVertex;
    out.world = vec3f(dot(instance.row0, local), dot(instance.row1, local), dot(instance.row2, local));
    out.normal = cofactor * tangent_frame.normal * mirror_sign;
    out.tangent = vec4f(mat3x3f(col0, col1, col2) * tangent_frame.tangent, tangent_frame.handedness * mirror_sign);
    return out;
}

@vertex
fn vs_depth(vertex: DepthVertexIn, @builtin(instance_index) index: u32) -> DepthVertexOut {
    let transformed = instance_vertex(instances[index], vertex.position, vertex.frame);
    var out: DepthVertexOut;
    out.clip = frame.view_projection * vec4f(transformed.world, 1.0);
    out.normal = transformed.normal;
    return out;
}

@fragment
fn fs_depth_normal(in: DepthVertexOut) -> @location(0) vec4f {
    let normal = safe_normalize(in.normal, vec3f(0.0, 1.0, 0.0));
    return vec4f(normal * 0.5 + 0.5, 1.0);
}

@vertex
fn vs_opaque(vertex: VertexIn, @builtin(instance_index) index: u32) -> VertexOut {
    let instance = instances[index];
    let transformed = instance_vertex(instance, vertex.position, vertex.frame);
    var out: VertexOut;
    out.clip = frame.view_projection * vec4f(transformed.world, 1.0);
    out.world = transformed.world;
    out.normal = transformed.normal;
    out.tangent = transformed.tangent;
    out.uv = vertex.uv;
    out.material = instance.material;
    return out;
}

fn specular_antialiased_roughness(roughness: f32, normal: vec3f) -> f32 {
    let du = dpdx(normal);
    let dv = dpdy(normal);
    let variance = SPECULAR_AA_VARIANCE * (dot(du, du) + dot(dv, dv));
    let kernel = min(2.0 * variance, SPECULAR_AA_THRESHOLD);
    let alpha = roughness * roughness;
    return sqrt(sqrt(saturate(alpha * alpha + kernel)));
}

fn surface_at(in: VertexOut, geometric: vec3f) -> Surface {
    let material = materials[in.material];
    let base = textureSample(textures[material.base_color_texture], material_sampler, in.uv);
    let packed = textureSample(textures[material.roughness_metallic_texture], material_sampler, in.uv);
    let encoded = textureSample(textures[material.normal_texture], material_sampler, in.uv);
    let occlusion = textureSample(textures[material.occlusion_texture], material_sampler, in.uv).r;
    let xy = encoded.rg * 2.0 - 1.0;
    let tangent_normal = vec3f(xy * material.normal_scale, sqrt(saturate(1.0 - dot(xy, xy))));
    let tangent = safe_normalize(in.tangent.xyz - geometric * dot(geometric, in.tangent.xyz), vec3f(1.0, 0.0, 0.0));
    let bitangent = cross(geometric, tangent) * in.tangent.w;
    let mapped = safe_normalize(tangent * tangent_normal.x + bitangent * tangent_normal.y + geometric * tangent_normal.z, geometric);
    let roughness = max(material.roughness * packed.r, MIN_ROUGHNESS);
    var surface: Surface;
    surface.base_color = material.base_color * base.rgb;
    surface.metallic = material.metallic * packed.g;
    surface.roughness = specular_antialiased_roughness(roughness, geometric);
    surface.normal = select(geometric, mapped, material.normal_texture != 0u);
    let ao_material = mix(1.0, occlusion, material.occlusion_strength);
    let gtao_size = vec2i(textureDimensions(gtao_map));
    let gtao_coord = clamp(vec2i(in.clip.xy), vec2i(0), gtao_size - vec2i(1));
    let ao_gtao = textureLoad(gtao_map, gtao_coord, 0).r;
    surface.ao = min(ao_material, ao_gtao);
    return surface;
}

fn depth_shade(world: vec3f) -> f32 {
    let distance = max(length(frame.camera_position - world), DEPTH_VIEW_NEAR);
    return 1.0 - saturate(log2(distance / DEPTH_VIEW_NEAR) / log2(DEPTH_VIEW_RANGE));
}

fn shade_surface(surface: Surface, to_view: vec3f, shadow: f32) -> vec3f {
    let n_dot_v = max(dot(surface.normal, to_view), MIN_N_DOT_V);
    let reflection = reflect(-to_view, surface.normal);
    let max_mip = f32(max(textureNumLevels(env_cube), 1u) - 1u);
    let lod = saturate(surface.roughness) * max_mip;
    let diffuse_irradiance = evaluate_sh_irradiance(surface.normal, ibl_irradiance);
    let prefiltered = textureSampleLevel(env_cube, env_sampler, reflection, lod).rgb;
    let env_brdf = textureSampleLevel(
        brdf_lut,
        env_sampler,
        vec2f(n_dot_v, saturate(surface.roughness)),
        0.0,
    ).rg;
    return shade(surface, to_view, shadow, diffuse_irradiance, prefiltered, env_brdf);
}

@fragment
fn fs_lit(in: VertexOut) -> @location(0) vec4f {
    let geometric = safe_normalize(in.normal, vec3f(0.0, 1.0, 0.0));
    let surface = surface_at(in, geometric);
    let to_view = safe_normalize(frame.camera_position - in.world, surface.normal);
    let view_depth = dot(in.world - frame.camera_position, shadows.camera_forward);
    switch frame.view_mode {
        case VIEW_BASE_COLOR: {
            return vec4f(surface.base_color, 1.0);
        }
        case VIEW_NORMAL: {
            return vec4f(surface.normal * 0.5 + 0.5, 1.0);
        }
        case VIEW_ROUGHNESS: {
            return vec4f(vec3f(surface.roughness), 1.0);
        }
        case VIEW_METALLIC: {
            return vec4f(vec3f(surface.metallic), 1.0);
        }
        case VIEW_DEPTH: {
            return vec4f(vec3f(depth_shade(in.world)), 1.0);
        }
        case VIEW_SHADOW_CASCADES: {
            let mask_shadow = select(
                1.0,
                textureLoad(sun_shadow_mask, vec2i(in.clip.xy), 0).r,
                shadows.enabled != 0u,
            );
            let tint = cascade_debug_color(
                shadows.cascade_splits,
                shadows.max_cascades,
                shadows.blend_fraction,
                shadows.enabled,
                mask_shadow,
                view_depth,
            );
            return vec4f(tint, 1.0);
        }
        case VIEW_CONTACT_SHADOWS: {
            let contact = select(
                1.0,
                textureLoad(contact_shadow_map, vec2i(in.clip.xy), 0).r,
                shadows.contact_enabled != 0u,
            );
            return vec4f(vec3f(contact), 1.0);
        }
        case VIEW_AMBIENT_OCCLUSION: {
            return vec4f(vec3f(surface.ao), 1.0);
        }
        default: {
            let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
            let mask_shadow = select(
                1.0,
                textureLoad(sun_shadow_mask, vec2i(in.clip.xy), 0).r,
                shadows.enabled != 0u,
            );
            let shadow = select(0.0, mask_shadow, dot(geometric, to_light) > 0.0);
            var lit = shade_surface(surface, to_view, shadow);
            if atmosphere.sky_mode == 0u {
                let dist_km = length(in.world - frame.camera_position) * 0.001;
                let ap_fade = smoothstep(0.005, 0.025, dist_km);
                if ap_fade > 0.0 {
                    let slice = sqrt(saturate(dist_km / max(atmosphere.aerial_max_distance_km, 0.001)));
                    let clip_pos = frame.view_projection * vec4f(in.world, 1.0);
                    let ndc = clip_pos.xy / max(abs(clip_pos.w), 1e-6);
                    let screen_uv = saturate(vec2f(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5));
                    let ap = textureSampleLevel(
                        aerial_perspective_lut,
                        env_sampler,
                        vec3f(screen_uv, slice),
                        0.0,
                    );
                    lit = mix(lit, lit * ap.a + ap.rgb, ap_fade);
                }
            }
            return vec4f(limit_half(lit * frame.exposure), 1.0);
        }
    }
}

@fragment
fn fs_luminance(in: VertexOut) -> @location(0) f32 {
    let geometric = safe_normalize(in.normal, vec3f(0.0, 1.0, 0.0));
    let surface = surface_at(in, geometric);
    let to_view = safe_normalize(frame.camera_position - in.world, surface.normal);
    let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
    let mask_shadow = select(
        1.0,
        textureLoad(sun_shadow_mask, vec2i(in.clip.xy), 0).r,
        shadows.enabled != 0u,
    );
    let shadow = select(0.0, mask_shadow, dot(geometric, to_light) > 0.0);
    return max(luminance(shade_surface(surface, to_view, shadow)), 0.0);
}

@fragment
fn fs_wireframe(in: VertexOut) -> @location(0) vec4f {
    return vec4f(1.0);
}
