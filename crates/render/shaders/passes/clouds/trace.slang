import common;
import atmosphere;
import clouds;
import noise;

static const float lightStepDistancesKm[6] = {
    0.06,
    0.14,
    0.28,
    0.55,
    1.05,
    1.80,
};

[[vk::binding(0, 0)]] ConstantBuffer<CloudUniforms> cloudUniforms;
[[vk::binding(1, 0)]] Texture3D<float4> shapeTex;
[[vk::binding(2, 0)]] Texture3D<float4> detailTex;
[[vk::binding(3, 0)]] Texture2D<float4> weatherTex;
[[vk::binding(4, 0)]] Texture2D<float4> transmittanceLut;
[[vk::binding(5, 0)]] Texture2D<float4> skyViewLut;
[[vk::binding(6, 0)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(7, 0)]] DepthTexture2D depthTexture;
[[vk::binding(8, 0)]] Texture3D<float> stbnScalarTex;
[[vk::binding(9, 0)]] SamplerState repeatSampler;
[[vk::binding(10, 0)]] SamplerState clampSampler;
[[vk::binding(11, 0)]] [format("rgba16f")] WTexture2D<float4> traceOut;

float marchLightOpticalDepth(
    float3 samplePosKm,
    float3 sunDir,
    float3 windKm,
    float coverage,
    float densityScale)
{
    var opticalDepth = 0.0;
    var prevDist = 0.0;
    [unroll]
    for (int i = 0; i < 6; i++)
    {
        let dist = lightStepDistancesKm[i];
        let stepLen = dist - prevDist;
        prevDist = dist;
        let p = samplePosKm + sunDir * dist;
        float unusedHeight;
        let sigma = sampleCloudDensity(
            p,
            windKm,
            coverage,
            densityScale,
            shapeTex,
            detailTex,
            weatherTex,
            repeatSampler,
            i < 2,
            unusedHeight);
        opticalDepth += sigma * stepLen;
    }
    float farHeight;
    let sigmaFar = sampleCloudDensity(
        samplePosKm + sunDir * 4.2,
        windKm,
        coverage,
        densityScale,
        shapeTex,
        detailTex,
        weatherTex,
        repeatSampler,
        false,
        farHeight);
    opticalDepth += sigmaFar * (2.4 * 0.65);
    return opticalDepth;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= cloudUniforms.traceSize.x || id.y >= cloudUniforms.traceSize.y)
    {
        return;
    }

    let fullBase = id.xy * 2u;
    let maxFull = int2(cloudUniforms.fullSize) - 1;
    let d00 = depthTexture.Load(int3(min(int2(fullBase + uint2(0u, 0u)), maxFull), 0));
    let d10 = depthTexture.Load(int3(min(int2(fullBase + uint2(1u, 0u)), maxFull), 0));
    let d01 = depthTexture.Load(int3(min(int2(fullBase + uint2(0u, 1u)), maxFull), 0));
    let d11 = depthTexture.Load(int3(min(int2(fullBase + uint2(1u, 1u)), maxFull), 0));
    if (min(min(d00, d10), min(d01, d11)) > 0.0)
    {
        traceOut.Store(id.xy, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(cloudUniforms.traceSize);
    let rayDir = cloudUniforms.reconstructViewRay(uv);
    let originKm = float3(
        cloudUniforms.cameraPosition.x * 0.001,
        bottomRadius + cloudUniforms.cameraAltitudeKm,
        cloudUniforms.cameraPosition.z * 0.001);

    float tStart;
    float tEnd;
    if (!intersectCloudShell(originKm, rayDir, tStart, tEnd))
    {
        traceOut.Store(id.xy, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }

    let marchLen = tEnd - tStart;
    let baseStep = marchLen / 48.0;
    let jitter = stbnScalar(stbnScalarTex, int2(id.xy), cloudUniforms.frameIndex);
    var t = tStart + jitter * baseStep;

    let windKm = cloudUniforms.windOffset * 0.001;
    let sunDir = safeNormalize(cloudUniforms.sunDirection, float3(0.0, 1.0, 0.0));
    let cosTheta = dot(rayDir, sunDir);
    let sunLightBottom = sampleCloudSunLight(
        transmittanceLut,
        clampSampler,
        cloudBottomRadius,
        sunDir,
        cloudUniforms.solarIrradiance,
        -0.025,
        0.035);
    let sunLightTop = sampleCloudSunLight(
        transmittanceLut,
        clampSampler,
        cloudTopRadius,
        sunDir,
        cloudUniforms.solarIrradiance,
        -0.055,
        0.02);
    let rAtmo = clampAtmosphereRadius(bottomRadius + atmosphereUniforms.cameraAltitudeKm);
    let zenithUv = fromUnitToSubUvs(skyViewDirToUv(rAtmo, float3(0.0, 1.0, 0.0)), skyViewDims);
    let horizonUv = fromUnitToSubUvs(skyViewDirToUv(rAtmo, float3(0.995, 0.1, 0.0)), skyViewDims);
    let ambientTop = skyViewLut.SampleLevel(clampSampler, zenithUv, 0.0).rgb;
    let ambientBottom = skyViewLut.SampleLevel(clampSampler, horizonUv, 0.0).rgb;

    var inScatter = float3(0.0);
    var transmittance = 1.0;
    var weightedDist = 0.0;
    var weightSum = 0.0;

    for (int step = 0; step < 48; step++)
    {
        if (t >= tEnd || transmittance < 0.01)
        {
            break;
        }
        let dt = min(baseStep, tEnd - t);
        let sampleT = t + 0.5 * dt;
        let samplePos = originKm + rayDir * sampleT;
        let useDetail = sampleT < 26.0;

        float heightFraction;
        let sigma = sampleCloudDensity(
            samplePos,
            windKm,
            cloudUniforms.coverage,
            cloudUniforms.density,
            shapeTex,
            detailTex,
            weatherTex,
            repeatSampler,
            useDetail,
            heightFraction);

        if (sigma > 1e-4)
        {
            let lightDepth = marchLightOpticalDepth(
                samplePos,
                sunDir,
                windKm,
                cloudUniforms.coverage,
                cloudUniforms.density);
            let sunLight = lerp(sunLightBottom, sunLightTop, heightFraction);
            let direct = evaluateCloudSunScatter(lightDepth, cosTheta, sunLight);
            let ambient = evaluateCloudAmbient(heightFraction, lightDepth, ambientTop, ambientBottom);
            let stepTransmittance = exp(-sigma * dt);
            let stepWeight = transmittance * (1.0 - stepTransmittance);
            inScatter += stepWeight * (direct + ambient);
            weightedDist += stepWeight * sampleT;
            weightSum += stepWeight;
            transmittance *= stepTransmittance;
        }

        t += dt;
    }

    if (transmittance < 0.01)
    {
        transmittance = 0.0;
    }

    if (transmittance < 0.999)
    {
        let avgDistKm = weightSum > 1e-5 ? (weightedDist / weightSum) : tStart;
        let distanceFade = smoothstep(105.0, 28.0, avgDistKm);
        let effectiveTransmittance = lerp(1.0, transmittance, distanceFade);
        let aerialFade = saturate(1.0 - exp(-avgDistKm * 0.026));
        let r = clampAtmosphereRadius(bottomRadius + atmosphereUniforms.cameraAltitudeKm);
        let dirLocal = float3(
            dot(rayDir, atmosphereUniforms.skyViewBasisX),
            rayDir.y,
            dot(rayDir, atmosphereUniforms.skyViewBasisZ));
        let skyUv = fromUnitToSubUvs(skyViewDirToUv(r, dirLocal), skyViewDims);
        let skyColor = skyViewLut.SampleLevel(clampSampler, skyUv, 0.0).rgb;
        let opacity = 1.0 - effectiveTransmittance;
        inScatter = lerp(inScatter * distanceFade, skyColor * opacity, aerialFade);
        transmittance = effectiveTransmittance;
    }

    if (transmittance > 0.01)
    {
        let cirrus = evaluateCirrusLayer(
            originKm,
            rayDir,
            sunDir,
            cloudUniforms.solarIrradiance,
            windKm,
            cloudUniforms.coverage,
            ambientTop,
            weatherTex,
            transmittanceLut,
            repeatSampler,
            clampSampler);
        inScatter += transmittance * cirrus.rgb;
        transmittance *= cirrus.a;
    }

    traceOut.Store(id.xy, float4(clamp(inScatter, 0.0, maxRadiance), saturate(transmittance)));
}
