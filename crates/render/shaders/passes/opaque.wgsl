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
    reserved0: u32,
    reserved1: u32,
    reserved2: u32,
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

@vertex
fn vs_depth(@location(0) position: vec3f, @builtin(instance_index) index: u32) -> @invariant @builtin(position) vec4f {
    let instance = instances[index];
    let local = vec4f(position, 1.0);
    let world = vec3f(dot(instance.row0, local), dot(instance.row1, local), dot(instance.row2, local));
    return frame.view_projection * vec4f(world, 1.0);
}

@vertex
fn vs_opaque(vertex: VertexIn, @builtin(instance_index) index: u32) -> VertexOut {
    let instance = instances[index];
    let position = vec4f(vertex.position, 1.0);
    let world = vec3f(dot(instance.row0, position), dot(instance.row1, position), dot(instance.row2, position));
    let col0 = vec3f(instance.row0.x, instance.row1.x, instance.row2.x);
    let col1 = vec3f(instance.row0.y, instance.row1.y, instance.row2.y);
    let col2 = vec3f(instance.row0.z, instance.row1.z, instance.row2.z);
    let cofactor = mat3x3f(cross(col1, col2), cross(col2, col0), cross(col0, col1));
    let mirrored = dot(col0, cross(col1, col2)) < 0.0;
    let tangent_frame = decode_tangent_frame(vertex.frame);
    let mirror_sign = select(1.0, -1.0, mirrored);
    var out: VertexOut;
    out.clip = frame.view_projection * vec4f(world, 1.0);
    out.world = world;
    out.normal = cofactor * tangent_frame.normal * mirror_sign;
    out.tangent = vec4f(mat3x3f(col0, col1, col2) * tangent_frame.tangent, tangent_frame.handedness * mirror_sign);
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
    return surface;
}

fn depth_shade(world: vec3f) -> f32 {
    let distance = max(length(frame.camera_position - world), DEPTH_VIEW_NEAR);
    return 1.0 - saturate(log2(distance / DEPTH_VIEW_NEAR) / log2(DEPTH_VIEW_RANGE));
}

@fragment
fn fs_lit(in: VertexOut) -> @location(0) vec4f {
    let geometric = safe_normalize(in.normal, vec3f(0.0, 1.0, 0.0));
    let surface = surface_at(in, geometric);
    let to_view = safe_normalize(frame.camera_position - in.world, surface.normal);
    let view_depth = dot(in.world - frame.camera_position, shadows.camera_forward);
    switch frame.debug_view {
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
        default: {
            let to_light = safe_normalize(frame.to_light, vec3f(0.0, 1.0, 0.0));
            let mask_shadow = select(
                1.0,
                textureLoad(sun_shadow_mask, vec2i(in.clip.xy), 0).r,
                shadows.enabled != 0u,
            );
            let shadow = select(0.0, mask_shadow, dot(geometric, to_light) > 0.0);
            return vec4f(limit_half(shade(surface, to_view, shadow) * frame.exposure), 1.0);
        }
    }
}

@fragment
fn fs_brightness(in: VertexOut) -> @location(0) f32 {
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
    return max(luminance(shade(surface, to_view, shadow)), 0.0);
}

@fragment
fn fs_wireframe(in: VertexOut) -> @location(0) vec4f {
    return vec4f(1.0);
}
