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
    reserved0: f32,
    reserved1: f32,
    reserved2: f32,
}

struct VertexIn {
    @location(0) position: vec3f,
    @location(1) normal: vec2f,
}

struct VertexOut {
    @builtin(position) clip: vec4f,
    @location(0) world: vec3f,
    @location(1) normal: vec3f,
    @location(2) @interpolate(flat) material: u32,
}

const DEPTH_VIEW_NEAR: f32 = 0.05;
const DEPTH_VIEW_RANGE: f32 = 10000.0;

@group(1) @binding(0) var<storage, read> instances: array<Instance>;
@group(1) @binding(1) var<storage, read> materials: array<Material>;

fn decode_octahedral(encoded: vec2f) -> vec3f {
    var normal = vec3f(encoded, 1.0 - abs(encoded.x) - abs(encoded.y));
    let fold = max(-normal.z, 0.0);
    normal.x += select(fold, -fold, normal.x >= 0.0);
    normal.y += select(fold, -fold, normal.y >= 0.0);
    return safe_normalize(normal, vec3f(0.0, 0.0, 1.0));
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
    var out: VertexOut;
    out.clip = frame.view_projection * vec4f(world, 1.0);
    out.world = world;
    out.normal = cofactor * decode_octahedral(vertex.normal) * select(1.0, -1.0, mirrored);
    out.material = instance.material;
    return out;
}

fn surface_at(in: VertexOut) -> Surface {
    let material = materials[in.material];
    var surface: Surface;
    surface.base_color = material.base_color;
    surface.metallic = material.metallic;
    surface.roughness = material.roughness;
    surface.normal = safe_normalize(in.normal, vec3f(0.0, 1.0, 0.0));
    return surface;
}

fn depth_shade(world: vec3f) -> f32 {
    let distance = max(length(frame.camera_position - world), DEPTH_VIEW_NEAR);
    return 1.0 - saturate(log2(distance / DEPTH_VIEW_NEAR) / log2(DEPTH_VIEW_RANGE));
}

@fragment
fn fs_lit(in: VertexOut) -> @location(0) vec4f {
    let surface = surface_at(in);
    let to_view = safe_normalize(frame.camera_position - in.world, surface.normal);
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
        default: {
            return vec4f(limit_half(shade(surface, to_view) * frame.exposure), 1.0);
        }
    }
}

@fragment
fn fs_brightness(in: VertexOut) -> @location(0) f32 {
    let surface = surface_at(in);
    let to_view = safe_normalize(frame.camera_position - in.world, surface.normal);
    return max(luminance(shade(surface, to_view)), 0.0);
}

@fragment
fn fs_wireframe(in: VertexOut) -> @location(0) vec4f {
    return vec4f(1.0);
}
