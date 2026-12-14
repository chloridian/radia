import common;
import ao;

[[vk::binding(0, 0)]] ConstantBuffer<AoUniforms> params;
[[vk::binding(1, 0)]] DepthTexture2D depthTexture;
[[vk::binding(2, 0)]] Texture2D<float4> depthNormals;
[[vk::binding(3, 0)]] [format("r32ui")] WTexture2D<uint> dstMip;

[[vk::binding(4, 0)]] Texture2D<uint> srcMip;
[[vk::binding(5, 0)]] [format("r32ui")] WTexture2D<uint> dstDownsampleMip;

[shader("compute")]
[numthreads(8, 8, 1)]
void packMip0Main(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.targetSize.x || id.y >= params.targetSize.y)
    {
        return;
    }

    let maxFull = int2(params.fullSize) - 1;
    let fullCoord = params.halfRes != 0u
        ? clamp(int2(id.xy) * 2, 0, maxFull)
        : int2(id.xy);
    let z = depthTexture.Load(int3(fullCoord, 0));
    if (z <= 0.0)
    {
        dstMip.Store(id.xy, packDepthNormal(aoSkyDepth, float3(0.0, 0.0, -1.0)));
        return;
    }

    let linearZ = min(params.near / z, aoSkyDepth);
    let worldNormal = safeNormalize(
        depthNormals.Load(int3(fullCoord, 0)).xyz * 2.0 - 1.0,
        float3(0.0, 1.0, 0.0));
    let viewNormal = safeNormalize(worldToView(params, worldNormal), float3(0.0, 0.0, -1.0));
    dstMip.Store(id.xy, packDepthNormal(linearZ, viewNormal));
}

[shader("compute")]
[numthreads(8, 8, 1)]
void downsampleMain(uint3 id : SV_DispatchThreadID)
{
    uint dstWidth;
    uint dstHeight;
    dstDownsampleMip.GetDimensions(dstWidth, dstHeight);
    if (id.x >= dstWidth || id.y >= dstHeight)
    {
        return;
    }

    uint srcWidth;
    uint srcHeight;
    srcMip.GetDimensions(srcWidth, srcHeight);
    let maxSrc = int2(int(srcWidth) - 1, int(srcHeight) - 1);
    let base = int2(id.xy) * 2;

    uint packed[4];
    float depths[4];
    packed[0] = srcMip.Load(int3(clamp(base + int2(0, 0), 0, maxSrc), 0));
    packed[1] = srcMip.Load(int3(clamp(base + int2(1, 0), 0, maxSrc), 0));
    packed[2] = srcMip.Load(int3(clamp(base + int2(0, 1), 0, maxSrc), 0));
    packed[3] = srcMip.Load(int3(clamp(base + int2(1, 1), 0, maxSrc), 0));

    uint validCount = 0u;
    for (uint i = 0u; i < 4u; i++)
    {
        let d = unpackLinearDepth(packed[i]);
        depths[i] = d;
        if (d < aoSkyThreshold)
        {
            validCount++;
        }
    }

    if (validCount == 0u)
    {
        dstDownsampleMip.Store(id.xy, packed[0]);
        return;
    }

    for (uint i = 0u; i < 3u; i++)
    {
        for (uint j = i + 1u; j < 4u; j++)
        {
            if (depths[j] < depths[i])
            {
                let tmpD = depths[i];
                depths[i] = depths[j];
                depths[j] = tmpD;
                let tmpP = packed[i];
                packed[i] = packed[j];
                packed[j] = tmpP;
            }
        }
    }

    let pickIndex = validCount >= 3u ? 1u : 0u;
    dstDownsampleMip.Store(id.xy, packed[pickIndex]);
}
