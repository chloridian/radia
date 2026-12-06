struct ShadowCullParams {
    planes: array<array<vec4f, 6>, 4>,
    texel_sizes: vec4f,
    object_count: u32,
    list_stride: u32,
    flags: u32,
    cascade_modes: u32,
}

@group(0) @binding(0) var<uniform> params: ShadowCullParams;
@group(0) @binding(1) var<storage, read> objects: array<CullObject>;
@group(0) @binding(2) var<storage, read> meshes: array<MeshSpan>;
@group(0) @binding(3) var<storage, read_write> indirect_draws: array<DrawIndexedIndirectArgs>;
@group(0) @binding(4) var<storage, read_write> draw_counts: array<atomic<u32>, 8>;

fn emit_shadow_counted(list: u32, draw: DrawIndexedIndirectArgs) {
    let slot = atomicAdd(&draw_counts[list], 1u);
    if slot < params.list_stride {
        indirect_draws[list * params.list_stride + slot] = draw;
    }
}

fn write_shadow_slot(list: u32, id: u32, draw: DrawIndexedIndirectArgs) {
    indirect_draws[list * params.list_stride + id] = draw;
}

@compute @workgroup_size(64, 1, 1)
fn cs_cull_shadows(@builtin(global_invocation_id) gid: vec3u) {
    let id = gid.x;
    if id >= params.object_count {
        return;
    }
    let obj = objects[id];
    let mesh = meshes[obj.mesh_index];
    let multi_draw = (params.flags & CULL_MULTI_DRAW_COUNT) != 0u;
    let mirrored = (obj.flags & FLAG_MIRRORED) != 0u;
    let is_ground = (obj.flags & FLAG_GROUND) != 0u;
    let is_dynamic = (obj.flags & FLAG_DYNAMIC) != 0u;
    let show_ground = (params.flags & CULL_SHOW_GROUND) != 0u;
    let resident = (obj.flags & FLAG_RESIDENT) != 0u && mesh.resident != 0u;
    let eligible = resident && (show_ground || !is_ground);
    let draw = make_draw(mesh, obj.instance_index);
    let zero = empty_draw();

    for (var cascade = 0u; cascade < 4u; cascade = cascade + 1u) {
        let mode = (params.cascade_modes >> (cascade * 2u)) & 3u;
        if mode == 0u {
            continue;
        }
        let mobility_ok = mode == 1u || (mode == 2u && !is_dynamic) || (mode == 3u && is_dynamic);
        let visible = eligible
            && mobility_ok
            && obj.world_bounds.w >= params.texel_sizes[cascade] * 1.5
            && in_frustum(params.planes[cascade], obj.world_bounds.xyz, obj.world_bounds.w);
        let normal_list = cascade * 2u;
        let mirrored_list = normal_list + 1u;
        if multi_draw {
            if visible {
                let list = select(normal_list, mirrored_list, mirrored);
                emit_shadow_counted(list, draw);
            }
        } else {
            var normal_draw = zero;
            var mirrored_draw = zero;
            if visible {
                if mirrored {
                    mirrored_draw = draw;
                } else {
                    normal_draw = draw;
                }
            }
            write_shadow_slot(normal_list, id, normal_draw);
            write_shadow_slot(mirrored_list, id, mirrored_draw);
        }
    }
}
