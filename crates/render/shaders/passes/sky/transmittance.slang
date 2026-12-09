import atmosphere;

static const uint transmittanceSteps = 40u;

[[vk::binding(0, 0)]] [format("rgba16f")] WTexture2D<float4> transmittanceLut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    transmittanceLut.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let uv = float2(id.xy) / max(float2(width - 1u, height - 1u), 1.0);
    let params = uvToTransmittanceParams(uv);
    let r = params.x;
    let cosTheta = params.y;
    let sinTheta = sqrt(max(1.0 - cosTheta * cosTheta, 0.0));

    let origin = float3(0.0, r, 0.0);
    let direction = float3(sinTheta, cosTheta, 0.0);
    let tMax = raySphereIntersectNearest(origin, direction, topRadius);
    if (tMax <= 0.0)
    {
        transmittanceLut.Store(id.xy, float4(1.0));
        return;
    }

    var opticalDepth = float3(0.0);
    var tPrevious = 0.0;
    let inverseSteps = 1.0 / float(transmittanceSteps);
    for (uint i = 0u; i < transmittanceSteps; i++)
    {
        let uNext = float(i + 1u) * inverseSteps;
        let tNext = uNext * uNext * tMax;
        let dt = tNext - tPrevious;
        let tMid = tPrevious + dt * 0.5;
        tPrevious = tNext;

        let p = origin + direction * tMid;
        let medium = MediumSample.at(length(p) - bottomRadius);
        opticalDepth += medium.extinction * dt;
    }

    transmittanceLut.Store(id.xy, float4(clamp(exp(-opticalDepth), 0.0, 1.0), 1.0));
}
