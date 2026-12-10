import common;
import atmosphere;

[[vk::binding(0, 0)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 0)]] Texture2D<float4> environmentEquirect;
[[vk::binding(2, 0)]] SamplerState environmentSampler;
[[vk::binding(3, 0)]] [format("rgba16f")] WTexture2DArray<float4> environmentCube;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    let size = storageArrayDimensions(environmentCube);
    if (any(id.xy >= size) || id.z >= 6u)
    {
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(size) * 2.0 - 1.0;
    let direction = cubeFaceDirection(id.z, uv);
    let equirectUv = equirectangularUv(direction, atmosphereUniforms.hdriRotationRadians);
    let sampled = environmentEquirect.SampleLevel(environmentSampler, equirectUv, 0.0).rgb;
    let radiance = clamp(sampled * atmosphereUniforms.hdriIntensity, 0.0, maxRadiance);
    environmentCube.Store(id, float4(radiance, 1.0));
}
