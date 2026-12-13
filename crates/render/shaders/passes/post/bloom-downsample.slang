import common;
import atmosphere;
import fullscreen;

static const float bloomInputCap = 24.0;

struct BloomParams
{
    float2 texelSize;
    float threshold;
    float knee;
    float radius;
    uint firstPass;
}

[[vk::binding(0, 0)]] ConstantBuffer<BloomParams> params;
[[vk::binding(1, 0)]] Texture2D<float4> source;
[[vk::binding(2, 0)]] SamplerState linearSampler;
[[vk::binding(3, 0)]] StructuredBuffer<ExposureState> exposureState;

float3 sanitizeSample(float3 color)
{
    return select(color > float3(0.0), min(color, float3(maxRadiance)), float3(0.0));
}

float3 applySoftThreshold(float3 color, float threshold, float knee)
{
    let brightness = max(color.r, max(color.g, color.b));
    let soft = clamp(brightness - threshold + knee, 0.0, 2.0 * knee);
    let softContribution = (soft * soft) / max(4.0 * knee, 1e-5);
    let contribution = max(softContribution, brightness - threshold) / max(brightness, 1e-5);
    return color * max(contribution, 0.0);
}

float3 compressBloomInput(float3 color)
{
    let peak = max(color.r, max(color.g, color.b));
    if (peak <= 1e-6)
    {
        return float3(0.0);
    }
    return color * (bloomInputCap / (bloomInputCap + peak));
}

float karisWeight(float3 color)
{
    return 1.0 / (1.0 + luminance(color));
}

float3 sampleSource(float2 uv)
{
    let raw = source.SampleLevel(linearSampler, uv, 0.0).rgb;
    if (params.firstPass != 0u)
    {
        let exposed = sanitizeSample(raw * exposureState[0].exposureScale);
        let thresholded = applySoftThreshold(exposed, params.threshold, params.knee);
        return compressBloomInput(thresholded);
    }
    return max(raw, 0.0);
}

[shader("vertex")]
FullscreenOutput vertexMain(uint vertexId : SV_VertexID)
{
    return fullscreenVertex(vertexId);
}

[shader("fragment")]
float4 fragmentMain(FullscreenOutput input) : SV_Target
{
    let ts = params.texelSize;
    let uv = input.uv;

    let a = sampleSource(uv + float2(-2.0 * ts.x,  2.0 * ts.y));
    let b = sampleSource(uv + float2( 0.0,         2.0 * ts.y));
    let c = sampleSource(uv + float2( 2.0 * ts.x,  2.0 * ts.y));

    let d = sampleSource(uv + float2(-ts.x,        ts.y));
    let e = sampleSource(uv + float2( ts.x,        ts.y));

    let f = sampleSource(uv + float2(-2.0 * ts.x,  0.0));
    let g = sampleSource(uv);
    let h = sampleSource(uv + float2( 2.0 * ts.x,  0.0));

    let i = sampleSource(uv + float2(-ts.x,       -ts.y));
    let j = sampleSource(uv + float2( ts.x,       -ts.y));

    let k = sampleSource(uv + float2(-2.0 * ts.x, -2.0 * ts.y));
    let l = sampleSource(uv + float2( 0.0,        -2.0 * ts.y));
    let m = sampleSource(uv + float2( 2.0 * ts.x, -2.0 * ts.y));

    if (params.firstPass != 0u)
    {
        let g0 = (d + e + i + j) * 0.25;
        let g1 = (a + b + f + g) * 0.25;
        let g2 = (b + c + g + h) * 0.25;
        let g3 = (f + g + k + l) * 0.25;
        let g4 = (g + h + l + m) * 0.25;

        let w0 = 0.5 * karisWeight(g0);
        let w1 = 0.125 * karisWeight(g1);
        let w2 = 0.125 * karisWeight(g2);
        let w3 = 0.125 * karisWeight(g3);
        let w4 = 0.125 * karisWeight(g4);
        let total = max(w0 + w1 + w2 + w3 + w4, 1e-5);
        return float4((g0 * w0 + g1 * w1 + g2 * w2 + g3 * w3 + g4 * w4) / total, 1.0);
    }

    let result = g * 0.125
        + (a + c + k + m) * 0.03125
        + (b + f + h + l) * 0.0625
        + (d + e + i + j) * 0.125;
    return float4(result, 1.0);
}
