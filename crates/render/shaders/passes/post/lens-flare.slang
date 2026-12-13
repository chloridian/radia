import common;
import fullscreen;

static const float occlusionRadiusPixels = 6.0;
static const float skyDepthThreshold = 1e-6;
static const float2 occlusionOffsets[9] = {
    float2(0.0, 0.0),
    float2(1.0, 0.0),
    float2(-1.0, 0.0),
    float2(0.0, 1.0),
    float2(0.0, -1.0),
    float2(0.70710678, 0.70710678),
    float2(-0.70710678, 0.70710678),
    float2(0.70710678, -0.70710678),
    float2(-0.70710678, -0.70710678),
};

struct LensFlareParams
{
    float3 sunColor;
    float sunVisibility;
    float2 sunScreenUv;
    float aspect;
    float intensity;
    uint2 depthSize;
}

[[vk::binding(0, 0)]] ConstantBuffer<LensFlareParams> params;
[[vk::binding(1, 0)]] DepthTexture2D sceneDepth;

float sampleSunOcclusion()
{
    let dims = float2(params.depthSize);
    let maxCoord = int2(params.depthSize) - int2(1, 1);
    let centerPixel = params.sunScreenUv * dims;
    var visible = 0.0;
    for (uint i = 0u; i < 9u; i++)
    {
        let samplePixel = centerPixel + occlusionOffsets[i] * occlusionRadiusPixels;
        if (any(samplePixel < float2(0.0)) || any(samplePixel >= dims))
        {
            continue;
        }
        let coord = clamp(int2(samplePixel), int2(0, 0), maxCoord);
        let depth = sceneDepth.Load(int3(coord, 0));
        visible += depth <= skyDepthThreshold ? 1.0 : 0.0;
    }
    return visible * (1.0 / 9.0);
}

float apertureDistance(float2 offset)
{
    let p = abs(offset);
    let hex = max(dot(p, float2(0.8660254, 0.5)), p.y);
    return lerp(length(offset), hex, 0.55);
}

float3 bokehGhost(
    float2 uv,
    float2 center,
    float2 aspectScale,
    float radius,
    float ringWeight,
    float3 tint)
{
    let d = apertureDistance((uv - center) * aspectScale) / max(radius, 1e-4);
    let body = smoothstep(1.0, 0.15, d);
    let rim = exp(-pow((d - 0.82) * 5.5, 2.0)) * ringWeight;
    let falloff = body * body * 0.35 + rim;
    return tint * falloff;
}

float3 starburst(float2 uv, float2 sunUv, float2 aspectScale)
{
    let delta = (uv - sunUv) * aspectScale;
    let dist = length(delta);
    let angle = atan2(delta.y, delta.x);
    let glint = exp(-dist * 24.0) * 0.32;
    let primaryRays = pow(abs(cos(angle * 3.0)), 24.0) * exp(-dist * 7.0) * 0.22;
    let secondaryRays = pow(abs(cos(angle * 3.0 + 0.5235988)), 32.0) * exp(-dist * 11.0) * 0.08;
    return float3(1.0, 0.94, 0.84) * (glint + primaryRays + secondaryRays);
}

float3 chromaticHalo(float2 uv, float2 sunUv, float2 aspectScale)
{
    let toCenter = float2(0.5) - sunUv;
    let haloCenter = float2(0.5) + toCenter * 0.2;
    let delta = (uv - haloCenter) * aspectScale;
    let dist = length(delta);
    let antiSolarDir = toCenter * aspectScale;
    let antiLen = length(antiSolarDir);
    let directional = antiLen > 1e-5
        ? smoothstep(-0.35, 0.85, dot(delta / max(dist, 1e-5), antiSolarDir / antiLen))
        : 0.5;
    let ringR = exp(-pow((dist - 0.39) * 32.0, 2.0));
    let ringG = exp(-pow((dist - 0.38) * 32.0, 2.0));
    let ringB = exp(-pow((dist - 0.37) * 32.0, 2.0));
    return float3(ringR, ringG, ringB) * (0.055 * directional);
}

[shader("vertex")]
FullscreenOutput vertexMain(uint vertexId : SV_VertexID)
{
    return fullscreenVertex(vertexId);
}

[shader("fragment")]
float4 fragmentMain(FullscreenOutput input) : SV_Target
{
    if (params.sunVisibility <= 0.0 || params.intensity <= 0.0)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    let occlusion = sampleSunOcclusion();
    if (occlusion <= 0.0)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    let uv = input.uv;
    let aspectScale = float2(params.aspect, 1.0);
    let sunUv = params.sunScreenUv;
    let axis = float2(0.5) - sunUv;

    var flare = starburst(uv, sunUv, aspectScale);
    flare += bokehGhost(uv, sunUv + axis * 0.45, aspectScale, 0.032, 0.35, float3(1.0, 0.84, 0.62)) * 0.20;
    flare += bokehGhost(uv, sunUv + axis * 0.85, aspectScale, 0.055, 0.45, float3(0.68, 0.86, 1.0)) * 0.14;
    flare += bokehGhost(uv, sunUv + axis * 1.35, aspectScale, 0.024, 0.30, float3(1.0, 0.90, 0.72)) * 0.18;
    flare += bokehGhost(uv, sunUv + axis * 1.75, aspectScale, 0.075, 0.55, float3(0.62, 0.84, 0.96)) * 0.11;
    flare += bokehGhost(uv, sunUv + axis * 2.25, aspectScale, 0.042, 0.40, float3(0.76, 0.72, 0.98)) * 0.10;
    flare += chromaticHalo(uv, sunUv, aspectScale);

    let edgeDist = max(abs(uv.x - 0.5), abs(uv.y - 0.5));
    let vignette = smoothstep(0.54, 0.32, edgeDist);
    let scaled = flare * params.sunColor * (occlusion * params.sunVisibility * params.intensity * vignette);
    return float4(max(scaled, 0.0), 1.0);
}
