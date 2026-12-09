enum HistoryClamp : uint
{
    Variance,
    MinMax,
}

struct ScalarTaaParams
{
    float4x4 invViewProjection;
    float4x4 prevViewProjection;
    uint width;
    uint height;
    uint reset;
    float blendAlpha;
    float near;
    float disocclusionThreshold;
    float varianceGamma;
    HistoryClamp historyClamp;
}

static const float minMaxMotionScale = 100.0;
static const float minMaxStillNudge = 2.625;
static const float minMaxMovingNudge = 0.25;

[[vk::binding(0, 0)]] ConstantBuffer<ScalarTaaParams> params;
[[vk::binding(1, 0)]] Texture2D<float> currentValue;
[[vk::binding(2, 0)]] DepthTexture2D depthTexture;
[[vk::binding(3, 0)]] Texture2D<float> previousValue;
[[vk::binding(4, 0)]] Texture2D<float> previousDepth;
[[vk::binding(5, 0)]] [format("r32f")] WTexture2D<float> destinationValue;
[[vk::binding(6, 0)]] [format("r32f")] WTexture2D<float> destinationDepth;

float varianceClamp(float history, int2 coord, int2 maxCoord)
{
    var m1 = 0.0;
    var m2 = 0.0;
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(coord + int2(dx, dy), 0, maxCoord);
            let s = currentValue.Load(int3(sampleCoord, 0));
            m1 += s;
            m2 += s * s;
        }
    }
    let mean = m1 / 9.0;
    let variance = max(m2 / 9.0 - mean * mean, 0.0);
    let clampExtent = params.varianceGamma * sqrt(variance);
    return clamp(history, mean - clampExtent, mean + clampExtent);
}

float minMaxClamp(float history, float current, int2 coord, int2 maxCoord, float motion)
{
    var low = current;
    var high = current;
    var sum = 0.0;
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(coord + int2(dx, dy), 0, maxCoord);
            let s = currentValue.Load(int3(sampleCoord, 0));
            low = min(low, s);
            high = max(high, s);
            sum += s;
        }
    }
    let nudge = lerp(minMaxStillNudge, minMaxMovingNudge, motion) * abs(sum / 9.0 - current);
    return clamp(history, low - nudge, high + nudge);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.width || id.y >= params.height)
    {
        return;
    }

    let coord = int2(id.xy);
    let z = depthTexture.Load(int3(coord, 0));
    if (z <= 0.0)
    {
        destinationValue.Store(id.xy, 1.0);
        destinationDepth.Store(id.xy, 0.0);
        return;
    }

    destinationDepth.Store(id.xy, params.near / z);

    let current = currentValue.Load(int3(coord, 0));
    if (params.reset != 0u)
    {
        destinationValue.Store(id.xy, current);
        return;
    }

    let dims = float2(float(params.width), float(params.height));
    let uv = (float2(id.xy) + 0.5) / dims;
    let ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let worldHomogeneous = mul(params.invViewProjection, float4(ndc, z, 1.0));
    let worldPosition = worldHomogeneous.xyz / worldHomogeneous.w;
    let previousClip = mul(params.prevViewProjection, float4(worldPosition, 1.0));
    if (previousClip.w <= 0.0)
    {
        destinationValue.Store(id.xy, current);
        return;
    }

    let previousNdc = previousClip.xy / previousClip.w;
    let previousUv = float2(previousNdc.x * 0.5 + 0.5, 0.5 - previousNdc.y * 0.5);
    if (previousUv.x < 0.0 || previousUv.x > 1.0 || previousUv.y < 0.0 || previousUv.y > 1.0)
    {
        destinationValue.Store(id.xy, current);
        return;
    }

    let maxCoord = int2(int(params.width) - 1, int(params.height) - 1);
    let texel = previousUv * dims - 0.5;
    let baseFloat = floor(texel);
    let base = int2(baseFloat);
    let fraction = texel - baseFloat;

    let reprojectedLinear = previousClip.w;
    let depthDenominator = max(reprojectedLinear, 0.1);
    int2 coords[4] = {
        clamp(base + int2(0, 0), 0, maxCoord),
        clamp(base + int2(1, 0), 0, maxCoord),
        clamp(base + int2(0, 1), 0, maxCoord),
        clamp(base + int2(1, 1), 0, maxCoord),
    };
    float weights[4] = {
        (1.0 - fraction.x) * (1.0 - fraction.y),
        fraction.x * (1.0 - fraction.y),
        (1.0 - fraction.x) * fraction.y,
        fraction.x * fraction.y,
    };

    var historySum = 0.0;
    var weightSum = 0.0;
    for (uint i = 0u; i < 4u; i++)
    {
        let tapDepth = previousDepth.Load(int3(coords[i], 0));
        if (tapDepth > 0.0
            && abs(reprojectedLinear - tapDepth) / depthDenominator <= params.disocclusionThreshold)
        {
            historySum += previousValue.Load(int3(coords[i], 0)) * weights[i];
            weightSum += weights[i];
        }
    }

    if (weightSum <= 1e-5)
    {
        destinationValue.Store(id.xy, current);
        return;
    }

    let history = historySum / weightSum;

    var historyClamped: float;
    switch (params.historyClamp)
    {
    case HistoryClamp.MinMax:
        let motion = saturate(length(previousUv - uv) * minMaxMotionScale);
        historyClamped = minMaxClamp(history, current, coord, maxCoord, motion);
        break;
    default:
        historyClamped = varianceClamp(history, coord, maxCoord);
        break;
    }
    destinationValue.Store(id.xy, saturate(lerp(historyClamped, current, params.blendAlpha)));
}
