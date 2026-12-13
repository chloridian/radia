import common;

struct ContactShadowParams
{
    float4 lightCoordinate;
    float2 invDepthTextureSize;
    int2 waveOffset;
    float surfaceThickness;
    float bilinearThreshold;
    float shadowContrast;
    float nearDepthValue;
    float farDepthValue;
    uint width;
    uint height;
    uint sampleCount;
    float opacity;
    float nearPlane;
    float pixelSizeAtUnitDepth;
    float length;
}

struct WavefrontExtents
{
    float2 xyDelta;
    float2 pixelXy;
    float pixelDistance;
    bool xAxisMajor;
}

static const uint waveSize = 64u;
static const uint maxSampleCount = 188u;
static const uint hardShadowSamples = 4u;
static const uint fadeOutSamples = 8u;
static const uint maxReadCount = maxSampleCount / waveSize + 2u;

[[vk::binding(0, 0)]] ConstantBuffer<ContactShadowParams> params;
[[vk::binding(1, 0)]] DepthTexture2D depthTexture;
[[vk::binding(2, 0)]] [format("r8")] WTexture2D<float> shadowMask;

groupshared float depthData[maxReadCount * waveSize];
groupshared Atomic<uint> groupHasShadedPixel;

bool isInside(int2 coord)
{
    return all(coord >= int2(0)) && all(coord < int2(int(params.width), int(params.height)));
}

float loadDepthBorder(int2 coord)
{
    if (!isInside(coord))
    {
        return params.farDepthValue;
    }
    return depthTexture.Load(int3(coord, 0));
}

void storeUnshadowed(int2 coord)
{
    if (isInside(coord))
    {
        shadowMask.Store(coord, 1.0);
    }
}

float lengthFadeFor(float stepIndex, float maxSteps)
{
    return saturate((stepIndex - 0.75 * maxSteps) / max(0.25 * maxSteps, 1e-4));
}

float4 lengthFadeFor(float4 stepIndex, float maxSteps)
{
    return saturate((stepIndex - 0.75 * maxSteps) / max(0.25 * maxSteps, 1e-4));
}

float4 loadDepthQuad(uint index)
{
    return float4(
        depthData[index],
        depthData[index + 1u],
        depthData[index + 2u],
        depthData[index + 3u]);
}

float4 rotateLanes(float4 value, uint rotation)
{
    switch (rotation)
    {
    case 1u:
        return value.wxyz;
    case 2u:
        return value.zwxy;
    case 3u:
        return value.yzwx;
    default:
        return value;
    }
}

WavefrontExtents computeWavefrontExtents(int3 workgroup, uint tid)
{
    let xy = workgroup.yz * int(waveSize) + params.waveOffset;

    let lightXy = floor(params.lightCoordinate.xy) + float2(0.5);
    let lightXyFraction = params.lightCoordinate.xy - lightXy;
    let reverseDirection = params.lightCoordinate.w > 0.0;

    let signXy = sign(xy);
    let horizontal = abs(xy.x + signXy.y) < abs(xy.y - signXy.x);

    let axis = horizontal ? int2(signXy.y, 0) : int2(0, -signXy.x);

    let steppedXy = axis * workgroup.x + xy;
    let xyF = float2(steppedXy);

    let xAxisMajor = abs(xyF.x) > abs(xyF.y);
    let majorAxis = xAxisMajor ? xyF.x : xyF.y;

    let majorAxisStart = abs(majorAxis);
    let majorAxisEnd = majorAxisStart - float(waveSize);

    var maLightFrac = xAxisMajor ? lightXyFraction.x : lightXyFraction.y;
    maLightFrac = majorAxis > 0.0 ? -maLightFrac : maLightFrac;

    let startXy = xyF + lightXy;
    let endXy = lerp(
        params.lightCoordinate.xy,
        startXy,
        (majorAxisEnd + maLightFrac) / (majorAxisStart + maLightFrac));

    let xyDelta = startXy - endXy;

    let threadStep = float(tid ^ (reverseDirection ? 0u : waveSize - 1u));
    let pixelXy = lerp(startXy, endXy, threadStep / float(waveSize));
    let pixelDistance = majorAxisStart - threadStep + maLightFrac;

    return { xyDelta, pixelXy, pixelDistance, xAxisMajor };
}

[shader("compute")]
[numthreads(64, 1, 1)]
void computeMain(uint3 workgroup : SV_GroupID, uint tid : SV_GroupIndex)
{
    let ext = computeWavefrontExtents(int3(workgroup), tid);
    let xyDelta = ext.xyDelta;
    var pixelXy = ext.pixelXy;
    let pixelDistance = ext.pixelDistance;
    let xAxisMajor = ext.xAxisMajor;

    float samplingDepth[maxReadCount];
    float shadowingDepth[maxReadCount];
    float depthThicknessScale[maxReadCount];
    float sampleDistance[maxReadCount];

    let direction = -params.lightCoordinate.w;
    let zSign = params.nearDepthValue > params.farDepthValue ? -1.0 : 1.0;

    let writeXy = floor(pixelXy);
    let sampleCount =
        clamp(params.sampleCount, hardShadowSamples + fadeOutSamples + 1u, maxSampleCount);
    let readCount = sampleCount / waveSize + 2u;

    for (uint i = 0u; i < readCount; i++)
    {
        let readCoord = int2(floor(pixelXy));
        let minorAxis = xAxisMajor ? pixelXy.y : pixelXy.x;
        let bilinear = frac(minorAxis) - 0.5;
        let bias = bilinear > 0.0 ? 1 : -1;
        let offsetXy = xAxisMajor ? int2(0, bias) : int2(bias, 0);

        let depthX = loadDepthBorder(readCoord);
        let depthY = loadDepthBorder(readCoord + offsetXy);

        let rawThicknessScale = abs(params.farDepthValue - depthX);
        let absBilinear = abs(bilinear);
        let useBilinear = abs(depthY - depthX) < rawThicknessScale * params.bilinearThreshold;
        let interpDepth = useBilinear ? lerp(depthX, depthY, absBilinear) : depthX;

        depthThicknessScale[i] = abs(params.farDepthValue - interpDepth);
        samplingDepth[i] = interpDepth;
        shadowingDepth[i] = interpDepth;

        sampleDistance[i] = pixelDistance + float(waveSize * i) * direction;

        pixelXy += xyDelta * direction;
    }

    let writeCoord = int2(writeXy);
    let skipPixel = samplingDepth[0] <= params.farDepthValue
        || samplingDepth[0] >= params.nearDepthValue
        || depthThicknessScale[0] <= 1e-7;
    if (!skipPixel)
    {
        groupHasShadedPixel.store(1u);
    }
    if (workgroupUniformLoad(groupHasShadedPixel) == 0u)
    {
        storeUnshadowed(writeCoord);
        return;
    }

    for (uint i = 0u; i < readCount; i++)
    {
        var storedDepth = (shadowingDepth[i] - params.lightCoordinate.z) / sampleDistance[i];
        if (i != 0u)
        {
            storedDepth = sampleDistance[i] > 0.0 ? storedDepth : 1e10;
        }
        let idx = i * waveSize + tid;
        depthData[idx] = storedDepth;
    }

    GroupMemoryBarrierWithGroupSync();

    if (skipPixel)
    {
        storeUnshadowed(writeCoord);
        return;
    }

    let viewZ = params.nearPlane / samplingDepth[0];
    let maxSteps = params.length / max(viewZ * params.pixelSizeAtUnitDepth, 1e-6);
    if (maxSteps < 1.0)
    {
        storeUnshadowed(writeCoord);
        return;
    }

    var startDepth = (samplingDepth[0] - params.lightCoordinate.z) / sampleDistance[0];
    let sampleIndex = tid + 1u;
    let fadeStart = sampleCount - fadeOutSamples;

    var shadowValue = float4(1.0);
    var hardShadow = 1.0;

    let depthScale = min(sampleDistance[0] + direction, 1.0 / params.surfaceThickness)
        * sampleDistance[0]
        / depthThicknessScale[0];

    startDepth = startDepth * depthScale - zSign;

    for (uint i = 0u; i < hardShadowSamples; i++)
    {
        let depthDelta = abs(startDepth - depthData[sampleIndex + i] * depthScale)
            + lengthFadeFor(float(i + 1u), maxSteps);
        hardShadow = min(hardShadow, depthDelta);
    }

    for (uint i = hardShadowSamples; i < fadeStart; i += 4u)
    {
        let k = float4(float(i + 1u), float(i + 2u), float(i + 3u), float(i + 4u));
        let depthDelta = abs(float4(startDepth) - loadDepthQuad(sampleIndex + i) * depthScale)
            + lengthFadeFor(k, maxSteps);
        let inRange = uint4(i) + uint4(0u, 1u, 2u, 3u) < uint4(fadeStart);
        shadowValue = min(shadowValue, select(inRange, depthDelta, float4(1.0)));
    }

    var fadeValue = float4(1.0);
    for (uint j = 0u; j < fadeOutSamples; j += 4u)
    {
        let k = float4(
            float(fadeStart + j + 1u),
            float(fadeStart + j + 2u),
            float(fadeStart + j + 3u),
            float(fadeStart + j + 4u));
        let depthDelta =
            abs(float4(startDepth) - loadDepthQuad(sampleIndex + fadeStart + j) * depthScale)
            + lengthFadeFor(k, maxSteps);
        let fadeOut = float4(float(j + 1u), float(j + 2u), float(j + 3u), float(j + 4u))
            / float(fadeOutSamples + 1u)
            * 0.75;
        fadeValue = min(fadeValue, depthDelta + fadeOut);
    }
    shadowValue = min(shadowValue, rotateLanes(fadeValue, fadeStart & 3u));

    shadowValue =
        saturate(shadowValue * params.shadowContrast + float4(1.0 - params.shadowContrast));
    hardShadow = saturate(hardShadow * params.shadowContrast + (1.0 - params.shadowContrast));

    let result = min(hardShadow, dot(shadowValue, float4(0.25)));
    shadowMask.Store(writeCoord, lerp(1.0, result, params.opacity));
}
