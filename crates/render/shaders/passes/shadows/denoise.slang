import common;

struct ShadowDenoiseParams
{
    uint width;
    uint height;
    float near;
}

[[vk::binding(0, 0)]] ConstantBuffer<ShadowDenoiseParams> params;
[[vk::binding(1, 0)]] Texture2D<float> inputShadow;
[[vk::binding(2, 0)]] DepthTexture2D depthTexture;
[[vk::binding(3, 0)]] Texture2D<float4> depthNormals;
[[vk::binding(4, 0)]] [format("r32f")] WTexture2D<float> destinationShadow;

groupshared Atomic<uint> tileFlags;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex)
{
    let inBounds = id.x < params.width && id.y < params.height;
    if (groupIndex == 0u)
    {
        tileFlags.store(0u);
    }
    GroupMemoryBarrierWithGroupSync();

    let coord = int2(id.xy);
    var center = 1.0;
    if (inBounds)
    {
        center = inputShadow.Load(int3(coord, 0));
        let flags = (center > 0.002 ? 1u : 0u) | (center < 0.998 ? 2u : 0u);
        if (flags != 0u)
        {
            tileFlags.or(flags);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (!inBounds)
    {
        return;
    }

    if (tileFlags.load() != 3u)
    {
        destinationShadow.Store(id.xy, center);
        return;
    }

    let centerZ = depthTexture.Load(int3(coord, 0));
    if (centerZ <= 0.0)
    {
        destinationShadow.Store(id.xy, center);
        return;
    }

    let centerLinearZ = params.near / centerZ;
    let depthDenom = max(0.02 * centerLinearZ, 1e-4);
    let centerN = safeNormalize(depthNormals.Load(int3(coord, 0)).rgb * 2.0 - 1.0, float3(0.0, 1.0, 0.0));
    let maxCoord = int2(int(params.width) - 1, int(params.height) - 1);

    var sum = 0.0;
    var weightSum = 0.0;
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(coord + int2(dx, dy), 0, maxCoord);
            let z = depthTexture.Load(int3(sampleCoord, 0));
            if (z <= 0.0)
            {
                continue;
            }
            let spatialWeight = (dx == 0 && dy == 0) ? 1.0 : ((dx == 0 || dy == 0) ? 0.5 : 0.25);
            let linearZ = params.near / z;
            let depthWeight = exp(-abs(linearZ - centerLinearZ) / depthDenom);
            let n = safeNormalize(depthNormals.Load(int3(sampleCoord, 0)).rgb * 2.0 - 1.0, centerN);
            let normalWeight = pow(saturate(dot(n, centerN)), 16.0);
            let weight = spatialWeight * depthWeight * normalWeight;
            sum += inputShadow.Load(int3(sampleCoord, 0)) * weight;
            weightSum += weight;
        }
    }

    let result = weightSum > 1e-5 ? (sum / weightSum) : center;
    destinationShadow.Store(id.xy, saturate(result));
}
