import common;
import brdf;

static const uint brdfSamples = 256u;

[[vk::binding(0, 0)]] [format("rgba16f")] WTexture2D<float4> brdfLut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    brdfLut.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let nDotV = max((float(id.x) + 0.5) / float(width), minNDotV);
    let roughness = max((float(id.y) + 0.5) / float(height), minRoughness);
    let alpha = roughness * roughness;
    let alphaSquared = alpha * alpha;

    let v = float3(sqrt(saturate(1.0 - nDotV * nDotV)), 0.0, nDotV);

    var scale = 0.0;
    var bias = 0.0;

    for (uint i = 0u; i < brdfSamples; i++)
    {
        let xi = float2(float(i) / float(brdfSamples), radicalInverse(i));
        let phi = 2.0 * pi * xi.x;
        let cosTheta = sqrt(saturate((1.0 - xi.y) / (1.0 + (alphaSquared - 1.0) * xi.y)));
        let sinTheta = sqrt(saturate(1.0 - cosTheta * cosTheta));
        let h = float3(cos(phi) * sinTheta, sin(phi) * sinTheta, cosTheta);
        let l = normalize(2.0 * dot(v, h) * h - v);

        let nDotL = l.z;
        if (nDotL > 0.0)
        {
            let nDotH = max(h.z, 1e-6);
            let vDotH = max(dot(v, h), 1e-6);
            let visibility = smithVisibility(nDotV, nDotL, alpha);
            let geometryVisibility = 4.0 * visibility * nDotL * vDotH / nDotH;
            let fresnelWeight = pow(1.0 - vDotH, 5.0);
            scale += (1.0 - fresnelWeight) * geometryVisibility;
            bias += fresnelWeight * geometryVisibility;
        }
    }

    let inverseSamples = 1.0 / float(brdfSamples);
    brdfLut.Store(id.xy, float4(scale * inverseSamples, bias * inverseSamples, 0.0, 1.0));
}
