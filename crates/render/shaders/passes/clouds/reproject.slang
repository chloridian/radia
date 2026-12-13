import common;
import clouds;

[[vk::binding(0, 0)]] ConstantBuffer<CloudUniforms> cloudUniforms;
[[vk::binding(1, 0)]] Texture2D<float4> traceTex;
[[vk::binding(2, 0)]] Texture2D<float4> historyRead;
[[vk::binding(3, 0)]] SamplerState clampSampler;
[[vk::binding(4, 0)]] [format("rgba16f")] WTexture2D<float4> historyWrite;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= cloudUniforms.historySize.x || id.y >= cloudUniforms.historySize.y)
    {
        return;
    }

    let fresh = traceTex.Load(int3(int2(id.xy), 0));

    if (cloudUniforms.resetHistory != 0u)
    {
        historyWrite.Store(id.xy, fresh);
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(cloudUniforms.historySize);
    let rayDir = cloudUniforms.reconstructViewRay(uv);
    let farPoint = cloudUniforms.cameraPosition + rayDir * 50000.0;
    let prevClip = mul(cloudUniforms.prevViewProjection, float4(farPoint, 1.0));
    let prevValid = prevClip.w > 1e-4;
    let prevNdc = prevClip.xy / max(prevClip.w, 1e-4);
    let prevUv = float2(prevNdc.x * 0.5 + 0.5, 0.5 - prevNdc.y * 0.5);
    let inBounds = prevValid && all(prevUv >= float2(0.0)) && all(prevUv <= float2(1.0));

    if (!inBounds)
    {
        historyWrite.Store(id.xy, fresh);
        return;
    }

    var moment1 = float4(0.0);
    var moment2 = float4(0.0);
    let maxTrace = int2(cloudUniforms.traceSize) - 1;
    [unroll]
    for (int dy = -1; dy <= 1; dy++)
    {
        [unroll]
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(int2(id.xy) + int2(dx, dy), int2(0), maxTrace);
            let s = traceTex.Load(int3(sampleCoord, 0));
            moment1 += s;
            moment2 += s * s;
        }
    }
    let mean = moment1 * (1.0 / 9.0);
    let variance = max(moment2 * (1.0 / 9.0) - mean * mean, float4(0.0));
    let stddev = sqrt(variance);
    let clampMin = max(mean - stddev * 2.0, float4(0.0));
    let clampMax = mean + stddev * 2.0;

    let rawHistory = historyRead.SampleLevel(clampSampler, prevUv, 0.0);
    let clampedHistory = clamp(rawHistory, clampMin, clampMax);
    let resolved = lerp(clampedHistory, fresh, 0.10);
    historyWrite.Store(id.xy, resolved);
}
