import common;

[[vk::binding(0, 0)]] Texture2DArray<float4> srcMip;
[[vk::binding(1, 0)]] [format("rgba16f")] WTexture2DArray<float4> dstMip;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    let dstSize = storageArrayDimensions(dstMip);
    if (id.x >= dstSize.x || id.y >= dstSize.y || id.z >= 6u)
    {
        return;
    }

    uint srcWidth;
    uint srcHeight;
    uint srcLayers;
    srcMip.GetDimensions(srcWidth, srcHeight, srcLayers);
    let maxCoord = int2(int(srcWidth) - 1, int(srcHeight) - 1);
    let base = int2(id.xy) * 2;
    let layer = int(id.z);

    let c00 = min(base, maxCoord);
    let c10 = min(base + int2(1, 0), maxCoord);
    let c01 = min(base + int2(0, 1), maxCoord);
    let c11 = min(base + int2(1, 1), maxCoord);

    let s00 = srcMip.Load(int4(c00, layer, 0));
    let s10 = srcMip.Load(int4(c10, layer, 0));
    let s01 = srcMip.Load(int4(c01, layer, 0));
    let s11 = srcMip.Load(int4(c11, layer, 0));

    dstMip.Store(id, (s00 + s10 + s01 + s11) * 0.25);
}
