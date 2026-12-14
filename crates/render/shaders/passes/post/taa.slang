import common;

struct TaaParams
{
    float4x4 invUnjitteredViewProjection;
    float4x4 prevUnjitteredViewProjection;
    uint width;
    uint height;
    uint reset;
}

static const float minGamma = 0.95;
static const float maxGamma = 1.25;
static const float minAlpha = 0.08;
static const float maxAlpha = 0.20;
static const float skySampleDepth = 1e-5;

[[vk::binding(0, 0)]] ConstantBuffer<TaaParams> params;
[[vk::binding(1, 0)]] Texture2D<float4> currentColor;
[[vk::binding(2, 0)]] DepthTexture2D depthTexture;
[[vk::binding(3, 0)]] Texture2D<float2> velocityTexture;
[[vk::binding(4, 0)]] Texture2D<float4> prevHistory;
[[vk::binding(5, 0)]] SamplerState linearSampler;
[[vk::binding(6, 0)]] [format("rgba16f")] WTexture2D<float4> currHistory;
[[vk::binding(7, 0)]] StructuredBuffer<ExposureState> exposureState;

float maxComponent(float3 color)
{
    return max(color.r, max(color.g, color.b));
}

float3 karisTonemap(float3 color)
{
    let c = max(color, 0.0);
    return c / (1.0 + maxComponent(c));
}

float3 karisInverse(float3 color)
{
    let c = max(color, 0.0);
    return c / max(1.0 - maxComponent(c), 1e-4);
}

float3 rgbToYCoCg(float3 rgb)
{
    let y = 0.25 * rgb.r + 0.5 * rgb.g + 0.25 * rgb.b;
    let co = 0.5 * rgb.r - 0.5 * rgb.b;
    let cg = -0.25 * rgb.r + 0.5 * rgb.g - 0.25 * rgb.b;
    return float3(y, co, cg);
}

float3 yCoCgToRgb(float3 ycocg)
{
    let t = ycocg.x - ycocg.z;
    return float3(t + ycocg.y, ycocg.x + ycocg.z, t - ycocg.y);
}

float3 clipAabb(float3 aabbMin, float3 aabbMax, float3 center, float3 history)
{
    let extents = max(0.5 * (aabbMax - aabbMin), 1e-6);
    let offset = history - center;
    let units = abs(offset / extents);
    let maxUnit = max(units.x, max(units.y, units.z));
    if (maxUnit > 1.0)
    {
        return center + offset / maxUnit;
    }
    return history;
}

float3 sampleHistoryCatmullRom(float2 uv, float2 dims)
{
    let samplePos = uv * dims;
    let texPos1 = floor(samplePos - 0.5) + 0.5;
    let f = samplePos - texPos1;
    let f2 = f * f;
    let f3 = f2 * f;

    let w0 = f2 - 0.5 * (f3 + f);
    let w1 = 1.5 * f3 - 2.5 * f2 + 1.0;
    let w3 = 0.5 * (f3 - f2);
    let w2 = 1.0 - w0 - w1 - w3;

    let w12 = w1 + w2;
    let offset12 = w2 / max(w12, 1e-5);

    let invDims = 1.0 / dims;
    let texPos0 = clamp((texPos1 - 1.0) * invDims, 0.0, 1.0);
    let texPos3 = clamp((texPos1 + 2.0) * invDims, 0.0, 1.0);
    let texPos12 = clamp((texPos1 + offset12) * invDims, 0.0, 1.0);

    var result = float3(0.0);
    result += prevHistory.SampleLevel(linearSampler, float2(texPos12.x, texPos0.y), 0.0).rgb * (w12.x * w0.y);
    result += prevHistory.SampleLevel(linearSampler, float2(texPos0.x, texPos12.y), 0.0).rgb * (w0.x * w12.y);
    result += prevHistory.SampleLevel(linearSampler, float2(texPos12.x, texPos12.y), 0.0).rgb * (w12.x * w12.y);
    result += prevHistory.SampleLevel(linearSampler, float2(texPos3.x, texPos12.y), 0.0).rgb * (w3.x * w12.y);
    result += prevHistory.SampleLevel(linearSampler, float2(texPos12.x, texPos3.y), 0.0).rgb * (w12.x * w3.y);

    let weightSum = w12.x * w0.y + w0.x * w12.y + w12.x * w12.y + w3.x * w12.y + w12.x * w3.y;
    return max(result / max(weightSum, 1e-5), 0.0);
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
    let maxCoord = int2(int(params.width) - 1, int(params.height) - 1);
    let centerRaw = max(currentColor.Load(int3(coord, 0)).rgb, 0.0);
    if (params.reset != 0u)
    {
        currHistory.Store(id.xy, float4(limitHalf(centerRaw), 1.0));
        return;
    }

    let dims = float2(float(params.width), float(params.height));
    let uv = (float2(id.xy) + 0.5) / dims;

    var maxDepth = 0.0;
    var bestCoord = coord;
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(coord + int2(dx, dy), 0, maxCoord);
            let sampleDepth = depthTexture.Load(int3(sampleCoord, 0));
            if (sampleDepth > maxDepth)
            {
                maxDepth = sampleDepth;
                bestCoord = sampleCoord;
            }
        }
    }

    var velocity: float2;
    if (maxDepth > 0.0)
    {
        velocity = velocityTexture.Load(int3(bestCoord, 0));
    }
    else
    {
        let ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
        let worldFar = mul(params.invUnjitteredViewProjection, float4(ndc, skySampleDepth, 1.0));
        let prevClip = mul(params.prevUnjitteredViewProjection, float4(worldFar.xyz / worldFar.w, 1.0));
        if (prevClip.w > 0.0)
        {
            let prevUvSky = float2((prevClip.x / prevClip.w) * 0.5 + 0.5, 0.5 - (prevClip.y / prevClip.w) * 0.5);
            velocity = prevUvSky - uv;
        }
        else
        {
            velocity = float2(0.0);
        }
    }

    let prevUv = uv + velocity;
    if (prevUv.x < 0.0 || prevUv.x > 1.0 || prevUv.y < 0.0 || prevUv.y > 1.0)
    {
        currHistory.Store(id.xy, float4(limitHalf(centerRaw), 1.0));
        return;
    }

    let exposureScale = max(exposureState[0].exposureScale, 1e-5);
    var m1 = float3(0.0);
    var m2 = float3(0.0);
    for (int dy = -1; dy <= 1; dy++)
    {
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(coord + int2(dx, dy), 0, maxCoord);
            let sampleHdr = max(currentColor.Load(int3(sampleCoord, 0)).rgb, 0.0);
            let sampleYCoCg = rgbToYCoCg(karisTonemap(sampleHdr * exposureScale));
            m1 += sampleYCoCg;
            m2 += sampleYCoCg * sampleYCoCg;
        }
    }
    let mean = m1 / 9.0;
    let stddev = sqrt(max(m2 / 9.0 - mean * mean, 0.0));

    let pixelSpeed = length(velocity * dims);
    let gamma = lerp(maxGamma, minGamma, saturate(pixelSpeed * 0.25));
    let boxMin = mean - gamma * stddev;
    let boxMax = mean + gamma * stddev;

    let historyHdr = sampleHistoryCatmullRom(prevUv, dims);
    let historyYCoCg = rgbToYCoCg(karisTonemap(historyHdr * exposureScale));
    let clippedHistory = clipAabb(boxMin, boxMax, mean, historyYCoCg);

    let centerYCoCg = rgbToYCoCg(karisTonemap(centerRaw * exposureScale));
    let alpha = lerp(minAlpha, maxAlpha, saturate(pixelSpeed * 0.15));
    let blendedYCoCg = lerp(clippedHistory, centerYCoCg, alpha);
    let blendedTonemapped = max(yCoCgToRgb(blendedYCoCg), 0.0);
    let blendedHdr = limitHalf(karisInverse(blendedTonemapped) / exposureScale);
    currHistory.Store(id.xy, float4(blendedHdr, 1.0));
}
