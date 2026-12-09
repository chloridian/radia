import common;
import gtao;

static const float xeGtaoPi = 3.14159265358979323846;
static const float xeGtaoPiHalf = 1.57079632679489661923;
static const uint hilbertWidth = 64u;
static const float skyDepthThreshold = 65500.0;
static const float pixelTooCloseThreshold = 1.3;
static const float fp32DepthBiasScale = 0.99999;
static const float goldenRatioConjugate = 0.6180339887498948482;
static const float2 r2Alpha = float2(0.75487766624669276, 0.56984029099805327);
static const float minViewNormalDot = 0.05;

[[vk::binding(1, 0)]] Texture2D<float> viewDepth;
[[vk::binding(2, 0)]] SamplerState pointSampler;
[[vk::binding(3, 0)]] [format("r32f")] WTexture2D<float> destinationAo;
[[vk::binding(4, 0)]] [format("r32ui")] WTexture2D<uint> destinationEdges;
[[vk::binding(5, 0)]] Texture2D<float4> depthNormals;

float3 viewspacePosition(float2 screenPosition, float viewspaceDepth)
{
    return float3(
        (params.ndcToViewMul * screenPosition + params.ndcToViewAdd) * viewspaceDepth,
        viewspaceDepth);
}

float4 calculateEdges(float centerZ, float leftZ, float rightZ, float topZ, float bottomZ)
{
    var edges = float4(leftZ, rightZ, topZ, bottomZ) - centerZ;
    let slopeLeftRight = (edges.y - edges.x) * 0.5;
    let slopeTopBottom = (edges.w - edges.z) * 0.5;
    let slopeAdjusted = edges + float4(slopeLeftRight, -slopeLeftRight, slopeTopBottom, -slopeTopBottom);
    edges = min(abs(edges), abs(slopeAdjusted));
    return saturate(1.25 - edges / max(centerZ * 0.011, 1e-6));
}

uint packEdges(float4 edges)
{
    let q = uint4(round(saturate(edges) * 2.9));
    return (q.x << 6u) | (q.y << 4u) | (q.z << 2u) | q.w;
}

float3 prepassViewspaceNormal(float3 encoded, float3 viewVector)
{
    let worldNormal = safeNormalize(encoded * 2.0 - 1.0, float3(0.0, 1.0, 0.0));
    let normal = safeNormalize(
        float3(
            dot(params.viewRow0.xyz, worldNormal),
            dot(params.viewRow1.xyz, worldNormal),
            dot(params.viewRow2.xyz, worldNormal)),
        viewVector);
    let nDotV = dot(normal, viewVector);
    if (nDotV < minViewNormalDot)
    {
        return safeNormalize(normal + viewVector * (minViewNormalDot - nDotV), viewVector);
    }
    return normal;
}

float fastSqrt(float x)
{
    return asfloat(0x1fbd1df5 + (asint(x) >> 1));
}

float fastAcos(float inputX)
{
    let x = min(abs(inputX), 1.0);
    var result = -0.156583 * x + 1.570796;
    result *= fastSqrt(max(1.0 - x, 0.0));
    return inputX >= 0.0 ? result : 3.141593 - result;
}

uint hilbertIndex(uint2 position)
{
    var x = position.x & (hilbertWidth - 1u);
    var y = position.y & (hilbertWidth - 1u);
    var index = 0u;
    for (uint level = hilbertWidth / 2u; level > 0u; level >>= 1u)
    {
        let regionX = (x & level) > 0u ? 1u : 0u;
        let regionY = (y & level) > 0u ? 1u : 0u;
        index += level * level * ((3u * regionX) ^ regionY);
        if (regionY == 0u)
        {
            if (regionX == 1u)
            {
                x = (hilbertWidth - 1u) - x;
                y = (hilbertWidth - 1u) - y;
            }
            let temp = x;
            x = y;
            y = temp;
        }
    }
    return index;
}

float2 spatioTemporalNoise(uint2 pixelCoord)
{
    let index = hilbertIndex(pixelCoord) + 288u * (params.noiseIndex & 63u);
    return frac(0.5 + float(index) * r2Alpha);
}

void outputWorkingTerm(uint2 pixelCoord, float visibility)
{
    destinationAo.Store(pixelCoord, saturate(visibility / occlusionTermScale));
}

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.viewportSize.x || id.y >= params.viewportSize.y)
    {
        return;
    }

    let pixelCoord = id.xy;
    let normalizedScreenPosition = (float2(pixelCoord) + 0.5) * params.viewportPixelSize;
    let gatherUv = float2(pixelCoord) * params.viewportPixelSize;

    let valuesUpperLeft = viewDepth.GatherRed(pointSampler, gatherUv);
    let valuesBottomRight = viewDepth.GatherRed(pointSampler, gatherUv, int2(1, 1));

    var viewspaceZ = valuesUpperLeft.y;
    let leftZ = valuesUpperLeft.x;
    let topZ = valuesUpperLeft.z;
    let rightZ = valuesBottomRight.z;
    let bottomZ = valuesBottomRight.x;

    let edges = calculateEdges(viewspaceZ, leftZ, rightZ, topZ, bottomZ);
    destinationEdges.Store(pixelCoord, packEdges(edges));

    if (viewspaceZ >= skyDepthThreshold)
    {
        outputWorkingTerm(pixelCoord, 1.0);
        return;
    }

    viewspaceZ *= fp32DepthBiasScale;
    let centerPosition = viewspacePosition(normalizedScreenPosition, viewspaceZ);
    let viewVector = normalize(-centerPosition);

    let encodedNormal = depthNormals.Load(int3(pixelCoord, 0)).rgb;
    let viewspaceNormal = prepassViewspaceNormal(encodedNormal, viewVector);

    let sampleDistributionPower = params.sampleDistributionPower;
    let thinOccluderCompensation = params.thinOccluderCompensation;
    let falloffRange = params.falloffRange * params.radius;
    let falloffFrom = params.radius * (1.0 - params.falloffRange);
    let falloffMul = -1.0 / falloffRange;
    let falloffAdd = falloffFrom / falloffRange + 1.0;

    let pixelSizeAtCenterZ = viewspaceZ * params.ndcToViewMulXPixelSize;
    let screenspaceRadius = params.radius / pixelSizeAtCenterZ.x;

    var visibility = saturate((10.0 - screenspaceRadius) / 100.0) * 0.5;
    let minStep = pixelTooCloseThreshold / screenspaceRadius;

    let localNoise = spatioTemporalNoise(pixelCoord);
    let noiseSlice = localNoise.x;
    let noiseSample = localNoise.y;
    let maxMip = float(params.maxMip);
    let sliceCount = float(params.sliceCount);
    let stepsPerSlice = float(params.stepsPerSlice);

    for (float slice = 0.0; slice < sliceCount; slice += 1.0)
    {
        let sliceK = (slice + noiseSlice) / sliceCount;
        let phi = sliceK * xeGtaoPi;
        let cosPhi = cos(phi);
        let sinPhi = sin(phi);
        let omega = float2(cosPhi, -sinPhi) * screenspaceRadius;

        let directionVector = float3(cosPhi, sinPhi, 0.0);
        let orthoDirectionVector = directionVector - dot(directionVector, viewVector) * viewVector;
        let axisVector = normalize(cross(orthoDirectionVector, viewVector));
        let projectedNormal = viewspaceNormal - axisVector * dot(viewspaceNormal, axisVector);

        let signNorm = float(sign(dot(orthoDirectionVector, projectedNormal)));
        var projectedNormalLength = length(projectedNormal);
        let cosNorm = saturate(dot(projectedNormal, viewVector) / max(projectedNormalLength, 1e-6));
        let n = signNorm * fastAcos(cosNorm);

        let lowHorizonCos0 = cos(n + xeGtaoPiHalf);
        let lowHorizonCos1 = cos(n - xeGtaoPiHalf);
        var horizonCos0 = lowHorizonCos0;
        var horizonCos1 = lowHorizonCos1;

        for (float step = 0.0; step < stepsPerSlice; step += 1.0)
        {
            let stepBaseNoise = (slice + step * stepsPerSlice) * goldenRatioConjugate;
            let stepNoise = frac(noiseSample + stepBaseNoise);

            var s = (step + stepNoise) / stepsPerSlice;
            s = pow(s, sampleDistributionPower);
            s += minStep;

            var sampleOffset = s * omega;
            let sampleOffsetLength = length(sampleOffset);
            let mipLevel = clamp(log2(sampleOffsetLength) - params.depthMipOffset, 0.0, maxMip);

            sampleOffset = round(sampleOffset) * params.viewportPixelSize;

            let screenPosition0 = normalizedScreenPosition + sampleOffset;
            let sampleZ0 = viewDepth.SampleLevel(pointSampler, screenPosition0, mipLevel);
            let samplePosition0 = viewspacePosition(screenPosition0, sampleZ0);

            let screenPosition1 = normalizedScreenPosition - sampleOffset;
            let sampleZ1 = viewDepth.SampleLevel(pointSampler, screenPosition1, mipLevel);
            let samplePosition1 = viewspacePosition(screenPosition1, sampleZ1);

            let sampleDelta0 = samplePosition0 - centerPosition;
            let sampleDelta1 = samplePosition1 - centerPosition;
            let sampleDistance0 = length(sampleDelta0);
            let sampleDistance1 = length(sampleDelta1);

            let sampleHorizonVector0 = sampleDelta0 / max(sampleDistance0, 1e-6);
            let sampleHorizonVector1 = sampleDelta1 / max(sampleDistance1, 1e-6);

            let falloffBase0 = length(float3(
                sampleDelta0.x,
                sampleDelta0.y,
                sampleDelta0.z * (1.0 + thinOccluderCompensation)));
            let falloffBase1 = length(float3(
                sampleDelta1.x,
                sampleDelta1.y,
                sampleDelta1.z * (1.0 + thinOccluderCompensation)));
            let weight0 = saturate(falloffBase0 * falloffMul + falloffAdd);
            let weight1 = saturate(falloffBase1 * falloffMul + falloffAdd);

            var horizonCosine0 = dot(sampleHorizonVector0, viewVector);
            var horizonCosine1 = dot(sampleHorizonVector1, viewVector);

            horizonCosine0 = lerp(lowHorizonCos0, horizonCosine0, weight0);
            horizonCosine1 = lerp(lowHorizonCos1, horizonCosine1, weight1);

            horizonCos0 = max(horizonCos0, horizonCosine0);
            horizonCos1 = max(horizonCos1, horizonCosine1);
        }

        projectedNormalLength = lerp(projectedNormalLength, 1.0, 0.05);

        let h0 = -fastAcos(horizonCos1);
        let h1 = fastAcos(horizonCos0);
        let sinN = sin(n);
        let arc0 = (cosNorm + 2.0 * h0 * sinN - cos(2.0 * h0 - n)) / 4.0;
        let arc1 = (cosNorm + 2.0 * h1 * sinN - cos(2.0 * h1 - n)) / 4.0;
        visibility += projectedNormalLength * (arc0 + arc1);
    }

    visibility /= sliceCount;
    visibility = pow(max(visibility, 0.0), params.power);
    visibility = max(0.03, visibility);
    outputWorkingTerm(pixelCoord, visibility);
}
