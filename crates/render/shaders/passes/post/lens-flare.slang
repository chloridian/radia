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
[[vk::binding(2, 0)]] Texture2D<float4> cloudHistory;
[[vk::binding(3, 0)]] SamplerState cloudSampler;

float sampleSunOcclusion()
{
    let dims = float2(params.depthSize);
    let maxCoord = int2(params.depthSize) - int2(1, 1);
    let centerPixel = params.sunScreenUv * dims;
    var visible = 0.0;
    var sampled = 0.0;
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
        sampled += 1.0;
    }
    let cloudTransmittance = cloudHistory.SampleLevel(
        cloudSampler,
        clamp(params.sunScreenUv, float2(0.0), float2(1.0)),
        0.0).a;
    if (sampled <= 0.0)
    {
        return cloudTransmittance;
    }
    return (visible / sampled) * cloudTransmittance;
}

float apertureDistance(float2 offset)
{
    let p = abs(offset);
    let hex = max(dot(p, float2(0.8660254, 0.5)), p.y);
    return lerp(length(offset), hex, 0.72);
}

float3 pinpointGhost(float2 uv, float2 center, float2 aspectScale, float radius, float3 tint)
{
    let d = length((uv - center) * aspectScale) / max(radius, 1e-4);
    let core = exp(-d * d * 4.5);
    let soft = exp(-d * 2.2) * 0.2;
    return tint * (core + soft);
}

float3 softDiscGhost(float2 uv, float2 center, float2 aspectScale, float radius, float3 tint)
{
    let d = length((uv - center) * aspectScale) / max(radius, 1e-4);
    let body = smoothstep(1.0, 0.08, d);
    let rim = exp(-pow((d - 0.88) * 9.0, 2.0)) * 0.25;
    return tint * (body * body * 0.45 + rim);
}

float3 chromaticHexRing(float2 uv, float2 center, float2 aspectScale, float radius)
{
    let offset = (uv - center) * aspectScale;
    let dR = apertureDistance(offset) / max(radius * 1.045, 1e-4);
    let dG = apertureDistance(offset) / max(radius, 1e-4);
    let dB = apertureDistance(offset) / max(radius * 0.955, 1e-4);

    let ringR = exp(-pow((dR - 0.92) * 14.0, 2.0));
    let ringG = exp(-pow((dG - 0.92) * 14.0, 2.0));
    let ringB = exp(-pow((dB - 0.92) * 14.0, 2.0));
    let fill = smoothstep(1.0, 0.15, dG) * 0.08;

    let coated = ringR * float3(1.0, 0.68, 0.34)
        + ringG * float3(0.36, 0.92, 0.82)
        + ringB * float3(0.46, 0.52, 1.0)
        + fill * float3(0.55, 0.76, 0.96);
    return coated;
}

float3 ciliaryCorona(float2 uv, float2 sunUv, float2 aspectScale)
{
    let delta = (uv - sunUv) * aspectScale;
    let dist = length(delta);
    let angle = atan2(delta.y, delta.x);
    let innerCore = exp(-dist * 15.0) * 0.65 + exp(-dist * 5.5) * 0.20;
    let fine12 = pow(abs(cos(angle * 6.0)), 48.0);
    let fine18 = pow(abs(cos(angle * 9.0 + 0.37)), 56.0);
    let harmonic = 0.65 + 0.35 * sin(angle * 5.0 + 1.1);
    let shimmer = (fine12 * exp(-dist * 18.0) * 0.11 + fine18 * exp(-dist * 25.0) * 0.07) * harmonic;
    let streakX = exp(-abs(delta.x) * 4.5);
    let streakY = exp(-abs(delta.y) * 62.0);
    let wideSheen = exp(-abs(delta.y) * 20.0) * exp(-abs(delta.x) * 3.0);
    let anamorphic = float3(0.76, 0.88, 1.0) * (streakX * streakY * 0.22)
        + float3(1.0, 0.94, 0.86) * (wideSheen * 0.06);
    return float3(1.0, 0.94, 0.82) * innerCore + float3(1.0, 0.91, 0.78) * shimmer + anamorphic;
}

float3 iridescentHalo(float2 uv, float2 sunUv, float2 aspectScale)
{
    let toCenter = float2(0.5) - sunUv;
    let haloCenter = float2(0.5) + toCenter * 0.18;
    let delta = (uv - haloCenter) * aspectScale;
    let dist = length(delta);
    let antiSolarDir = toCenter * aspectScale;
    let antiLen = length(antiSolarDir);
    let directional = antiLen > 1e-5
        ? smoothstep(-0.15, 0.88, dot(delta / max(dist, 1e-5), antiSolarDir / antiLen))
        : 0.0;

    let ringR = exp(-pow((dist - 0.415) * 72.0, 2.0));
    let ringG = exp(-pow((dist - 0.400) * 72.0, 2.0));
    let ringB = exp(-pow((dist - 0.384) * 72.0, 2.0));
    let rainbow = ringR * float3(1.0, 0.65, 0.30)
        + ringG * float3(0.35, 0.92, 0.88)
        + ringB * float3(0.48, 0.44, 1.0);
    return rainbow * (0.095 * directional);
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
    let offAxis = smoothstep(0.02, 0.25, length(axis));

    var flare = ciliaryCorona(uv, sunUv, aspectScale);
    var optical = pinpointGhost(uv, sunUv + axis * 0.52, aspectScale, 0.0085, float3(1.0, 0.84, 0.52)) * 0.26;
    optical += softDiscGhost(uv, sunUv + axis * 0.92, aspectScale, 0.046, float3(1.0, 0.72, 0.42)) * 0.07;
    optical += pinpointGhost(uv, sunUv + axis * 1.28, aspectScale, 0.010, float3(0.32, 0.95, 0.82)) * 0.22;
    optical += softDiscGhost(uv, sunUv + axis * 1.62, aspectScale, 0.058, float3(0.45, 0.78, 1.0)) * 0.06;
    optical += chromaticHexRing(uv, sunUv + axis * 2.08, aspectScale, 0.085) * 0.09;
    optical += iridescentHalo(uv, sunUv, aspectScale) * 0.65;
    flare += optical * offAxis;

    let edgeDist = max(abs(uv.x - 0.5), abs(uv.y - 0.5));
    let vignette = smoothstep(0.54, 0.30, edgeDist);
    let scaled = flare * params.sunColor * (occlusion * params.sunVisibility * params.intensity * vignette);
    return float4(max(scaled, 0.0), 1.0);
}
