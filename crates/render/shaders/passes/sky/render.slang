import common;
import atmosphere;
import fullscreen;

[[vk::binding(0, 0)]] ConstantBuffer<Frame> frame;
[[vk::binding(0, 1)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 1)]] Texture2D<float4> skyViewLut;
[[vk::binding(2, 1)]] Texture2D<float4> transmittanceLut;
[[vk::binding(3, 1)]] SamplerState skySampler;
[[vk::binding(4, 1)]] Texture2D<float4> environmentEquirect;
[[vk::binding(5, 1)]] SamplerState equirectSampler;

[shader("vertex")]
FullscreenOutput vertexMain(uint vertexId : SV_VertexID)
{
    return fullscreenVertex(vertexId);
}

[shader("fragment")]
float4 fragmentMain(FullscreenOutput input) : SV_Target
{
    let direction = atmosphereUniforms.reconstructViewRay(input.uv);
    if (atmosphereUniforms.skyMode == 1u)
    {
        let equirectUv = equirectangularUv(direction, atmosphereUniforms.hdriRotationRadians);
        let radiance = environmentEquirect.SampleLevel(equirectSampler, equirectUv, 0.0).rgb
            * atmosphereUniforms.hdriIntensity;
        return float4(clamp(radiance * frame.exposure, 0.0, maxRadiance), 1.0);
    }

    let r = clampAtmosphereRadius(bottomRadius + atmosphereUniforms.cameraAltitudeKm);
    let directionLocal = float3(
        dot(direction, atmosphereUniforms.skyViewBasisX),
        direction.y,
        dot(direction, atmosphereUniforms.skyViewBasisZ));
    let skyUv = fromUnitToSubUvs(skyViewDirToUv(r, directionLocal), skyViewDims);
    var radiance = skyViewLut.SampleLevel(skySampler, skyUv, 0.0).rgb;

    let sunDirection = safeNormalize(atmosphereUniforms.sunDirection, float3(0.0, 1.0, 0.0));
    let cosAngle = dot(direction, sunDirection);
    let cosRadius = cos(atmosphereUniforms.sunAngularRadius);
    let edgeWidth = max(fwidth(cosAngle), 1e-7);

    if (cosAngle > cosRadius - edgeWidth)
    {
        let origin = float3(0.0, r, 0.0);
        if (raySphereIntersectNearest(origin, direction, bottomRadius) < 0.0)
        {
            let transmittance = sampleTransmittanceLut(transmittanceLut, skySampler, r, direction.y);
            let sinAngle = sqrt(max(1.0 - cosAngle * cosAngle, 0.0));
            let sinRadius = max(sin(atmosphereUniforms.sunAngularRadius), 1e-6);
            let radial = clamp(sinAngle / sinRadius, 0.0, 1.0);
            let mu = sqrt(max(1.0 - radial * radial, 0.0));
            let limb = 0.5 + 0.75 * mu;
            let solidAngle = pi * atmosphereUniforms.sunAngularRadius * atmosphereUniforms.sunAngularRadius;
            let diskRadiance = (atmosphereUniforms.solarIrradiance / max(solidAngle, 1e-10)) * limb;
            let edgeAntialias = smoothstep(cosRadius - edgeWidth, cosRadius + edgeWidth, cosAngle);
            radiance += transmittance * diskRadiance * edgeAntialias;
        }
    }

    return float4(clamp(radiance * frame.exposure, 0.0, maxRadiance), 1.0);
}
