import common;
import atmosphere;
import clouds;

static const float iblLightStepsKm[3] = {
    0.15,
    0.55,
    1.45,
};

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
[[vk::binding(5, 0)]] ConstantBuffer<CloudUniforms> cloudUniforms;
[[vk::binding(6, 0)]] Texture3D<float4> cloudShapeTex;
[[vk::binding(7, 0)]] Texture2D<float4> cloudWeatherTex;
[[vk::binding(8, 0)]] Texture2D<float4> transmittanceLut;
[[vk::binding(9, 0)]] SamplerState repeatSampler;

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
    var radiance = clamp(skyViewLut.SampleLevel(lutSampler, skyUv, 0.0).rgb, 0.0, maxRadiance);

    if (cloudUniforms.enabled != 0u && cloudUniforms.coverage > 0.001 && cloudUniforms.density > 0.001)
    {
        let originKm = float3(
            cloudUniforms.cameraPosition.x * 0.001,
            bottomRadius + cloudUniforms.cameraAltitudeKm,
            cloudUniforms.cameraPosition.z * 0.001);
        float tStart;
        float tEnd;
        if (intersectCloudShell(originKm, direction, tStart, tEnd))
        {
            let dt = (tEnd - tStart) / 16.0;
            let windKm = cloudUniforms.windOffset * 0.001;
            let sunDir = safeNormalize(cloudUniforms.sunDirection, float3(0.0, 1.0, 0.0));
            let cosTheta = dot(direction, sunDir);
            let sunLightBottom = sampleCloudSunLight(
                transmittanceLut,
                lutSampler,
                cloudBottomRadius,
                sunDir,
                cloudUniforms.solarIrradiance,
                -0.025,
                0.035);
            let sunLightTop = sampleCloudSunLight(
                transmittanceLut,
                lutSampler,
                cloudTopRadius,
                sunDir,
                cloudUniforms.solarIrradiance,
                -0.055,
                0.02);
            let zenithUv = fromUnitToSubUvs(skyViewDirToUv(r, float3(0.0, 1.0, 0.0)), skyViewDims);
            let horizonUv = fromUnitToSubUvs(skyViewDirToUv(r, float3(0.995, 0.1, 0.0)), skyViewDims);
            let ambientTop = skyViewLut.SampleLevel(lutSampler, zenithUv, 0.0).rgb;
            let ambientBottom = skyViewLut.SampleLevel(lutSampler, horizonUv, 0.0).rgb;

            var inScatter = float3(0.0);
            var transmittance = 1.0;
            for (int step = 0; step < 16; step++)
            {
                if (transmittance < 0.02)
                {
                    break;
                }
                let t = tStart + (float(step) + 0.5) * dt;
                let samplePos = originKm + direction * t;
                float heightFraction;
                let sigma = sampleCloudDensityCoarse(
                    samplePos,
                    windKm,
                    cloudUniforms.coverage,
                    cloudUniforms.density,
                    cloudShapeTex,
                    cloudWeatherTex,
                    repeatSampler,
                    heightFraction);
                if (sigma > 1e-4)
                {
                    var lightDepth = 0.0;
                    var prevDist = 0.0;
                    [unroll]
                    for (int li = 0; li < 3; li++)
                    {
                        let dist = iblLightStepsKm[li];
                        let stepLen = dist - prevDist;
                        prevDist = dist;
                        float unusedHeight;
                        let lightSigma = sampleCloudDensityCoarse(
                            samplePos + sunDir * dist,
                            windKm,
                            cloudUniforms.coverage,
                            cloudUniforms.density,
                            cloudShapeTex,
                            cloudWeatherTex,
                            repeatSampler,
                            unusedHeight);
                        lightDepth += lightSigma * stepLen;
                    }
                    let sunLight = lerp(sunLightBottom, sunLightTop, heightFraction);
                    let direct = evaluateCloudSunScatter(lightDepth, cosTheta, sunLight);
                    let ambient = evaluateCloudAmbient(heightFraction, lightDepth, ambientTop, ambientBottom);
                    let stepTransmittance = exp(-sigma * dt);
                    inScatter += transmittance * (1.0 - stepTransmittance) * (direct + ambient);
                    transmittance *= stepTransmittance;
                }
            }
            radiance = clamp(radiance * transmittance + inScatter, 0.0, maxRadiance);
        }
    }

    environmentCube.Store(uint3(id.xy, face), float4(radiance, 1.0));
}
