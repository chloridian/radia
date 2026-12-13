import common;
import clouds;

static const uint2 bayerOffsets[4] = {
    uint2(0u, 0u),
    uint2(1u, 1u),
    uint2(1u, 0u),
    uint2(0u, 1u),
};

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

    let traceCoord = min(id.xy / 2u, cloudUniforms.traceSize - 1u);
    let fresh = traceTex.Load(int3(int2(traceCoord), 0));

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

    var nMin = fresh;
    var nMax = fresh;
    let maxTrace = int2(cloudUniforms.traceSize) - 1;
    [unroll]
    for (int dy = -1; dy <= 1; dy++)
    {
        [unroll]
        for (int dx = -1; dx <= 1; dx++)
        {
            let sampleCoord = clamp(int2(traceCoord) + int2(dx, dy), int2(0), maxTrace);
            let s = traceTex.Load(int3(sampleCoord, 0));
            nMin = min(nMin, s);
            nMax = max(nMax, s);
        }
    }

    let history = clamp(historyRead.SampleLevel(clampSampler, prevUv, 0.0), nMin, nMax);
    let subOffset = bayerOffsets[cloudUniforms.frameIndex & 3u];
    let isFreshPixel = all((id.xy & 1u) == subOffset);
    let resolved = isFreshPixel ? lerp(history, fresh, 0.35) : history;
    historyWrite.Store(id.xy, resolved);
}
