module ao;

import common;

public static const float aoSkyDepth = 65504.0;
public static const float aoSkyThreshold = 65500.0;

public struct AoUniforms
{
    public uint2 fullSize;
    public uint2 targetSize;
    public float2 invTargetSize;
    public float2 tanHalfFov;
    public float radius;
    public float power;
    public float near;
    public uint rays;
    public uint maxMip;
    public uint frameIndex;
    public uint halfRes;
    public float4 viewRow0;
    public float4 viewRow1;
    public float4 viewRow2;
}

public struct AoUpsampleParams
{
    public uint2 fullSize;
    public uint2 traceSize;
    public float near;
    public float temporalAlpha;
    public float disocclusionThreshold;
    public uint reset;
    public uint halfRes;
}

public struct DepthNormalSample
{
    public float linearDepth;
    public float3 viewNormal;
}

public float3 worldToView(AoUniforms params, float3 worldDir)
{
    return float3(
        dot(params.viewRow0.xyz, worldDir),
        dot(params.viewRow1.xyz, worldDir),
        dot(params.viewRow2.xyz, worldDir));
}

public float3 viewToWorld(AoUniforms params, float3 viewDir)
{
    return params.viewRow0.xyz * viewDir.x
        + params.viewRow1.xyz * viewDir.y
        + params.viewRow2.xyz * viewDir.z;
}

public float3 uvToViewPosition(AoUniforms params, float2 uv, float linearDepth)
{
    let ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    return float3(ndc * params.tanHalfFov * linearDepth, linearDepth);
}

public float2 viewPositionToUv(AoUniforms params, float3 viewPos)
{
    let invZ = 1.0 / max(viewPos.z, 1e-5);
    let ndc = viewPos.xy * invZ / max(params.tanHalfFov, float2(1e-5));
    return float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
}

public float2 encodeOctahedralNormal(float3 n)
{
    let invL1 = 1.0 / max(abs(n.x) + abs(n.y) + abs(n.z), 1e-6);
    var p = n.xy * invL1;
    if (n.z < 0.0)
    {
        let signNotZero = select(p >= 0.0, float2(1.0), float2(-1.0));
        p = (1.0 - abs(p.yx)) * signNotZero;
    }
    return p;
}

public float3 decodeOctahedralNormal(float2 encoded)
{
    var n = float3(encoded, 1.0 - abs(encoded.x) - abs(encoded.y));
    let fold = max(-n.z, 0.0);
    n.xy += select(n.xy >= 0.0, -fold, fold);
    return safeNormalize(n, float3(0.0, 0.0, -1.0));
}

public uint packDepthNormal(float linearDepth, float3 viewNormal)
{
    let depthBits = f32tof16(clamp(linearDepth, 0.0, aoSkyDepth)) & 0xFFFFu;
    let oct = saturate(encodeOctahedralNormal(viewNormal) * 0.5 + 0.5);
    let nx = uint(round(oct.x * 255.0)) & 0xFFu;
    let ny = uint(round(oct.y * 255.0)) & 0xFFu;
    return depthBits | (nx << 16u) | (ny << 24u);
}

public DepthNormalSample unpackDepthNormal(uint packed)
{
    DepthNormalSample sample;
    sample.linearDepth = f16tof32(packed & 0xFFFFu);
    let oct = float2(
        float((packed >> 16u) & 0xFFu),
        float((packed >> 24u) & 0xFFu)) * (2.0 / 255.0) - 1.0;
    sample.viewNormal = decodeOctahedralNormal(oct);
    return sample;
}

public float unpackLinearDepth(uint packed)
{
    return f16tof32(packed & 0xFFFFu);
}
