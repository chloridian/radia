import culling;

struct ShadowCullParams
{
    float4 planes[4][6];
    float4 texelSizes;
    uint objectCount;
    uint listStride;
    uint flags;
    uint cascadeModes;
}

[[vk::binding(0, 0)]] ConstantBuffer<ShadowCullParams> params;
[[vk::binding(1, 0)]] StructuredBuffer<CullObject> objects;
[[vk::binding(2, 0)]] StructuredBuffer<MeshSpan> meshes;
[[vk::binding(3, 0)]] RWStructuredBuffer<DrawIndexedIndirectArgs> indirectDraws;
[[vk::binding(4, 0)]] RWStructuredBuffer<Atomic<uint>> drawCounts;

void emitCounted(uint list, DrawIndexedIndirectArgs draw)
{
    let slot = drawCounts[list].add(1u);
    if (slot < params.listStride)
    {
        indirectDraws[list * params.listStride + slot] = draw;
    }
}

void writeSlot(uint list, uint id, DrawIndexedIndirectArgs draw)
{
    indirectDraws[list * params.listStride + id] = draw;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.objectCount)
    {
        return;
    }
    let object = objects[id.x];
    let mesh = meshes[object.meshIndex];
    let multiDraw = (params.flags & cullMultiDrawCount) != 0u;
    let mirrored = (object.flags & flagMirrored) != 0u;
    let isDynamic = (object.flags & flagDynamic) != 0u;
    let resident = (object.flags & flagResident) != 0u && mesh.resident != 0u;
    let draw = DrawIndexedIndirectArgs.of(mesh, object.instanceIndex);
    let empty = DrawIndexedIndirectArgs.empty();

    for (uint cascade = 0u; cascade < 4u; cascade++)
    {
        let mode = (params.cascadeModes >> (cascade * 2u)) & 3u;
        if (mode == 0u)
        {
            continue;
        }
        let mobilityOk = mode == 1u || (mode == 2u && !isDynamic) || (mode == 3u && isDynamic);
        let visible = resident
            && mobilityOk
            && object.worldBounds.w >= params.texelSizes[cascade] * 1.5
            && inFrustum(params.planes[cascade], object.worldBounds.xyz, object.worldBounds.w);
        let normalList = cascade * 2u;
        let mirroredList = normalList + 1u;
        if (multiDraw)
        {
            if (visible)
            {
                emitCounted(mirrored ? mirroredList : normalList, draw);
            }
        }
        else
        {
            var normalDraw = empty;
            var mirroredDraw = empty;
            if (visible)
            {
                if (mirrored)
                {
                    mirroredDraw = draw;
                }
                else
                {
                    normalDraw = draw;
                }
            }
            writeSlot(normalList, id.x, normalDraw);
            writeSlot(mirroredList, id.x, mirroredDraw);
        }
    }
}
