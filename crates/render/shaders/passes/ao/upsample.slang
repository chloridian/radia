import common;
import ao;

static const float disocclusionMotionScale = 0.5;

[[vk::binding(0, 0)]] ConstantBuffer<AoUpsampleParams> params;
[[vk::binding(1, 0)]] DepthTexture2D depthTexture;
[[vk::binding(2, 0)]] Texture2D<float4> depthNormals;
[[vk::binding(3, 0)]] Texture2D<float2> velocityTexture;
[[vk::binding(4, 0)]] Texture2D<float> prevLinearDepth;
[[vk::binding(5, 0)]] Texture2D<float4> traceTexture;
[[vk::binding(6, 0)]] Texture2D<float4> prevAoHistory;
[[vk::binding(7, 0)]] SamplerState linearSampler;
[[vk::binding(8, 0)]] [format("rgba8")] WTexture2D<float4> currAoHistory;
[[vk::binding(9, 0)]] [format("r16f")] WTexture2D<float> currLinearDepth;

float bilateralWeight(float tapDepth, float3 tapNormal, float centerDepth, float3 centerNormal, float depthDenom)
{
    let d = abs(tapDepth - centerDepth) / depthDenom;
    let depthW = rcp(1.0 + d * d);
    let nd = saturate(dot(tapNormal, centerNormal));
    let nd2 = nd * nd;
    let nd4 = nd2 * nd2;
    return depthW * (nd4 * nd4);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.size.x || id.y >= params.size.y)
    {
        return;
    }

    let coord = int2(id.xy);
    let z = depthTexture.Load(int3(coord, 0));
    if (z <= 0.0)
    {
        currAoHistory.Store(id.xy, float4(0.5, 1.0, 0.5, 1.0));
        currLinearDepth.Store(id.xy, 0.0);
        return;
    }

    let z0 = params.near / z;
    currLinearDepth.Store(id.xy, min(z0, aoSkyDepth));

    let maxCoord = int2(params.size) - 1;
    let n0 = safeNormalize(depthNormals.Load(int3(coord, 0)).xyz * 2.0 - 1.0, float3(0.0, 1.0, 0.0));
    let depthDenom = max(0.02 * z0, 1e-4);

    let centerSample = traceTexture.Load(int3(coord, 0));
    let centerBent = safeNormalize(centerSample.rgb * 2.0 - 1.0, n0);
    var bentSum = centerBent;
    var aoSum = centerSample.a;
    var weightSum = 1.0;
    var minAo = centerSample.a;
    var maxAo = centerSample.a;
    var minBent = centerBent;
    var maxBent = centerBent;

    int2 offsets[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
    for (uint i = 0u; i < 4u; i++)
    {
        let sc = clamp(coord + offsets[i], 0, maxCoord);
        let tapRawZ = depthTexture.Load(int3(sc, 0));
        if (tapRawZ <= 0.0)
        {
            continue;
        }
        let tapZ = params.near / tapRawZ;
        let tapN = safeNormalize(depthNormals.Load(int3(sc, 0)).xyz * 2.0 - 1.0, n0);
        let bw = bilateralWeight(tapZ, tapN, z0, n0, depthDenom);
        if (bw > 0.05)
        {
            let tapSample = traceTexture.Load(int3(sc, 0));
            let tapBent = safeNormalize(tapSample.rgb * 2.0 - 1.0, n0);
            minAo = min(minAo, tapSample.a);
            maxAo = max(maxAo, tapSample.a);
            minBent = min(minBent, tapBent);
            maxBent = max(maxBent, tapBent);
            let w = 0.5 * bw;
            bentSum += tapBent * w;
            aoSum += tapSample.a * w;
            weightSum += w;
        }
    }

    let currentAo = saturate(aoSum / weightSum);
    let currentBent = safeNormalize(bentSum, n0);
    minAo = min(minAo, currentAo);
    maxAo = max(maxAo, currentAo);
    minBent = min(minBent, currentBent);
    maxBent = max(maxBent, currentBent);

    if (params.reset != 0u)
    {
        currAoHistory.Store(id.xy, float4(currentBent * 0.5 + 0.5, currentAo));
        return;
    }

    let dims = float2(params.size);
    let uv = (float2(id.xy) + 0.5) / dims;
    let velocity = velocityTexture.Load(int3(coord, 0));
    let prevUv = uv + velocity;

    var validHistory = false;
    var prevSample = float4(currentBent * 0.5 + 0.5, currentAo);

    if (prevUv.x >= 0.0 && prevUv.x <= 1.0 && prevUv.y >= 0.0 && prevUv.y <= 1.0)
    {
        let texel = prevUv * dims - 0.5;
        let baseFloat = floor(texel);
        let base = int2(baseFloat);
        let fraction = texel - baseFloat;
        let depthDenominator = max(z0, 0.1);
        let threshold = params.disocclusionThreshold + length(velocity) * disocclusionMotionScale;

        int2 coords[4] = {
            clamp(base + int2(0, 0), 0, maxCoord),
            clamp(base + int2(1, 0), 0, maxCoord),
            clamp(base + int2(0, 1), 0, maxCoord),
            clamp(base + int2(1, 1), 0, maxCoord),
        };
        var validMask = 0u;
        for (uint i = 0u; i < 4u; i++)
        {
            let tapDepth = prevLinearDepth.Load(int3(coords[i], 0));
            if (tapDepth > 0.0 && abs(z0 - tapDepth) / depthDenominator <= threshold)
            {
                validMask |= (1u << i);
            }
        }

        if (validMask == 15u)
        {
            prevSample = prevAoHistory.SampleLevel(linearSampler, prevUv, 0.0);
            validHistory = true;
        }
        else if (validMask != 0u)
        {
            float weights[4] = {
                (1.0 - fraction.x) * (1.0 - fraction.y),
                fraction.x * (1.0 - fraction.y),
                (1.0 - fraction.x) * fraction.y,
                fraction.x * fraction.y,
            };
            var historySum = float4(0.0);
            var histWeightSum = 0.0;
            for (uint i = 0u; i < 4u; i++)
            {
                if ((validMask & (1u << i)) != 0u)
                {
                    historySum += prevAoHistory.Load(int3(coords[i], 0)) * weights[i];
                    histWeightSum += weights[i];
                }
            }
            if (histWeightSum > 1e-5)
            {
                prevSample = historySum / histWeightSum;
                validHistory = true;
            }
        }
    }

    if (!validHistory)
    {
        currAoHistory.Store(id.xy, float4(currentBent * 0.5 + 0.5, currentAo));
        return;
    }

    let pixelSpeed = length(velocity * dims);
    let motion = saturate(pixelSpeed * 2.0);
    let aoNudge = lerp(0.14, 0.02, motion);
    let bentNudge = lerp(0.18, 0.03, motion);
    let prevAo = clamp(prevSample.a, minAo - aoNudge, maxAo + aoNudge);
    let prevBentRaw = safeNormalize(prevSample.rgb * 2.0 - 1.0, currentBent);
    let prevBent = safeNormalize(
        clamp(prevBentRaw, minBent - bentNudge, maxBent + bentNudge),
        currentBent);

    let staticAlpha = saturate(params.temporalAlpha);
    let motionAlpha = max(staticAlpha, 0.16);
    let alpha = lerp(staticAlpha, motionAlpha, motion);
    let finalAo = saturate(lerp(prevAo, currentAo, alpha));
    let finalBent = safeNormalize(lerp(prevBent, currentBent, alpha), n0);
    currAoHistory.Store(id.xy, float4(finalBent * 0.5 + 0.5, finalAo));
}
