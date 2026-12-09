import gtao;

static const float depthClampMax = 65504.0;
static const float depthRangeScaleFactor = 0.75;

[[vk::binding(1, 0)]] DepthTexture2D sourceDepth;
[[vk::binding(2, 0)]] SamplerState pointSampler;
[[vk::binding(3, 0)]] [format("r32f")] WTexture2D<float> outDepth0;
[[vk::binding(4, 0)]] [format("r32f")] WTexture2D<float> outDepth1;
[[vk::binding(5, 0)]] [format("r32f")] WTexture2D<float> outDepth2;
[[vk::binding(6, 0)]] [format("r32f")] WTexture2D<float> outDepth3;
[[vk::binding(7, 0)]] Texture2D<float4> sourceMip3;
[[vk::binding(8, 0)]] [format("r32f")] WTexture2D<float> outDepth4;

groupshared float scratchDepths[8][8];

float screenToViewDepth(float screenDepth)
{
    let denominator = params.depthUnpackConsts.y - screenDepth;
    if (abs(denominator) < 1e-7)
    {
        return depthClampMax;
    }
    return params.depthUnpackConsts.x / denominator;
}

float clampDepth(float depth)
{
    return clamp(depth, 0.0, depthClampMax);
}

float depthMipFilter(float depth0, float depth1, float depth2, float depth3)
{
    let maxDepth = max(max(depth0, depth1), max(depth2, depth3));

    let radius = depthRangeScaleFactor * params.radius;
    let falloffRange = params.falloffRange * radius;
    let falloffFrom = radius * (1.0 - params.falloffRange);
    let falloffMul = -1.0 / falloffRange;
    let falloffAdd = falloffFrom / falloffRange + 1.0;

    let weight0 = saturate((maxDepth - depth0) * falloffMul + falloffAdd);
    let weight1 = saturate((maxDepth - depth1) * falloffMul + falloffAdd);
    let weight2 = saturate((maxDepth - depth2) * falloffMul + falloffAdd);
    let weight3 = saturate((maxDepth - depth3) * falloffMul + falloffAdd);

    let weightSum = weight0 + weight1 + weight2 + weight3;
    return (weight0 * depth0 + weight1 * depth1 + weight2 * depth2 + weight3 * depth3) / weightSum;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void prefilter0To3Main(uint3 dispatchId : SV_DispatchThreadID, uint3 groupId : SV_GroupThreadID)
{
    let baseCoord = dispatchId.xy;
    let pixelCoord = baseCoord * 2u;

    let depths4 = sourceDepth.Gather(pointSampler, float2(pixelCoord) * params.viewportPixelSize, int2(1, 1));
    let depth0 = clampDepth(screenToViewDepth(depths4.w));
    let depth1 = clampDepth(screenToViewDepth(depths4.z));
    let depth2 = clampDepth(screenToViewDepth(depths4.x));
    let depth3 = clampDepth(screenToViewDepth(depths4.y));

    let mip0Size = params.viewportSize;
    if (pixelCoord.x < mip0Size.x && pixelCoord.y < mip0Size.y)
    {
        outDepth0.Store(pixelCoord, depth0);
    }
    if (pixelCoord.x + 1u < mip0Size.x && pixelCoord.y < mip0Size.y)
    {
        outDepth0.Store(pixelCoord + uint2(1u, 0u), depth1);
    }
    if (pixelCoord.x < mip0Size.x && pixelCoord.y + 1u < mip0Size.y)
    {
        outDepth0.Store(pixelCoord + uint2(0u, 1u), depth2);
    }
    if (pixelCoord.x + 1u < mip0Size.x && pixelCoord.y + 1u < mip0Size.y)
    {
        outDepth0.Store(pixelCoord + uint2(1u, 1u), depth3);
    }

    let depthMip1 = depthMipFilter(depth0, depth1, depth2, depth3);
    let mip1Size = max(mip0Size >> 1u, 1u);
    if (params.maxMip >= 1u && baseCoord.x < mip1Size.x && baseCoord.y < mip1Size.y)
    {
        outDepth1.Store(baseCoord, depthMip1);
    }
    scratchDepths[groupId.x][groupId.y] = depthMip1;

    GroupMemoryBarrierWithGroupSync();

    if (all((groupId.xy & 1u) == 0u))
    {
        let topLeft = scratchDepths[groupId.x + 0u][groupId.y + 0u];
        let topRight = scratchDepths[groupId.x + 1u][groupId.y + 0u];
        let bottomLeft = scratchDepths[groupId.x + 0u][groupId.y + 1u];
        let bottomRight = scratchDepths[groupId.x + 1u][groupId.y + 1u];

        let depthMip2 = depthMipFilter(topLeft, topRight, bottomLeft, bottomRight);
        let mip2Coord = baseCoord >> 1u;
        let mip2Size = max(mip0Size >> 2u, 1u);
        if (params.maxMip >= 2u && mip2Coord.x < mip2Size.x && mip2Coord.y < mip2Size.y)
        {
            outDepth2.Store(mip2Coord, depthMip2);
        }
        scratchDepths[groupId.x][groupId.y] = depthMip2;
    }

    GroupMemoryBarrierWithGroupSync();

    if (all((groupId.xy & 3u) == 0u))
    {
        let topLeft = scratchDepths[groupId.x + 0u][groupId.y + 0u];
        let topRight = scratchDepths[groupId.x + 2u][groupId.y + 0u];
        let bottomLeft = scratchDepths[groupId.x + 0u][groupId.y + 2u];
        let bottomRight = scratchDepths[groupId.x + 2u][groupId.y + 2u];

        let depthMip3 = depthMipFilter(topLeft, topRight, bottomLeft, bottomRight);
        let mip3Coord = baseCoord >> 2u;
        let mip3Size = max(mip0Size >> 3u, 1u);
        if (params.maxMip >= 3u && mip3Coord.x < mip3Size.x && mip3Coord.y < mip3Size.y)
        {
            outDepth3.Store(mip3Coord, depthMip3);
        }
    }
}

[shader("compute")]
[numthreads(8, 8, 1)]
void prefilterMip4Main(uint3 id : SV_DispatchThreadID)
{
    let mip4Size = max(params.viewportSize >> 4u, 1u);
    if (id.x >= mip4Size.x || id.y >= mip4Size.y)
    {
        return;
    }
    let mip3Size = max(params.viewportSize >> 3u, 1u);
    let maxCoord = int2(mip3Size) - 1;
    let base = int2(id.xy) * 2;

    let d00 = sourceMip3.Load(int3(min(base + int2(0, 0), maxCoord), 0)).r;
    let d10 = sourceMip3.Load(int3(min(base + int2(1, 0), maxCoord), 0)).r;
    let d01 = sourceMip3.Load(int3(min(base + int2(0, 1), maxCoord), 0)).r;
    let d11 = sourceMip3.Load(int3(min(base + int2(1, 1), maxCoord), 0)).r;

    outDepth4.Store(id.xy, depthMipFilter(d00, d10, d01, d11));
}
