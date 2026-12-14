import common;
import fullscreen;
import noise;

static const float srgbLinearThreshold = 0.0031308;
static const float srgbLinearScale = 12.92;
static const float srgbGamma = 2.4;
static const float srgbOffset = 0.055;

static const float3x3 agxInset = float3x3(
    0.842479062253094, 0.0423282422610123, 0.0423756549057051,
    0.0784335999999992, 0.878468636469772, 0.0784336,
    0.0792237451477643, 0.0791661274605434, 0.879142973793104);
static const float3x3 agxOutset = float3x3(
    1.19687900512017, -0.0528968517574562, -0.0529716355144438,
    -0.0980208811401368, 1.15190312990417, -0.0980434501171241,
    -0.0990297440797205, -0.0989611768448433, 1.15107367264116);
static const float agxMinEv = -12.47393;
static const float agxMaxEv = 4.026069;
static const float agxMinLogInput = 1e-10;
static const float agxGamma = 2.2;

static const float pbrNeutralStartCompression = 0.76;
static const float pbrNeutralDesaturation = 0.15;
static const float pbrNeutralPeakOffset = 0.04;
static const float pbrNeutralToeThreshold = 0.08;
static const float pbrNeutralToeCurve = 6.25;

static const float falseColorMinLuminance = 1e-4;
static const float falseColorLogOffset = 2.0;
static const float falseColorLogSpan = 8.0;
static const float3 falseColorStops[5] = {
    float3(0.0, 0.0, 1.0),
    float3(0.0, 1.0, 1.0),
    float3(0.0, 1.0, 0.0),
    float3(1.0, 1.0, 0.0),
    float3(1.0, 0.0, 0.0),
};

static const float ditherLevels = 255.0;

struct ToneMapParams
{
    float bloomIntensity;
    float lensFlareIntensity;
    float taaSharpness;
}

[[vk::binding(0, 0)]] ConstantBuffer<Frame> frame;
[[vk::binding(0, 1)]] Texture2D<float4> source;
[[vk::binding(1, 1)]] Texture2D<float4> bloom;
[[vk::binding(2, 1)]] Texture2D<float4> lensFlare;
[[vk::binding(3, 1)]] SamplerState postSampler;
[[vk::binding(4, 1)]] ConstantBuffer<ToneMapParams> toneMapParams;
[[vk::binding(5, 1)]] StructuredBuffer<ExposureState> exposureState;
[[vk::binding(6, 1)]] Texture3D<float> stbnScalarTex;

float3 srgbEncode(float3 color)
{
    let low = color * srgbLinearScale;
    let high = (1.0 + srgbOffset) * pow(color, float3(1.0 / srgbGamma)) - srgbOffset;
    return select(color <= float3(srgbLinearThreshold), low, high);
}

float3 agxContrast(float3 x)
{
    let x2 = x * x;
    let x4 = x2 * x2;
    return 15.5 * x4 * x2 - 40.14 * x4 * x + 31.96 * x4 - 6.868 * x2 * x + 0.4298 * x2 + 0.1191 * x - 0.00232;
}

float3 agx(float3 color)
{
    var working = mul(max(color, 0.0), agxInset);
    working = clamp(log2(max(working, agxMinLogInput)), agxMinEv, agxMaxEv);
    working = agxContrast((working - agxMinEv) / (agxMaxEv - agxMinEv));
    working = mul(working, agxOutset);
    return pow(max(working, 0.0), agxGamma);
}

float3 pbrNeutral(float3 input)
{
    var color = max(input, 0.0);
    let minChannel = min(color.r, min(color.g, color.b));
    let offset = minChannel < pbrNeutralToeThreshold
        ? minChannel - pbrNeutralToeCurve * minChannel * minChannel
        : pbrNeutralPeakOffset;
    color -= offset;
    let peak = max(color.r, max(color.g, color.b));
    if (peak < pbrNeutralStartCompression)
    {
        return color;
    }
    let headroom = 1.0 - pbrNeutralStartCompression;
    let newPeak = 1.0 - headroom * headroom / (peak + headroom - pbrNeutralStartCompression);
    color *= newPeak / peak;
    let desaturate = 1.0 - 1.0 / (pbrNeutralDesaturation * (peak - newPeak) + 1.0);
    return lerp(color, float3(newPeak), desaturate);
}

float3 falseColor(float value)
{
    let log10Luminance = log10(max(value, falseColorMinLuminance));
    let t = saturate((log10Luminance + falseColorLogOffset) / falseColorLogSpan);
    let scaled = t * 4.0;
    let index = min(uint(scaled), 3u);
    return lerp(falseColorStops[index], falseColorStops[index + 1u], scaled - float(index));
}

float3 tonemapColor(float3 hdr)
{
    return saturate(frame.toneMapper == ToneMapper.PbrNeutral ? pbrNeutral(hdr) : agx(hdr));
}

float3 casSharpen(int2 coord, float3 centerMapped, float exposureScale, float3 postAdd, float sharpness)
{
    uint width;
    uint height;
    source.GetDimensions(width, height);
    let maxCoord = int2(int(width) - 1, int(height) - 1);

    let c = centerMapped;
    let n = tonemapColor(source.Load(int3(clamp(coord + int2(0, -1), 0, maxCoord), 0)).rgb * exposureScale + postAdd);
    let s = tonemapColor(source.Load(int3(clamp(coord + int2(0, 1), 0, maxCoord), 0)).rgb * exposureScale + postAdd);
    let e = tonemapColor(source.Load(int3(clamp(coord + int2(1, 0), 0, maxCoord), 0)).rgb * exposureScale + postAdd);
    let w = tonemapColor(source.Load(int3(clamp(coord + int2(-1, 0), 0, maxCoord), 0)).rgb * exposureScale + postAdd);

    let minRgb = min(c, min(min(n, s), min(e, w)));
    let maxRgb = max(c, max(max(n, s), max(e, w)));

    let amp = sqrt(saturate(min(minRgb, 1.0 - maxRgb) / max(maxRgb, 1e-5)));
    let peak = -1.0 / lerp(10.0, 5.0, saturate(sharpness));
    let weight = amp * peak;

    let sharpened = (c + (n + s + e + w) * weight) / (1.0 + 4.0 * weight);
    return clamp(sharpened, minRgb, maxRgb);
}

[shader("vertex")]
FullscreenOutput vertexMain(uint vertexId : SV_VertexID)
{
    return fullscreenVertex(vertexId);
}

[shader("fragment")]
float4 fragmentMain(FullscreenOutput input) : SV_Target
{
    let coord = int2(input.position.xy);
    let texel = source.Load(int3(coord, 0));
    float3 encoded;
    switch (frame.viewMode)
    {
    case ViewMode.Lit:
        let exposureScale = exposureState[0].exposureScale;
        var hdr = texel.rgb * exposureScale;
        var postAdd = float3(0.0);
        if (toneMapParams.bloomIntensity > 0.0)
        {
            let bloomColor = bloom.SampleLevel(postSampler, input.uv, 0.0).rgb;
            let bloomMix = saturate(toneMapParams.bloomIntensity);
            postAdd += (bloomColor - hdr) * bloomMix;
            hdr = lerp(hdr, bloomColor, bloomMix);
        }
        if (toneMapParams.lensFlareIntensity > 0.0)
        {
            let flareColor = lensFlare.SampleLevel(postSampler, input.uv, 0.0).rgb * toneMapParams.lensFlareIntensity;
            postAdd += flareColor;
            hdr += flareColor;
        }
        var mapped = tonemapColor(hdr);
        if (toneMapParams.taaSharpness > 0.0)
        {
            mapped = casSharpen(coord, mapped, exposureScale, postAdd, toneMapParams.taaSharpness);
        }
        encoded = srgbEncode(mapped);
        break;
    case ViewMode.BaseColor:
        encoded = srgbEncode(saturate(texel.rgb));
        break;
    case ViewMode.Luminance:
        encoded = srgbEncode(falseColor(texel.r));
        break;
    default:
        encoded = saturate(texel.rgb);
        break;
    }
    encoded += (stbnScalar(stbnScalarTex, int2(input.position.xy), 0u) - 0.5) / ditherLevels;
    return float4(encoded, 1.0);
}
