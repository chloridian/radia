import common;
import atmosphere;

static const uint multiscatterDirections = 64u;
static const uint multiscatterSteps = 20u;
static const float goldenAngle = 2.399963229728653;

[[vk::binding(0, 0)]] Texture2D<float4> transmittanceLut;
[[vk::binding(1, 0)]] SamplerState lutSampler;
[[vk::binding(2, 0)]] [format("rgba16f")] WTexture2D<float4> multiscatterLut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    multiscatterLut.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let uv = float2(id.xy) / max(float2(width - 1u, height - 1u), 1.0);
    let cosSunZenith = uv.x * 2.0 - 1.0;
    let sinSunZenith = sqrt(max(1.0 - cosSunZenith * cosSunZenith, 0.0));
    let sunDirection = float3(sinSunZenith, cosSunZenith, 0.0);

    let r = clampAtmosphereRadius(bottomRadius + uv.y * (topRadius - bottomRadius));
    let origin = float3(0.0, r, 0.0);

    var radianceSum = float3(0.0);
    var multiscatterSum = float3(0.0);
    let isotropicPhase = 1.0 / (4.0 * pi);
    let inverseDirections = 1.0 / float(multiscatterDirections);
    let inverseSteps = 1.0 / float(multiscatterSteps);

    for (uint d = 0u; d < multiscatterDirections; d++)
    {
        let z = 1.0 - (2.0 * (float(d) + 0.5)) * inverseDirections;
        let ring = sqrt(max(1.0 - z * z, 0.0));
        let phi = goldenAngle * float(d);
        let rayDirection = float3(cos(phi) * ring, z, sin(phi) * ring);

        let tAtmosphere = raySphereIntersectNearest(origin, rayDirection, topRadius);
        if (tAtmosphere <= 0.0)
        {
            continue;
        }
        let tGround = raySphereIntersectNearest(origin, rayDirection, bottomRadius);
        let tMax = tGround >= 0.0 ? min(tAtmosphere, tGround) : tAtmosphere;
        let dt = tMax * inverseSteps;

        var throughput = float3(1.0);
        var rayRadiance = float3(0.0);
        var rayMultiscatter = float3(0.0);

        for (uint s = 0u; s < multiscatterSteps; s++)
        {
            let t = (float(s) + 0.3) * dt;
            let p = origin + rayDirection * t;
            let sampleRadius = length(p);
            let medium = MediumSample.at(sampleRadius - bottomRadius);
            let sampleTransmittance = exp(-medium.extinction * dt);
            let inverseExtinction = 1.0 / max(medium.extinction, 1e-7);

            let multiscatterIntegral =
                (medium.scattering - medium.scattering * sampleTransmittance) * inverseExtinction;
            rayMultiscatter += throughput * multiscatterIntegral;

            let up = p / max(sampleRadius, 1e-6);
            let sunCos = dot(up, sunDirection);
            let planetHit = raySphereIntersectNearest(p, sunDirection, bottomRadius);
            if (planetHit < 0.0)
            {
                let sunTransmittance = sampleTransmittanceLut(transmittanceLut, lutSampler, sampleRadius, sunCos);
                let scattered = sunTransmittance * medium.scattering * isotropicPhase;
                let scatterIntegral = (scattered - scattered * sampleTransmittance) * inverseExtinction;
                rayRadiance += throughput * scatterIntegral;
            }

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
            rayRadiance += throughput * groundSunTransmittance * nDotL * (groundAlbedo / pi);
        }

        radianceSum += rayRadiance;
        multiscatterSum += rayMultiscatter;
    }

    let secondOrder = radianceSum * inverseDirections;
    let multiscatter = multiscatterSum * inverseDirections;
    let psiMs = clamp(secondOrder / max(1.0 - multiscatter, 1e-4), 0.0, maxRadiance);
    multiscatterLut.Store(id.xy, float4(psiMs, 1.0));
}
