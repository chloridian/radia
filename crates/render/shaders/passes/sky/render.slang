import common;
import atmosphere;
import fullscreen;

// Neckel & Labs / Hestroffer & Magnan RGB limb darkening coefficients (650/550/450 nm).
static const float3 limbDarkeningU = float3(0.70, 0.83, 0.96);
static const float limbDarkeningExponent = 0.7;

[[vk::binding(0, 0)]] ConstantBuffer<Frame> frame;
[[vk::binding(0, 1)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 1)]] Texture2D<float4> skyViewLut;
[[vk::binding(2, 1)]] Texture2D<float4> transmittanceLut;
[[vk::binding(3, 1)]] SamplerState skySampler;
[[vk::binding(4, 1)]] Texture2D<float4> environmentEquirect;
[[vk::binding(5, 1)]] SamplerState equirectSampler;

float3 spectralLimbDarkening(float mu)
{
    let clampedMu = max(mu, 1e-4);
    let profile = 1.0 - limbDarkeningU * (1.0 - pow(clampedMu, limbDarkeningExponent));
    let mean = 1.0 - limbDarkeningU * (limbDarkeningExponent / (limbDarkeningExponent + 2.0));
    return profile / mean;
}

float3 evaluateCelestialBody(
    float3 viewDirection,
    float altitudeRadius,
    float3 bodyDirection,
    float angularRadius,
    float3 irradiance)
{
    let cosAngle = dot(viewDirection, bodyDirection);
    let edgeWidth = max(fwidth(cosAngle), 1e-7);
    let origin = float3(0.0, altitudeRadius, 0.0);
    if (raySphereIntersectNearest(origin, viewDirection, bottomRadius) >= 0.0)
    {
        return float3(0.0);
    }

    let transmittance = sampleTransmittanceLut(transmittanceLut, skySampler, altitudeRadius, viewDirection.y);
    var contribution = float3(0.0);

    if (cosAngle > 0.0 && atmosphereUniforms.aureoleIntensity > 0.0)
    {
        let aureolePhase = cornetteShanksPhase(cosAngle, atmosphereUniforms.aureoleG);
        contribution += transmittance * irradiance * (aureolePhase * atmosphereUniforms.aureoleIntensity);
    }

    let cosRadius = cos(angularRadius);
    if (cosAngle > cosRadius - edgeWidth && angularRadius > 0.0)
    {
        let sinAngle = sqrt(max(1.0 - cosAngle * cosAngle, 0.0));
        let sinRadius = max(sin(angularRadius), 1e-6);
        let radial = clamp(sinAngle / sinRadius, 0.0, 1.0);
        let mu = sqrt(max(1.0 - radial * radial, 0.0));
        let limb = spectralLimbDarkening(mu);
        let solidAngle = pi * angularRadius * angularRadius;
        let diskRadiance = (irradiance / max(solidAngle, 1e-10)) * limb;
        let edgeAntialias = smoothstep(cosRadius - edgeWidth, cosRadius + edgeWidth, cosAngle);
        contribution += transmittance * diskRadiance * edgeAntialias;
    }

    return contribution;
}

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
    radiance += evaluateCelestialBody(
        direction,
        r,
        sunDirection,
        atmosphereUniforms.sunAngularRadius,
        atmosphereUniforms.solarIrradiance);

    return float4(clamp(radiance * frame.exposure, 0.0, maxRadiance), 1.0);
}
