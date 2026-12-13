import common;
import atmosphere;

static const uint skyViewSteps = 32u;
static const float sunHorizonPenumbra = 0.015;

[[vk::binding(0, 0)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 0)]] Texture2D<float4> transmittanceLut;
[[vk::binding(2, 0)]] Texture2D<float4> multiscatterLut;
[[vk::binding(3, 0)]] SamplerState lutSampler;
[[vk::binding(4, 0)]] [format("rgba16f")] WTexture2D<float4> skyViewLut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    skyViewLut.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let uv = float2(id.xy) / max(float2(width - 1u, height - 1u), 1.0);
    let r = clampAtmosphereRadius(bottomRadius + atmosphereUniforms.cameraAltitudeKm);
    let origin = float3(0.0, r, 0.0);
    let rayDirection = skyViewUvToDir(r, uv);

    let sunY = clamp(atmosphereUniforms.sunDirection.y, -1.0, 1.0);
    let sunDirection = float3(sqrt(max(1.0 - sunY * sunY, 0.0)), sunY, 0.0);

    let tAtmosphere = raySphereIntersectNearest(origin, rayDirection, topRadius);
    if (tAtmosphere <= 0.0)
    {
        skyViewLut.Store(id.xy, float4(0.0, 0.0, 0.0, 1.0));
        return;
    }
    let tGround = raySphereIntersectNearest(origin, rayDirection, bottomRadius);
    let tMax = tGround >= 0.0 ? min(tAtmosphere, tGround) : tAtmosphere;

    let cosTheta = dot(rayDirection, sunDirection);
    let phaseRayleigh = rayleighPhase(cosTheta);
    let phaseMie = miePhase(cosTheta);

    var radiance = float3(0.0);
    var throughput = float3(1.0);
    var tPrevious = 0.0;
    let inverseSteps = 1.0 / float(skyViewSteps);

    for (uint i = 0u; i < skyViewSteps; i++)
    {
        let uNext = float(i + 1u) * inverseSteps;
        let tNext = uNext * uNext * tMax;
        let dt = tNext - tPrevious;
        let tMid = tPrevious + dt * 0.3;
        tPrevious = tNext;

        let p = origin + rayDirection * tMid;
        let sampleRadius = length(p);
        let medium = MediumSample.at(sampleRadius - bottomRadius);
        let sampleTransmittance = exp(-medium.extinction * dt);

        let up = p / max(sampleRadius, 1e-6);
        let sunCos = dot(up, sunDirection);
        let sunTransmittance = sampleTransmittanceLut(transmittanceLut, lutSampler, sampleRadius, sunCos);
        let horizonCos = -sqrt(max(sampleRadius * sampleRadius - bottomRadius * bottomRadius, 0.0))
            / max(sampleRadius, 1e-6);
        let sunVisibility = smoothstep(horizonCos - sunHorizonPenumbra, horizonCos + sunHorizonPenumbra, sunCos);
        let multiscatter = sampleMultiscatterLut(multiscatterLut, lutSampler, sampleRadius, sunCos);

        let phaseScattering = medium.scatteringRayleigh * phaseRayleigh + medium.scatteringMie * phaseMie;
        let scattered = sunVisibility * sunTransmittance * phaseScattering + multiscatter * medium.scattering;
        let scatterIntegral = (scattered - scattered * sampleTransmittance) / max(medium.extinction, 1e-7);

        radiance += throughput * scatterIntegral;
        throughput *= sampleTransmittance;
    }

    if (tGround >= 0.0)
    {
        let groundPosition = origin + rayDirection * tMax;
        let groundUp = safeNormalize(groundPosition, float3(0.0, 1.0, 0.0));
        let nDotL = max(dot(groundUp, sunDirection), 0.0);
        let groundSunTransmittance = sampleTransmittanceLut(
            transmittanceLut,
            lutSampler,
            bottomRadius + atmoRadiusEps,
            nDotL);
        radiance += throughput * groundSunTransmittance * nDotL * (groundAlbedo / pi);
    }

    let scaled = clamp(radiance * atmosphereUniforms.solarIrradiance, 0.0, maxRadiance);
    skyViewLut.Store(id.xy, float4(scaled, 1.0));
}
