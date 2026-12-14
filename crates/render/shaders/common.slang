module common;

public enum ViewMode : uint
{
    Lit,
    BaseColor,
    Normal,
    Roughness,
    Metallic,
    Depth,
    Luminance,
    Wireframe,
    ShadowCascades,
    ContactShadows,
    AmbientOcclusion,
}

public enum ToneMapper : uint
{
    AgX,
    PbrNeutral,
}

public struct Frame
{
    public float4x4 viewProjection;
    public float4x4 unjitteredViewProjection;
    public float4x4 prevUnjitteredViewProjection;
    public float3 cameraPosition;
    public float exposure;
    public float3 toLight;
    public ViewMode viewMode;
    public float3 light;
    public ToneMapper toneMapper;
    public float2 jitterOffset;
}

public struct ExposureParams
{
    public uint width;
    public uint height;
    public uint meteringMode;
    public uint reset;
    public float preExposure;
    public float preEv100;
    public float compensation;
    public float minEv;
    public float maxEv;
    public float lowPercent;
    public float highPercent;
    public float speedUp;
    public float speedDown;
    public float deltaSeconds;
}

public struct ExposureState
{
    public float exposureScale;
    public float currentEv100;
    public float targetEv100;
    public uint initialized;
}

public struct Instance
{
    public float4 row0;
    public float4 row1;
    public float4 row2;
    public float4 prevRow0;
    public float4 prevRow1;
    public float4 prevRow2;
    public uint material;
    public uint mesh;

    public float3 worldPosition(float3 position)
    {
        let local = float4(position, 1.0);
        return float3(dot(row0, local), dot(row1, local), dot(row2, local));
    }

    public float3 prevWorldPosition(float3 position)
    {
        let local = float4(position, 1.0);
        return float3(dot(prevRow0, local), dot(prevRow1, local), dot(prevRow2, local));
    }
}

public static const float pi = 3.14159265358979;
static const float halfMax = 65504.0;
static const float minNormalizeLengthSq = 1e-20;
static const float3 rec709Luma = float3(0.2126, 0.7152, 0.0722);
static const float frameNormalRange = 1023.0;
static const uint frameNormalMask = 2047u;
static const uint frameAngleMask = 511u;
static const int frameAngleSteps = 512;
static const uint frameAngleHalf = 256u;
static const float reverseBitsScale = 2.3283064365386963e-10;

public float3 limitHalf(float3 color)
{
    return clamp(color, 0.0, halfMax);
}

public float3 safeNormalize(float3 v, float3 fallback)
{
    let lengthSquared = dot(v, v);
    if (lengthSquared > minNormalizeLengthSq)
    {
        return v * rsqrt(lengthSquared);
    }
    return fallback;
}

public float luminance(float3 color)
{
    return dot(color, rec709Luma);
}

public uint workgroupUniformLoad(__ref Atomic<uint> value)
{
    __target_switch
    {
    case wgsl:
        __intrinsic_asm "workgroupUniformLoad(&($0))";
    default:
        GroupMemoryBarrierWithGroupSync();
        let loaded = value.load();
        GroupMemoryBarrierWithGroupSync();
        return loaded;
    }
}

public uint2 storageArrayDimensions(WTexture2DArray<float4> texture)
{
    __target_switch
    {
    case wgsl:
        __intrinsic_asm "textureDimensions($0)";
    default:
        uint width;
        uint height;
        uint layers;
        texture.GetDimensions(width, height, layers);
        return uint2(width, height);
    }
}

public float radicalInverse(uint bits)
{
    return float(reversebits(bits)) * reverseBitsScale;
}

public float3 cubeFaceDirection(uint face, float2 uv)
{
    switch (face)
    {
    case 0u:
        return normalize(float3(1.0, -uv.y, -uv.x));
    case 1u:
        return normalize(float3(-1.0, -uv.y, uv.x));
    case 2u:
        return normalize(float3(uv.x, 1.0, uv.y));
    case 3u:
        return normalize(float3(uv.x, -1.0, -uv.y));
    case 4u:
        return normalize(float3(uv.x, -uv.y, 1.0));
    default:
        return normalize(float3(-uv.x, -uv.y, -1.0));
    }
}

float3 decodeOctahedral(float2 encoded)
{
    var normal = float3(encoded, 1.0 - abs(encoded.x) - abs(encoded.y));
    let fold = max(-normal.z, 0.0);
    normal.xy += select(normal.xy >= 0.0, -fold, fold);
    return safeNormalize(normal, float3(0.0, 0.0, 1.0));
}

public struct TangentFrame
{
    public float3 normal;
    public float3 tangent;
    public float handedness;

    public static TangentFrame decode(uint bits)
    {
        let qx = float(bits & frameNormalMask) - frameNormalRange;
        let qy = float((bits >> 11u) & frameNormalMask) - frameNormalRange;
        let code = (bits >> 22u) & frameAngleMask;
        let normal = decodeOctahedral(float2(qx, qy) / frameNormalRange);
        let s = abs(qx) + abs(qy) <= frameNormalRange ? 1.0 : -1.0;
        let a = -1.0 / (s + normal.z);
        let b = normal.x * normal.y * a;
        let b1 = float3(1.0 + s * normal.x * normal.x * a, s * b, -s * normal.x);
        let b2 = float3(b, s + normal.y * normal.y * a, -normal.y);
        let steps = code >= frameAngleHalf ? int(code) - frameAngleSteps : int(code);
        let angle = float(steps) * (2.0 * pi / float(frameAngleSteps));
        let tangent = cos(angle) * b1 + sin(angle) * b2;
        let handedness = (bits >> 31u) != 0u ? -1.0 : 1.0;
        return { normal, tangent, handedness };
    }
}
