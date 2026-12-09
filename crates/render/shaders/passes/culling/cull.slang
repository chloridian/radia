import common;
import culling;

struct CullParams
{
    float4 planes[6];
    float4x4 viewProjection;
    float4x4 view;
    float proj00;
    float proj11;
    float near;
    uint hizWidth;
    uint hizHeight;
    uint hizMips;
    uint objectCount;
    uint listStride;
    uint flags;
}

static const uint cullHizEnabled = 1u << 3u;

static const uint listPhase1Normal = 0u;
static const uint listPhase1Mirrored = 1u;
static const uint listPhase2Normal = 2u;
static const uint listPhase2Mirrored = 3u;
static const uint listOpaqueNormal = 4u;
static const uint listOpaqueMirrored = 5u;

[[vk::binding(0, 0)]] ConstantBuffer<CullParams> params;
[[vk::binding(1, 0)]] StructuredBuffer<CullObject> objects;
[[vk::binding(2, 0)]] StructuredBuffer<MeshSpan> meshes;
[[vk::binding(3, 0)]] StructuredBuffer<uint> previousVisible;
[[vk::binding(4, 0)]] RWStructuredBuffer<Atomic<uint>> nextVisible;
[[vk::binding(5, 0)]] RWStructuredBuffer<DrawIndexedIndirectArgs> indirectDraws;
[[vk::binding(6, 0)]] RWStructuredBuffer<Atomic<uint>> drawCounts;
[[vk::binding(0, 1)]] Texture2D<float4> hiz;

bool wasVisible(uint id)
{
    let word = previousVisible[id >> 5u];
    return (word & (1u << (id & 31u))) != 0u;
}

void markVisible(uint id)
{
    nextVisible[id >> 5u].or(1u << (id & 31u));
}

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

float2 projectAxisNdc(float coord, float depth, float radius, float proj)
{
    let distanceSquared = coord * coord + depth * depth;
    let t = sqrt(max(distanceSquared - radius * radius, 0.0));
    let leftX = t * coord - radius * depth;
    let leftZ = t * depth + radius * coord;
    let rightX = t * coord + radius * depth;
    let rightZ = t * depth - radius * coord;
    let minNdc = leftZ > 0.0 ? proj * (leftX / leftZ) : -1.0;
    let maxNdc = rightZ > 0.0 ? proj * (rightX / rightZ) : 1.0;
    return float2(minNdc, maxNdc);
}

uint2 hizTexel(uint2 pixel, uint mip)
{
    uint width;
    uint height;
    uint levels;
    hiz.GetDimensions(mip, width, height, levels);
    return min(pixel >> mip, uint2(width, height) - 1u);
}

bool hizVisible(float3 center, float radius)
{
    if ((params.flags & cullHizEnabled) == 0u || params.hizMips == 0u)
    {
        return true;
    }
    let viewCenter = mul(params.view, float4(center, 1.0)).xyz;
    let depth = -viewCenter.z;
    if (depth - radius <= params.near)
    {
        return true;
    }
    let sphereMaxZ = params.near / (depth - radius);
    let ndcX = projectAxisNdc(viewCenter.x, depth, radius, params.proj00);
    let ndcY = projectAxisNdc(viewCenter.y, depth, radius, params.proj11);
    let minU = saturate(ndcX.x * 0.5 + 0.5);
    let maxU = saturate(ndcX.y * 0.5 + 0.5);
    let minV = saturate(-ndcY.y * 0.5 + 0.5);
    let maxV = saturate(-ndcY.x * 0.5 + 0.5);
    let hizSize = uint2(params.hizWidth, params.hizHeight);
    let minPixel = min(uint2(float2(minU, minV) * float2(hizSize)), hizSize - 1u);
    let maxPixel = min(uint2(float2(maxU, maxV) * float2(hizSize)), hizSize - 1u);
    let extent = maxPixel - minPixel;
    var mip = min(firstbithigh(max(max(extent.x, extent.y), 1u)), params.hizMips - 1u);
    var minTexel = hizTexel(minPixel, mip);
    var maxTexel = hizTexel(maxPixel, mip);
    if (any(maxTexel - minTexel > 1u) && mip + 1u < params.hizMips)
    {
        mip += 1u;
        minTexel = hizTexel(minPixel, mip);
        maxTexel = hizTexel(maxPixel, mip);
    }
    let d00 = hiz.Load(int3(minTexel, mip)).r;
    let d10 = hiz.Load(int3(uint2(maxTexel.x, minTexel.y), mip)).r;
    let d01 = hiz.Load(int3(uint2(minTexel.x, maxTexel.y), mip)).r;
    let d11 = hiz.Load(int3(maxTexel, mip)).r;
    let hizMin = min(min(d00, d10), min(d01, d11));
    return sphereMaxZ >= hizMin;
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cullPhase1Main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.objectCount)
    {
        return;
    }
    let object = objects[id.x];
    let mesh = meshes[object.meshIndex];
    let multiDraw = (params.flags & cullMultiDrawCount) != 0u;
    let mirrored = (object.flags & flagMirrored) != 0u;
    let resident = (object.flags & flagResident) != 0u && mesh.resident != 0u;
    let visible = resident
        && wasVisible(id.x)
        && inFrustum(params.planes, object.worldBounds.xyz, object.worldBounds.w);

    if (multiDraw)
    {
        if (visible)
        {
            let draw = DrawIndexedIndirectArgs.of(mesh, object.instanceIndex);
            emitCounted(mirrored ? listPhase1Mirrored : listPhase1Normal, draw);
            emitCounted(mirrored ? listOpaqueMirrored : listOpaqueNormal, draw);
        }
    }
    else
    {
        var normalDraw = DrawIndexedIndirectArgs.empty();
        var mirroredDraw = DrawIndexedIndirectArgs.empty();
        if (visible)
        {
            let draw = DrawIndexedIndirectArgs.of(mesh, object.instanceIndex);
            if (mirrored)
            {
                mirroredDraw = draw;
            }
            else
            {
                normalDraw = draw;
            }
        }
        writeSlot(listPhase1Normal, id.x, normalDraw);
        writeSlot(listPhase1Mirrored, id.x, mirroredDraw);
        writeSlot(listOpaqueNormal, id.x, normalDraw);
        writeSlot(listOpaqueMirrored, id.x, mirroredDraw);
    }
}

[shader("compute")]
[numthreads(64, 1, 1)]
void cullPhase2Main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.objectCount)
    {
        return;
    }
    let object = objects[id.x];
    let mesh = meshes[object.meshIndex];
    let multiDraw = (params.flags & cullMultiDrawCount) != 0u;
    let mirrored = (object.flags & flagMirrored) != 0u;
    let resident = (object.flags & flagResident) != 0u && mesh.resident != 0u;
    let candidate = resident
        && inFrustum(params.planes, object.worldBounds.xyz, object.worldBounds.w);
    let visible = candidate && hizVisible(object.worldBounds.xyz, object.worldBounds.w);
    if (visible)
    {
        markVisible(id.x);
    }
    let emitPhase2 = visible && !wasVisible(id.x);

    if (multiDraw)
    {
        if (emitPhase2)
        {
            let draw = DrawIndexedIndirectArgs.of(mesh, object.instanceIndex);
            emitCounted(mirrored ? listPhase2Mirrored : listPhase2Normal, draw);
            emitCounted(mirrored ? listOpaqueMirrored : listOpaqueNormal, draw);
        }
    }
    else
    {
        var normalDraw = DrawIndexedIndirectArgs.empty();
        var mirroredDraw = DrawIndexedIndirectArgs.empty();
        if (emitPhase2)
        {
            let draw = DrawIndexedIndirectArgs.of(mesh, object.instanceIndex);
            if (mirrored)
            {
                mirroredDraw = draw;
            }
            else
            {
                normalDraw = draw;
            }
            writeSlot(mirrored ? listOpaqueMirrored : listOpaqueNormal, id.x, draw);
        }
        writeSlot(listPhase2Normal, id.x, normalDraw);
        writeSlot(listPhase2Mirrored, id.x, mirroredDraw);
    }
}
