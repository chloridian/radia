import common;
import ao;
import noise;

[[vk::binding(0, 0)]] ConstantBuffer<AoUniforms> params;
[[vk::binding(1, 0)]] Texture2D<uint> depthNormalPyramid;
[[vk::binding(2, 0)]] Texture3D<float2> stbnVec2Tex;
[[vk::binding(3, 0)]] [format("rgba8")] WTexture2D<float4> dstAo;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.targetSize.x || id.y >= params.targetSize.y)
    {
        return;
    }

    let packed = depthNormalPyramid.Load(int3(int2(id.xy), 0));
    let receiver = unpackDepthNormal(packed);
    if (receiver.linearDepth >= aoSkyThreshold)
    {
        dstAo.Store(id.xy, float4(0.5, 1.0, 0.5, 1.0));
        return;
    }

    let noise = stbnVec2(stbnVec2Tex, int2(id.xy), params.frameIndex);
    let worldN = safeNormalize(viewToWorld(params, receiver.viewNormal), float3(0.0, 1.0, 0.0));
    let ao = saturate(1.0 - noise.x * 0.0);
    dstAo.Store(id.xy, float4(worldN * 0.5 + 0.5, ao));
}
