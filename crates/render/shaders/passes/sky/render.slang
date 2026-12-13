import common;
import atmosphere;
import fullscreen;

static const float3 limbDarkeningU = float3(0.70, 0.83, 0.96);
static const float limbDarkeningExponent = 0.7;
static const float sunDiscPeakWorldRadiance = 1.25e6;
static const float3 sunDiscWarmTint = float3(1.0, 0.97, 0.91);
static const float innerCoronaScale = 0.0034;
static const float3 innerCoronaTint = float3(1.0, 0.95, 0.87);
static const float broadAureoleG = 0.85;
static const float broadAureoleScale = 0.034;
static const float3 broadAureoleTint = float3(1.0, 0.97, 0.91);
static const float aureoleForwardFadeEnd = 0.35;
static const float aureoleHorizonFadeStart = -0.04;
static const float aureoleHorizonFadeEnd = 0.06;
static const float3 unlitDiscRadiance = float3(0.42, 0.43, 0.46);
static const uint maxCelestialBodies = 4u;

[[vk::binding(0, 0)]] ConstantBuffer<Frame> frame;
[[vk::binding(0, 1)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 1)]] Texture2D<float4> skyViewLut;
[[vk::binding(2, 1)]] Texture2D<float4> transmittanceLut;
[[vk::binding(3, 1)]] SamplerState skySampler;
[[vk::binding(4, 1)]] Texture2D<float4> environmentEquirect;
[[vk::binding(5, 1)]] SamplerState equirectSampler;
[[vk::binding(6, 1)]] Texture2D<float4> cloudHistory;
[[vk::binding(7, 1)]] SamplerState cloudSampler;

float3 spectralLimbDarkening(float mu)
{
    let clampedMu = max(mu, 1e-4);
    let profile = 1.0 - limbDarkeningU * (1.0 - pow(clampedMu, limbDarkeningExponent));
    let mean = 1.0 - limbDarkeningU * (limbDarkeningExponent / (limbDarkeningExponent + 2.0));
    return profile / mean;
}

float3 softCapRadiance(float3 color, float peakLimit)
{
    let maxChannel = max(color.r, max(color.g, color.b));
    if (maxChannel <= 1e-6)
    {
        return float3(0.0);
    }
    return color * (peakLimit / (peakLimit + maxChannel));
}

float3 evaluateCelestialBody(
    float3 viewDirection,
    float altitudeRadius,
    float3 bodyDirection,
    float angularRadius,
    float3 irradiance,
    bool lit,
    float exposure)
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

    if (lit && cosAngle > 0.0 && atmosphereUniforms.aureoleIntensity > 0.0)
    {
        let forwardFade = smoothstep(0.0, aureoleForwardFadeEnd, cosAngle);
        let horizonFade = smoothstep(aureoleHorizonFadeStart, aureoleHorizonFadeEnd, bodyDirection.y);
        let fade = forwardFade * horizonFade;
        if (fade > 0.0)
        {
            let exposedLight = transmittance * irradiance * exposure;
            let innerPhase = cornetteShanksPhase(cosAngle, atmosphereUniforms.aureoleG);
            let broadPhase = cornetteShanksPhase(cosAngle, broadAureoleG);
            let corona = innerCoronaTint * (innerPhase * innerCoronaScale);
            let broad = broadAureoleTint * (broadPhase * broadAureoleScale);
            contribution += exposedLight * (corona + broad) * (atmosphereUniforms.aureoleIntensity * fade);
        }
    }

    let cosRadius = cos(angularRadius);
    if (cosAngle > cosRadius - edgeWidth && angularRadius > 0.0)
    {
        let sinAngle = sqrt(max(1.0 - cosAngle * cosAngle, 0.0));
        let sinRadius = max(sin(angularRadius), 1e-6);
        let radial = clamp(sinAngle / sinRadius, 0.0, 1.0);
        let mu = sqrt(max(1.0 - radial * radial, 0.0));
        let edgeAntialias = smoothstep(cosRadius - edgeWidth, cosRadius + edgeWidth, cosAngle);
        if (lit)
        {
            let limb = spectralLimbDarkening(mu);
            let solidAngle = pi * angularRadius * angularRadius;
            let worldDisc = transmittance * (irradiance / max(solidAngle, 1e-10));
            let cappedDisc = softCapRadiance(worldDisc, sunDiscPeakWorldRadiance) * exposure;
            contribution += cappedDisc * limb * sunDiscWarmTint * edgeAntialias;
        }
        else
        {
            let shading = 0.72 + 0.28 * mu;
            contribution += transmittance * unlitDiscRadiance * shading * edgeAntialias;
        }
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
    var exposed = skyViewLut.SampleLevel(skySampler, skyUv, 0.0).rgb * frame.exposure;
    if (direction.y < 0.025)
    {
        let horizLen = max(length(directionLocal.xz), 1e-5);
        let horizonDir = float3(
            directionLocal.x / horizLen * 0.99995,
            0.01,
            directionLocal.z / horizLen * 0.99995);
        let horizonUv = fromUnitToSubUvs(skyViewDirToUv(r, horizonDir), skyViewDims);
        let horizonColor = skyViewLut.SampleLevel(skySampler, horizonUv, 0.0).rgb * frame.exposure;
        let nadirFade = smoothstep(0.0, 0.55, max(-direction.y, 0.0));
        let deepGround = horizonColor * float3(0.56, 0.60, 0.68);
        let groundColor = lerp(horizonColor, deepGround, nadirFade);
        let skyBlend = smoothstep(0.0, 0.025, direction.y);
        exposed = lerp(groundColor, exposed, skyBlend);
    }

    let bodyCount = min(atmosphereUniforms.celestialBodyCount, maxCelestialBodies);
    for (uint i = 0u; i < bodyCount; i++)
    {
        let body = atmosphereUniforms.celestialBodies[i];
        let bodyDir = safeNormalize(body.direction, float3(0.0, 1.0, 0.0));
        exposed += evaluateCelestialBody(
            direction,
            r,
            bodyDir,
            body.angularRadius,
            body.irradiance,
            body.lit != 0u,
            frame.exposure);
    }

    let cloud = cloudHistory.SampleLevel(cloudSampler, input.uv, 0.0);
    exposed = exposed * cloud.a + cloud.rgb * frame.exposure;

    return float4(clamp(exposed, 0.0, maxRadiance), 1.0);
}
