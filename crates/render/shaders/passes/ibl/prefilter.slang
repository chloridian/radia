import common;
import atmosphere;

static const uint prefilterSamples = 64u;

struct PrefilterParams
{
    float roughness;
    uint mipSize;
}

[[vk::binding(0, 0)]] ConstantBuffer<PrefilterParams> params;
[[vk::binding(1, 0)]] TextureCube<float4> sourceEnvironment;
[[vk::binding(2, 0)]] SamplerState environmentSampler;
[[vk::binding(3, 0)]] [format("rgba16f")] WTexture2DArray<float4> destinationMip;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.mipSize || id.y >= params.mipSize || id.z >= 6u)
    {
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float(params.mipSize) * 2.0 - 1.0;
    let n = cubeFaceDirection(id.z, uv);
    let v = n;
    let up = abs(n.z) < 0.999 ? float3(0.0, 0.0, 1.0) : float3(1.0, 0.0, 0.0);
    let tangent = normalize(cross(up, n));
    let bitangent = cross(n, tangent);

    let alpha = params.roughness * params.roughness;
    let alphaSquared = alpha * alpha;

    uint srcWidth;
    uint srcHeight;
    uint srcLevels;
    sourceEnvironment.GetDimensions(0, srcWidth, srcHeight, srcLevels);
    let saTexel = 4.0 * pi / (6.0 * float(srcWidth * srcWidth));
    let maxMipLevel = float(max(srcLevels, 1u) - 1u);

    var prefiltered = float3(0.0);
    var totalWeight = 0.0;

    for (uint i = 0u; i < prefilterSamples; i++)
    {
        let xi = float2(float(i) / float(prefilterSamples), radicalInverse(i));
        let phi = 2.0 * pi * xi.x;
        let cosTheta = sqrt(saturate((1.0 - xi.y) / (1.0 + (alphaSquared - 1.0) * xi.y)));
        let sinTheta = sqrt(saturate(1.0 - cosTheta * cosTheta));
        let hTangent = float3(cos(phi) * sinTheta, sin(phi) * sinTheta, cosTheta);
        let h = normalize(tangent * hTangent.x + bitangent * hTangent.y + n * hTangent.z);
        let l = normalize(2.0 * dot(v, h) * h - v);

        let nDotL = dot(n, l);
        if (nDotL > 0.0)
        {
            let nDotH = saturate(cosTheta);
            let denom = nDotH * nDotH * (alphaSquared - 1.0) + 1.0;
            let d = alphaSquared / max(pi * denom * denom, 1e-6);
            let pdf = max(d * 0.25, 1e-6);
            let saSample = 1.0 / (float(prefilterSamples) * pdf);
            let mipLevel = params.roughness == 0.0
                ? 0.0
                : clamp(0.5 * log2(saSample / saTexel), 0.0, maxMipLevel);
            let sampleRadiance = sourceEnvironment.SampleLevel(environmentSampler, l, mipLevel).rgb;
            prefiltered += sampleRadiance * nDotL;
            totalWeight += nDotL;
        }
    }

    let fallback = sourceEnvironment.SampleLevel(environmentSampler, n, 0.0).rgb;
    let color = clamp(totalWeight > 1e-6 ? prefiltered / totalWeight : fallback, 0.0, maxRadiance);
    destinationMip.Store(id, float4(color, 1.0));
}
