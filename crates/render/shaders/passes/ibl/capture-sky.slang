import common;
import atmosphere;

struct CaptureSkyParams
{
    uint faceOffset;
    uint faceCount;
};

[[vk::binding(0, 0)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 0)]] Texture2D<float4> skyViewLut;
[[vk::binding(2, 0)]] SamplerState lutSampler;
[[vk::binding(3, 0)]] [format("rgba16f")] WTexture2DArray<float4> environmentCube;
[[vk::binding(4, 0)]] ConstantBuffer<CaptureSkyParams> captureParams;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    let size = storageArrayDimensions(environmentCube);
    let face = id.z + captureParams.faceOffset;
    if (any(id.xy >= size) || id.z >= captureParams.faceCount || face >= 6u)
    {
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(size) * 2.0 - 1.0;
    let direction = cubeFaceDirection(face, uv);
    let r = clampAtmosphereRadius(bottomRadius + atmosphereUniforms.cameraAltitudeKm);
    let directionLocal = float3(
        dot(direction, atmosphereUniforms.skyViewBasisX),
        direction.y,
        dot(direction, atmosphereUniforms.skyViewBasisZ));
    let skyUv = fromUnitToSubUvs(skyViewDirToUv(r, directionLocal), skyViewDims);
    let radiance = clamp(skyViewLut.SampleLevel(lutSampler, skyUv, 0.0).rgb, 0.0, maxRadiance);
    environmentCube.Store(uint3(id.xy, face), float4(radiance, 1.0));
}
