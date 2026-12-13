import common;

static const uint histogramBins = 64u;
static const float histogramMinEv = -8.0;
static const float histogramMaxEv = 20.0;
static const float histogramEvSpan = histogramMaxEv - histogramMinEv;
static const float minWorldLuminance = 1e-5;
static const float minLogLuminance = 1e-6;
static const float ev100LuminanceScale = 8.0;
static const float centerWeightFalloff = 1.5;
static const float fixedWeightScale = 128.0;
static const uint averageFixedWeight = 128u;

[[vk::binding(0, 0)]] ConstantBuffer<ExposureParams> params;
[[vk::binding(1, 0)]] Texture2D<float4> sceneColor;
[[vk::binding(2, 0)]] RWStructuredBuffer<Atomic<uint>> histogram;

groupshared Atomic<uint> localBins[histogramBins];

uint meteringWeight(uint2 pixel)
{
    if (params.meteringMode != 0u)
    {
        return averageFixedWeight;
    }
    let size = float2(float(params.width), float(params.height));
    let ndc = (float2(pixel) + 0.5) / size * 2.0 - 1.0;
    let weight = exp(-dot(ndc, ndc) * centerWeightFalloff);
    return max(uint(round(weight * fixedWeightScale)), 1u);
}

[shader("compute")]
[numthreads(16, 16, 1)]
void computeMain(uint3 dispatchId : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex)
{
    if (groupIndex < histogramBins)
    {
        localBins[groupIndex].store(0u);
    }
    GroupMemoryBarrierWithGroupSync();

    if (dispatchId.x < params.width && dispatchId.y < params.height)
    {
        let color = sceneColor.Load(int3(int2(dispatchId.xy), 0)).rgb;
        let rawLuma = luminance(color);
        if (isfinite(rawLuma) && rawLuma > 0.0)
        {
            let worldLuma = rawLuma / max(params.preExposure, 1e-10);
            if (isfinite(worldLuma) && worldLuma > minWorldLuminance)
            {
                let ev100 = log2(max(worldLuma, minLogLuminance) * ev100LuminanceScale);
                let normalized = saturate((ev100 - histogramMinEv) / histogramEvSpan);
                let bin = min(uint(normalized * float(histogramBins)), histogramBins - 1u);
                localBins[bin].add(meteringWeight(dispatchId.xy));
            }
        }
    }

    GroupMemoryBarrierWithGroupSync();

    if (groupIndex < histogramBins)
    {
        let count = localBins[groupIndex].load();
        if (count > 0u)
        {
            histogram[groupIndex].add(count);
        }
    }
}
