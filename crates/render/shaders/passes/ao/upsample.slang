import common;
import ao;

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

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.fullSize.x || id.y >= params.fullSize.y)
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

    let linearZ = min(params.near / z, aoSkyDepth);
    currLinearDepth.Store(id.xy, linearZ);

    let maxTrace = int2(params.traceSize) - 1;
    let traceCoord = clamp(params.halfRes != 0u ? coord / 2 : coord, 0, maxTrace);
    let sample = traceTexture.Load(int3(traceCoord, 0));
    let _vel = velocityTexture.Load(int3(coord, 0));
    let _prevD = prevLinearDepth.Load(int3(coord, 0));
    let _prevH = prevAoHistory.SampleLevel(linearSampler, float2(0.5, 0.5), 0.0);
    let _n = depthNormals.Load(int3(coord, 0));
    currAoHistory.Store(id.xy, sample);
}
