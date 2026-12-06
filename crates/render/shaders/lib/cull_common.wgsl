struct MeshSpan {
    first_index: u32,
    index_count: u32,
    first_vertex: i32,
    resident: u32,
    bounds_center: vec3f,
    bounds_radius: f32,
}

struct CullObject {
    world_bounds: vec4f,
    instance_index: u32,
    mesh_index: u32,
    flags: u32,
    _pad: u32,
}

struct DrawIndexedIndirectArgs {
    index_count: u32,
    instance_count: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
}

const FLAG_MIRRORED: u32 = 1u << 0u;
const FLAG_GROUND: u32 = 1u << 1u;
const FLAG_RESIDENT: u32 = 1u << 2u;
const FLAG_DYNAMIC: u32 = 1u << 3u;

const CULL_SHOW_GROUND: u32 = 1u << 0u;
const CULL_MULTI_DRAW_COUNT: u32 = 1u << 1u;

fn in_frustum(planes: array<vec4f, 6>, center: vec3f, radius: f32) -> bool {
    for (var i = 0u; i < 6u; i = i + 1u) {
        let plane = planes[i];
        if dot(plane.xyz, center) + plane.w < -radius {
            return false;
        }
    }
    return true;
}

fn empty_draw() -> DrawIndexedIndirectArgs {
    return DrawIndexedIndirectArgs(0u, 0u, 0u, 0, 0u);
}

fn make_draw(mesh: MeshSpan, instance_index: u32) -> DrawIndexedIndirectArgs {
    return DrawIndexedIndirectArgs(mesh.index_count, 1u, mesh.first_index, mesh.first_vertex, instance_index);
}
