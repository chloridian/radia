import common;
import atmosphere;
import clouds;

[[vk::binding(0, 0)]] ConstantBuffer<CloudUniforms> cloudUniforms;
[[vk::binding(1, 0)]] Texture3D<float4> shapeTex;
[[vk::binding(2, 0)]] Texture3D<float4> detailTex;
[[vk::binding(3, 0)]] Texture2D<float4> weatherTex;
[[vk::binding(4, 0)]] SamplerState repeatSampler;
[[vk::binding(5, 0)]] [format("rgba8")] WTexture2D<float4> shadowOut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    shadowOut.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let sunDir = safeNormalize(cloudUniforms.sunDirection, float3(0.0, 1.0, 0.0));
    let sunFade = smoothstep(0.02, 0.12, sunDir.y);
    if (sunFade <= 0.0 || cloudUniforms.shadowStrength <= 0.001)
    {
        shadowOut.Store(id.xy, float4(1.0));
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(float(width), float(height));
    let ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let halfExtentM = cloudUniforms.shadowExtentKm * 500.0;

    let row0 = cloudUniforms.shadowViewProjection[0];
    let row1 = cloudUniforms.shadowViewProjection[1];
    let right = safeNormalize(row0.xyz, float3(1.0, 0.0, 0.0));
    let up = safeNormalize(row1.xyz, float3(0.0, 1.0, 0.0));

    let worldPosM = right * ((ndc.x - row0.w) * halfExtentM)
        + up * ((ndc.y - row1.w) * halfExtentM)
        + sunDir * dot(cloudUniforms.cameraPosition, sunDir);

    let groundPosM = worldPosM - sunDir * (worldPosM.y / sunDir.y);
    let originKm = float3(
        groundPosM.x * 0.001,
        bottomRadius + 0.001,
        groundPosM.z * 0.001);

    float tStart;
    float tEnd;
    if (!intersectCloudShell(originKm, sunDir, tStart, tEnd))
    {
        shadowOut.Store(id.xy, float4(1.0));
        return;
    }

    let dt = (tEnd - tStart) / 8.0;
    let windKm = cloudUniforms.windOffset * 0.001;
    var opticalDepth = 0.0;

    [unroll]
    for (int step = 0; step < 8; step++)
    {
        let t = tStart + (float(step) + 0.5) * dt;
        let samplePos = originKm + sunDir * t;
        float unusedHeight;
        let sigma = sampleCloudDensity(
            samplePos,
            windKm,
            cloudUniforms.coverage,
            cloudUniforms.density,
            shapeTex,
            detailTex,
            weatherTex,
            repeatSampler,
            false,
            unusedHeight);
        opticalDepth += sigma * dt;
    }

    let rawTransmittance = exp(-opticalDepth * 0.85);
    let transmittance = lerp(1.0, rawTransmittance, saturate(cloudUniforms.shadowStrength) * sunFade);
    shadowOut.Store(id.xy, float4(transmittance, 1.0, 1.0, 1.0));
}
