import common;
import fullscreen;

static const uint maxLensFlareGhosts = 8u;

struct LensFlareParams
{
    float2 texelSize;
    float ghostDispersal;
    float haloWidth;
    float chromaticDistortion;
    uint ghostCount;
}

[[vk::binding(0, 0)]] ConstantBuffer<LensFlareParams> params;
[[vk::binding(1, 0)]] Texture2D<float4> source;
[[vk::binding(2, 0)]] SamplerState linearSampler;

float3 sampleDistorted(float2 uv, float2 direction, float3 distortion)
{
    if (any(uv < float2(0.0)) || any(uv > float2(1.0)))
    {
        return float3(0.0);
    }
    let uvR = clamp(uv + direction * distortion.r, float2(0.0), float2(1.0));
    let uvG = clamp(uv + direction * distortion.g, float2(0.0), float2(1.0));
    let uvB = clamp(uv + direction * distortion.b, float2(0.0), float2(1.0));
    let r = source.SampleLevel(linearSampler, uvR, 0.0).r;
    let g = source.SampleLevel(linearSampler, uvG, 0.0).g;
    let b = source.SampleLevel(linearSampler, uvB, 0.0).b;
    return max(float3(r, g, b), 0.0);
}

[shader("vertex")]
FullscreenOutput vertexMain(uint vertexId : SV_VertexID)
{
    return fullscreenVertex(vertexId);
}

[shader("fragment")]
float4 fragmentMain(FullscreenOutput input) : SV_Target
{
    let flippedUv = float2(1.0) - input.uv;
    let toCenter = float2(0.5) - flippedUv;
    let ghostVec = toCenter * params.ghostDispersal;
    let toCenterLen = length(toCenter);
    let direction = toCenterLen > 1e-6 ? toCenter / toCenterLen : float2(1.0, 0.0);
    let maxDist = length(float2(0.5));
    let distortion = float3(
        -params.texelSize.x * params.chromaticDistortion,
        0.0,
        params.texelSize.x * params.chromaticDistortion);

    var result = float3(0.0);
    let count = min(params.ghostCount, maxLensFlareGhosts);
    for (uint i = 0u; i < count; i++)
    {
        let offset = flippedUv + ghostVec * float(i + 1u);
        let dist = length(float2(0.5) - offset) / maxDist;
        let weight = pow(saturate(1.0 - dist), 6.0);
        result += sampleDistorted(offset, direction, distortion) * weight;
    }

    let haloVec = direction * params.haloWidth;
    let haloUv = flippedUv + haloVec;
    let haloDist = length(float2(0.5) - haloUv) / maxDist;
    let haloWeight = pow(saturate(1.0 - haloDist), 5.0);
    result += sampleDistorted(haloUv, direction, distortion) * (haloWeight * 0.5);

    let vignetteDist = length(input.uv - float2(0.5)) / maxDist;
    let vignette = smoothstep(1.0, 0.2, vignetteDist);
    return float4(result * vignette, 1.0);
}
