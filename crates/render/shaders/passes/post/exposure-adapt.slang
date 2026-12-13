import common;

static const uint histogramBins = 64u;
static const float histogramMinEv = -8.0;
static const float histogramMaxEv = 20.0;
static const float histogramBinWidth = (histogramMaxEv - histogramMinEv) / float(histogramBins);

[[vk::binding(0, 0)]] ConstantBuffer<ExposureParams> params;
[[vk::binding(1, 0)]] RWStructuredBuffer<uint> histogram;
[[vk::binding(2, 0)]] RWStructuredBuffer<ExposureState> state;

[shader("compute")]
[numthreads(1, 1, 1)]
void computeMain()
{
    float counts[histogramBins];
    var totalWeight = 0.0;
    for (uint i = 0u; i < histogramBins; i++)
    {
        let count = float(histogram[i]);
        counts[i] = count;
        totalWeight += count;
        histogram[i] = 0u;
    }

    let previous = state[0];
    let fallbackEv = clamp(params.preEv100 - params.compensation, params.minEv, params.maxEv);

    float targetEv;
    if (totalWeight <= 0.0)
    {
        targetEv = (previous.initialized != 0u && params.reset == 0u)
            ? clamp(previous.currentEv100, params.minEv, params.maxEv)
            : fallbackEv;
    }
    else
    {
        let lowThreshold = totalWeight * params.lowPercent;
        let highThreshold = totalWeight * params.highPercent;
        var accum = 0.0;
        var weightedEvSum = 0.0;
        var keptWeight = 0.0;
        for (uint i = 0u; i < histogramBins; i++)
        {
            let count = counts[i];
            let nextAccum = accum + count;
            let lo = max(accum, lowThreshold);
            let hi = min(nextAccum, highThreshold);
            let kept = max(hi - lo, 0.0);
            let binEv = histogramMinEv + (float(i) + 0.5) * histogramBinWidth;
            weightedEvSum += binEv * kept;
            keptWeight += kept;
            accum = nextAccum;
        }
        let averageEv = keptWeight > 0.0 ? (weightedEvSum / keptWeight) : params.preEv100;
        targetEv = clamp(averageEv - params.compensation, params.minEv, params.maxEv);
    }

    float currentEv;
    if (previous.initialized == 0u || params.reset != 0u)
    {
        currentEv = targetEv;
    }
    else
    {
        let speed = targetEv > previous.currentEv100 ? params.speedUp : params.speedDown;
        let alpha = 1.0 - exp(-max(params.deltaSeconds, 0.0) * speed);
        currentEv = lerp(previous.currentEv100, targetEv, alpha);
    }

    let exposureScale = exp2(params.preEv100 - currentEv);
    state[0] = { exposureScale, currentEv, targetEv, 1u };
}
