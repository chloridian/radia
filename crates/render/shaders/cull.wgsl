struct CullParams {
    planes: array<vec4f, 6>,
    view_projection: mat4x4f,
    view: mat4x4f,
    proj_00: f32,
    proj_11: f32,
    near: f32,
    hiz_width: u32,
    hiz_height: u32,
    hiz_mips: u32,
    object_count: u32,
    list_stride: u32,
    flags: u32,
    _pad0: u32,
    _pad1: u32,
    _pad2: u32,
}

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

const CULL_SHOW_GROUND: u32 = 1u << 0u;
const CULL_MULTI_DRAW_COUNT: u32 = 1u << 1u;
const CULL_HIZ_ENABLED: u32 = 1u << 3u;

const LIST_P1_NORMAL: u32 = 0u;
const LIST_P1_MIRRORED: u32 = 1u;
const LIST_P2_NORMAL: u32 = 2u;
const LIST_P2_MIRRORED: u32 = 3u;
const LIST_OPAQUE_NORMAL: u32 = 4u;
const LIST_OPAQUE_MIRRORED: u32 = 5u;

@group(0) @binding(0) var<uniform> params: CullParams;
@group(0) @binding(1) var<storage, read> objects: array<CullObject>;
@group(0) @binding(2) var<storage, read> meshes: array<MeshSpan>;
@group(0) @binding(3) var<storage, read> prev_visible: array<u32>;
@group(0) @binding(4) var<storage, read_write> next_visible: array<atomic<u32>>;
@group(0) @binding(5) var<storage, read_write> indirect_draws: array<DrawIndexedIndirectArgs>;
@group(0) @binding(6) var<storage, read_write> draw_counts: array<atomic<u32>, 6>;

@group(1) @binding(0) var hiz: texture_2d<f32>;

fn in_frustum(center: vec3f, radius: f32) -> bool {
    for (var i = 0u; i < 6u; i = i + 1u) {
        let plane = params.planes[i];
        if dot(plane.xyz, center) + plane.w < -radius {
            return false;
        }
    }
    return true;
}

fn was_visible(id: u32) -> bool {
    let word = prev_visible[id >> 5u];
    return (word & (1u << (id & 31u))) != 0u;
}

fn mark_visible(id: u32) {
    let mask = 1u << (id & 31u);
    atomicOr(&next_visible[id >> 5u], mask);
}

fn empty_draw() -> DrawIndexedIndirectArgs {
    return DrawIndexedIndirectArgs(0u, 0u, 0u, 0, 0u);
}

fn make_draw(mesh: MeshSpan, instance_index: u32) -> DrawIndexedIndirectArgs {
    return DrawIndexedIndirectArgs(mesh.index_count, 1u, mesh.first_index, mesh.first_vertex, instance_index);
}

fn emit_counted(list: u32, draw: DrawIndexedIndirectArgs) {
    let slot = atomicAdd(&draw_counts[list], 1u);
    if slot < params.list_stride {
        indirect_draws[list * params.list_stride + slot] = draw;
    }
}

fn write_slot(list: u32, id: u32, draw: DrawIndexedIndirectArgs) {
    indirect_draws[list * params.list_stride + id] = draw;
}

fn project_axis_ndc(coord: f32, depth: f32, radius: f32, proj: f32) -> vec2f {
    let dist_sq = coord * coord + depth * depth;
    let t = sqrt(max(dist_sq - radius * radius, 0.0));
    let left_x = t * coord - radius * depth;
    let left_z = t * depth + radius * coord;
    let right_x = t * coord + radius * depth;
    let right_z = t * depth - radius * coord;
    let min_ndc = select(-1.0, proj * (left_x / left_z), left_z > 0.0);
    let max_ndc = select(1.0, proj * (right_x / right_z), right_z > 0.0);
    return vec2f(min_ndc, max_ndc);
}

fn hiz_visible(center: vec3f, radius: f32) -> bool {
    if (params.flags & CULL_HIZ_ENABLED) == 0u || params.hiz_mips == 0u {
        return true;
    }
    let view_center = (params.view * vec4f(center, 1.0)).xyz;
    let depth = -view_center.z;
    if depth - radius <= params.near {
        return true;
    }
    let sphere_max_z = params.near / (depth - radius);
    let ndc_x = project_axis_ndc(view_center.x, depth, radius, params.proj_00);
    let ndc_y = project_axis_ndc(view_center.y, depth, radius, params.proj_11);
    let min_u = saturate(ndc_x.x * 0.5 + 0.5);
    let max_u = saturate(ndc_x.y * 0.5 + 0.5);
    let min_v = saturate(-ndc_y.y * 0.5 + 0.5);
    let max_v = saturate(-ndc_y.x * 0.5 + 0.5);
    let width_px = (max_u - min_u) * f32(params.hiz_width);
    let height_px = (max_v - min_v) * f32(params.hiz_height);
    let max_extent = max(width_px, height_px);
    var mip = 0u;
    if max_extent > 1.0 {
        mip = min(u32(ceil(log2(max_extent))), params.hiz_mips - 1u);
    }
    var mip_size = vec2i(textureDimensions(hiz, i32(mip)));
    var min_texel = clamp(vec2i(floor(vec2f(min_u, min_v) * vec2f(mip_size))), vec2i(0), mip_size - vec2i(1));
    var max_texel = clamp(vec2i(floor(vec2f(max_u, max_v) * vec2f(mip_size))), vec2i(0), mip_size - vec2i(1));
    if (max_texel.x - min_texel.x > 1 || max_texel.y - min_texel.y > 1) && mip + 1u < params.hiz_mips {
        mip = mip + 1u;
        mip_size = vec2i(textureDimensions(hiz, i32(mip)));
        min_texel = clamp(vec2i(floor(vec2f(min_u, min_v) * vec2f(mip_size))), vec2i(0), mip_size - vec2i(1));
        max_texel = clamp(vec2i(floor(vec2f(max_u, max_v) * vec2f(mip_size))), vec2i(0), mip_size - vec2i(1));
    }
    let mip_level = i32(mip);
    let d00 = textureLoad(hiz, vec2i(min_texel.x, min_texel.y), mip_level).r;
    let d10 = textureLoad(hiz, vec2i(max_texel.x, min_texel.y), mip_level).r;
    let d01 = textureLoad(hiz, vec2i(min_texel.x, max_texel.y), mip_level).r;
    let d11 = textureLoad(hiz, vec2i(max_texel.x, max_texel.y), mip_level).r;
    let hiz_min = min(min(d00, d10), min(d01, d11));
    return sphere_max_z >= hiz_min;
}

@compute @workgroup_size(64, 1, 1)
fn cs_cull_phase1(@builtin(global_invocation_id) gid: vec3u) {
    let id = gid.x;
    if id >= params.object_count {
        return;
    }
    let obj = objects[id];
    let mesh = meshes[obj.mesh_index];
    let multi_draw = (params.flags & CULL_MULTI_DRAW_COUNT) != 0u;
    let mirrored = (obj.flags & FLAG_MIRRORED) != 0u;
    let is_ground = (obj.flags & FLAG_GROUND) != 0u;
    let show_ground = (params.flags & CULL_SHOW_GROUND) != 0u;
    let resident = (obj.flags & FLAG_RESIDENT) != 0u && mesh.resident != 0u;
    let visible = resident
        && (show_ground || !is_ground)
        && was_visible(id)
        && in_frustum(obj.world_bounds.xyz, obj.world_bounds.w);

    if multi_draw {
        if visible {
            let draw = make_draw(mesh, obj.instance_index);
            let p1_list = select(LIST_P1_NORMAL, LIST_P1_MIRRORED, mirrored);
            let opaque_list = select(LIST_OPAQUE_NORMAL, LIST_OPAQUE_MIRRORED, mirrored);
            emit_counted(p1_list, draw);
            emit_counted(opaque_list, draw);
        }
    } else {
        let zero = empty_draw();
        var normal_draw = zero;
        var mirrored_draw = zero;
        if visible {
            let draw = make_draw(mesh, obj.instance_index);
            if mirrored {
                mirrored_draw = draw;
            } else {
                normal_draw = draw;
            }
        }
        write_slot(LIST_P1_NORMAL, id, normal_draw);
        write_slot(LIST_P1_MIRRORED, id, mirrored_draw);
        write_slot(LIST_OPAQUE_NORMAL, id, normal_draw);
        write_slot(LIST_OPAQUE_MIRRORED, id, mirrored_draw);
    }
}

@compute @workgroup_size(64, 1, 1)
fn cs_cull_phase2(@builtin(global_invocation_id) gid: vec3u) {
    let id = gid.x;
    if id >= params.object_count {
        return;
    }
    let obj = objects[id];
    let mesh = meshes[obj.mesh_index];
    let multi_draw = (params.flags & CULL_MULTI_DRAW_COUNT) != 0u;
    let mirrored = (obj.flags & FLAG_MIRRORED) != 0u;
    let is_ground = (obj.flags & FLAG_GROUND) != 0u;
    let show_ground = (params.flags & CULL_SHOW_GROUND) != 0u;
    let resident = (obj.flags & FLAG_RESIDENT) != 0u && mesh.resident != 0u;
    let candidate = resident
        && (show_ground || !is_ground)
        && in_frustum(obj.world_bounds.xyz, obj.world_bounds.w);
    let visible = candidate && hiz_visible(obj.world_bounds.xyz, obj.world_bounds.w);
    if visible {
        mark_visible(id);
    }
    let emit_phase2 = visible && !was_visible(id);

    if multi_draw {
        if emit_phase2 {
            let draw = make_draw(mesh, obj.instance_index);
            let p2_list = select(LIST_P2_NORMAL, LIST_P2_MIRRORED, mirrored);
            let opaque_list = select(LIST_OPAQUE_NORMAL, LIST_OPAQUE_MIRRORED, mirrored);
            emit_counted(p2_list, draw);
            emit_counted(opaque_list, draw);
        }
    } else {
        let zero = empty_draw();
        var normal_draw = zero;
        var mirrored_draw = zero;
        if emit_phase2 {
            let draw = make_draw(mesh, obj.instance_index);
            if mirrored {
                mirrored_draw = draw;
            } else {
                normal_draw = draw;
            }
            let opaque_list = select(LIST_OPAQUE_NORMAL, LIST_OPAQUE_MIRRORED, mirrored);
            write_slot(opaque_list, id, draw);
        }
        write_slot(LIST_P2_NORMAL, id, normal_draw);
        write_slot(LIST_P2_MIRRORED, id, mirrored_draw);
    }
}
