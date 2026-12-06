struct ShadowCascade {
    view_projection: mat4x4f,
}

struct Instance {
    row0: vec4f,
    row1: vec4f,
    row2: vec4f,
    prev_row0: vec4f,
    prev_row1: vec4f,
    prev_row2: vec4f,
    material: u32,
    mesh: u32,
    reserved: vec2u,
}

@group(0) @binding(0) var<uniform> cascade: ShadowCascade;
@group(1) @binding(0) var<storage, read> instances: array<Instance>;

@vertex
fn vs_shadow(
    @location(0) position: vec3f,
    @builtin(instance_index) index: u32,
) -> @invariant @builtin(position) vec4f {
    let instance = instances[index];
    let local = vec4f(position, 1.0);
    let world = vec3f(dot(instance.row0, local), dot(instance.row1, local), dot(instance.row2, local));
    return cascade.view_projection * vec4f(world, 1.0);
}
