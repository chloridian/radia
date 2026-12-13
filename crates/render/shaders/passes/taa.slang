enum HistoryClamp : uint
{
    Variance,
    MinMax,
}

struct ScalarTaaParams
{
    uint width;
    uint height;
    uint reset;
    uint writeDepth;
    float blendAlpha;
    float near;
    float disocclusionThreshold;
    float varianceGamma;
    HistoryClamp historyClamp;
}

static const float minMaxMotionScale = 100.0;
static const float minMaxStillNudge = 2.625;
static const float minMaxMovingNudge = 0.25;
static const float maxHistoryLength = 32.0;
static const float halfMax = 65504.0;
static const float disocclusionMotionScale = 0.5;

[[vk::binding(0, 0)]] ConstantBuffer<ScalarTaaParams> params;
[[vk::binding(1, 0)]] Texture2D<float> currentValue;
[[vk::binding(2, 0)]] DepthTexture2D depthTexture;
[[vk::binding(3, 0)]] Texture2D<float2> velocityTexture;
[[vk::binding(4, 0)]] Texture2D<float2> previousValue;
[[vk::binding(5, 0)]] Texture2D<float> previousDepth;
[[vk::binding(6, 0)]] SamplerState linearSampler;
[[vk::binding(7, 0)]] [format("rg8")] WTexture2D<float2> destinationValue;
[[vk::binding(8, 0)]] [format("r16f")] WTexture2D<float> destinationDepth;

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

float spatialFallback(float center, float centerLinear, int2 coord, int2 maxCoord)
{
    let depthDenom = max(0.02 * centerLinear, 1e-4);
    var sum = 0.0;
    var weightSum = 0.0;
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(coord + int2(dx, dy), 0, maxCoord);
            let sampleZ = depthTexture.Load(int3(sampleCoord, 0));
            if (sampleZ <= 0.0)
            {
                continue;
            }
            let spatialWeight = (dx == 0 && dy == 0) ? 1.0 : ((dx == 0 || dy == 0) ? 0.5 : 0.25);
            let sampleLinear = params.near / sampleZ;
            let depthWeight = exp(-abs(sampleLinear - centerLinear) / depthDenom);
            let weight = spatialWeight * depthWeight;
            sum += currentValue.Load(int3(sampleCoord, 0)) * weight;
            weightSum += weight;
        }
    }
    return weightSum > 1e-5 ? (sum / weightSum) : center;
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
        destinationValue.Store(id.xy, float2(1.0, 0.0));
        if (params.writeDepth != 0u)
        {
            destinationDepth.Store(id.xy, 0.0);
        }
        return;
    }

    let currentLinear = params.near / z;
    if (params.writeDepth != 0u)
    {
        destinationDepth.Store(id.xy, min(currentLinear, halfMax));
    }

    let current = currentValue.Load(int3(coord, 0));
    let maxCoord = int2(int(params.width) - 1, int(params.height) - 1);
    if (params.reset != 0u)
    {
        let filtered = spatialFallback(current, currentLinear, coord, maxCoord);
        destinationValue.Store(id.xy, float2(saturate(filtered), 1.0 / maxHistoryLength));
        return;
    }

    let dims = float2(float(params.width), float(params.height));
    let uv = (float2(id.xy) + 0.5) / dims;
    let velocity = velocityTexture.Load(int3(coord, 0));
    let previousUv = uv + velocity;

    var validHistory = false;
    var history = current;
    var prevLengthNorm = 0.0;

    if (previousUv.x >= 0.0 && previousUv.x <= 1.0 && previousUv.y >= 0.0 && previousUv.y <= 1.0)
    {
        let texel = previousUv * dims - 0.5;
        let baseFloat = floor(texel);
        let base = int2(baseFloat);
        let fraction = texel - baseFloat;
        let depthDenominator = max(currentLinear, 0.1);
        let threshold = params.disocclusionThreshold + length(velocity) * disocclusionMotionScale;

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

        var validCount = 0u;
        var historySum = float2(0.0);
        var weightSum = 0.0;
        for (uint i = 0u; i < 4u; i++)
        {
            let tapDepth = previousDepth.Load(int3(coords[i], 0));
            if (tapDepth > 0.0 && abs(currentLinear - tapDepth) / depthDenominator <= threshold)
            {
                validCount++;
                historySum += previousValue.Load(int3(coords[i], 0)) * weights[i];
                weightSum += weights[i];
            }
        }

        if (validCount == 4u)
        {
            let sampled = previousValue.SampleLevel(linearSampler, previousUv, 0.0);
            history = sampled.r;
            prevLengthNorm = sampled.g;
            validHistory = true;
        }
        else if (weightSum > 1e-5)
        {
            let sampled = historySum / weightSum;
            history = sampled.r;
            prevLengthNorm = sampled.g;
            validHistory = true;
        }
    }

    let historyLength = validHistory ? min(prevLengthNorm * maxHistoryLength + 1.0, maxHistoryLength) : 1.0;
    let alpha = max(params.blendAlpha, 1.0 / historyLength);
    let currentFiltered = historyLength <= 2.0 ? spatialFallback(current, currentLinear, coord, maxCoord) : current;

    if (!validHistory)
    {
        destinationValue.Store(id.xy, float2(saturate(currentFiltered), historyLength / maxHistoryLength));
        return;
    }

    var historyClamped: float;
    switch (params.historyClamp)
    {
    case HistoryClamp.MinMax:
        let motion = saturate(length(velocity) * minMaxMotionScale);
        historyClamped = minMaxClamp(history, currentFiltered, coord, maxCoord, motion);
        break;
    default:
        historyClamped = varianceClamp(history, coord, maxCoord);
        break;
    }
    let blended = saturate(lerp(historyClamped, currentFiltered, alpha));
    destinationValue.Store(id.xy, float2(blended, historyLength / maxHistoryLength));
}
