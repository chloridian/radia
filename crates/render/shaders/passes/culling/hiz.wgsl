@group(0) @binding(0) var src_depth: texture_depth_2d;
@group(0) @binding(1) var dst_hiz: texture_storage_2d<r32float, write>;
@group(0) @binding(2) var src_hiz: texture_2d<f32>;

@compute @workgroup_size(8, 8, 1)
fn cs_copy_depth(@builtin(global_invocation_id) id: vec3u) {
    let dst_size = textureDimensions(dst_hiz);
    if id.x >= dst_size.x || id.y >= dst_size.y {
        return;
    }
    let depth = textureLoad(src_depth, vec2i(id.xy), 0);
    textureStore(dst_hiz, vec2i(id.xy), vec4f(depth, 0.0, 0.0, 0.0));
}

@compute @workgroup_size(8, 8, 1)
fn cs_downsample(@builtin(global_invocation_id) id: vec3u) {
    let dst_size = textureDimensions(dst_hiz);
    if id.x >= dst_size.x || id.y >= dst_size.y {
        return;
    }
    let src_size = textureDimensions(src_hiz);
    let max_coord = vec2i(src_size) - vec2i(1, 1);
    let base = vec2i(id.xy) * 2;
    let d00 = textureLoad(src_hiz, min(base + vec2i(0, 0), max_coord), 0).r;
    let d10 = textureLoad(src_hiz, min(base + vec2i(1, 0), max_coord), 0).r;
    let d01 = textureLoad(src_hiz, min(base + vec2i(0, 1), max_coord), 0).r;
    let d11 = textureLoad(src_hiz, min(base + vec2i(1, 1), max_coord), 0).r;
    var depth = min(min(d00, d10), min(d01, d11));
    let extra_x = src_size.x > 1u && (src_size.x & 1u) != 0u && id.x == dst_size.x - 1u;
    let extra_y = src_size.y > 1u && (src_size.y & 1u) != 0u && id.y == dst_size.y - 1u;
    if extra_x {
        let d20 = textureLoad(src_hiz, min(base + vec2i(2, 0), max_coord), 0).r;
        let d21 = textureLoad(src_hiz, min(base + vec2i(2, 1), max_coord), 0).r;
        depth = min(depth, min(d20, d21));
    }
    if extra_y {
        let d02 = textureLoad(src_hiz, min(base + vec2i(0, 2), max_coord), 0).r;
        let d12 = textureLoad(src_hiz, min(base + vec2i(1, 2), max_coord), 0).r;
        depth = min(depth, min(d02, d12));
    }
    if extra_x && extra_y {
        let d22 = textureLoad(src_hiz, min(base + vec2i(2, 2), max_coord), 0).r;
        depth = min(depth, d22);
    }
    textureStore(dst_hiz, vec2i(id.xy), vec4f(depth, 0.0, 0.0, 0.0));
}
