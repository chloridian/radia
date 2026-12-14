import common;
import atmosphere;

[[vk::binding(0, 0)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(1, 0)]] Texture2D<float4> transmittanceLut;
[[vk::binding(2, 0)]] Texture2D<float4> multiscatterLut;
[[vk::binding(3, 0)]] SamplerState lutSampler;
[[vk::binding(4, 0)]] [format("rgba16f")] WTexture3D<float4> aerialLut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    uint depth;
    aerialLut.GetDimensions(width, height, depth);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(width, height);
    let rayDirection = atmosphereUniforms.reconstructViewRay(uv);
    let sunDirection = safeNormalize(atmosphereUniforms.sunDirection, float3(0.0, 1.0, 0.0));

    let r = clampAtmosphereRadius(bottomRadius + atmosphereUniforms.cameraAltitudeKm);
    let origin = float3(0.0, r, 0.0);

    let tAtmosphere = raySphereIntersectNearest(origin, rayDirection, topRadius);
    let tGround = raySphereIntersectNearest(origin, rayDirection, bottomRadius);
    let tLimit = tGround >= 0.0 ? min(tAtmosphere, tGround) : tAtmosphere;
    if (tAtmosphere <= 0.0 || tLimit <= 0.0)
    {
        for (uint z = 0u; z < depth; z++)
        {
            aerialLut.Store(uint3(id.xy, z), float4(0.0, 0.0, 0.0, 1.0));
        }
        return;
    }

    let cosTheta = dot(rayDirection, sunDirection);
    let phaseRayleigh = rayleighPhase(cosTheta);
    let phaseMie = miePhase(cosTheta);

    var radiance = float3(0.0);
    var throughput = float3(1.0);
    var tPrev = 0.0;

    for (uint z = 0u; z < depth; z++)
    {
        let sliceT = (float(z) + 0.5) / float(depth);
        let sliceDistance = sliceT * sliceT * atmosphereUniforms.aerialMaxDistanceKm;
        let tTarget = min(sliceDistance, tLimit);

        if (tTarget > tPrev)
        {
            let dt = tTarget - tPrev;
            let tMid = 0.5 * (tPrev + tTarget);
            let p = origin + rayDirection * tMid;
            let sampleRadius = length(p);
            let medium = MediumSample.at(sampleRadius - bottomRadius);
            let sampleTransmittance = exp(-medium.extinction * dt);

            let up = p / max(sampleRadius, 1e-6);
            let sunCos = dot(up, sunDirection);
            let sunTransmittance = sampleTransmittanceLut(transmittanceLut, lutSampler, sampleRadius, sunCos);
            let planetHit = raySphereIntersectNearest(p, sunDirection, bottomRadius);
            let sunVisibility = planetHit < 0.0 ? 1.0 : 0.0;
            let multiscatter = sampleMultiscatterLut(multiscatterLut, lutSampler, sampleRadius, sunCos);

            let phaseScattering = medium.scatteringRayleigh * phaseRayleigh + medium.scatteringMie * phaseMie;
            let scattered = sunVisibility * sunTransmittance * phaseScattering + multiscatter * medium.scattering;
            let scatterIntegral = (scattered - scattered * sampleTransmittance) / max(medium.extinction, 1e-7);

            radiance += throughput * scatterIntegral;
            throughput *= sampleTransmittance;
            tPrev = tTarget;
        }

        let scaled = clamp(radiance * atmosphereUniforms.solarIrradiance, 0.0, maxRadiance);
        let meanTransmittance = clamp(dot(throughput, 1.0 / 3.0), 0.0, 1.0);
        aerialLut.Store(uint3(id.xy, z), float4(scaled, meanTransmittance));
    }
}
