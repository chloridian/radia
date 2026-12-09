import common;
import shadows;

struct ShadowMaskParams
{
    float4x4 invViewProjection;
    float3 cameraPosition;
    uint width;
    uint height;
    uint blockerSamples;
    uint pcfSamples;
    float maxPenumbra;
    float minFilterTexels;
    float coneTan;
    float blockerDistanceScale;
    float maxCompareOffset;
    float maxCompareOffsetFraction;
    float normalBiasTexels;
    float normalSlopeBiasTexels;
    float depthBiasTexels;
    float fadeFraction;
}

static const float2x2 fibonacciStep = float2x2(
    -0.737368878, -0.675490294,
    0.675490294, -0.737368878);
static const float ignFrameOffset = 5.588238;
static const float3 ignMagic = float3(0.06711056, 0.00583715, 52.9829189);

[[vk::binding(0, 0)]] ConstantBuffer<Frame> frame;
[[vk::binding(1, 0)]] ConstantBuffer<ShadowUniforms> shadowUniforms;
[[vk::binding(2, 0)]] ConstantBuffer<ShadowMaskParams> maskParams;
[[vk::binding(3, 0)]] DepthTexture2D depthTexture;
[[vk::binding(4, 0)]] DepthTexture2DArray shadowMap;
[[vk::binding(5, 0)]] SamplerComparisonState shadowSampler;
[[vk::binding(6, 0)]] Texture2D<float4> contactShadowMap;
[[vk::binding(7, 0)]] [format("r32f")] WTexture2D<float> destinationShadow;
[[vk::binding(8, 0)]] Texture2D<float4> depthNormals;

float3 reconstructWorldPosition(int2 coord, float z, float2 dims)
{
    let uv = (float2(coord) + 0.5) / dims;
    let ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
    let homogeneous = mul(maskParams.invViewProjection, float4(ndc, z, 1.0));
    return homogeneous.xyz / homogeneous.w;
}

float2 firstSampleDirection(int2 coord)
{
    let pixel = float2(coord) + float(shadowUniforms.temporalFrame) * ignFrameOffset;
    let noise = frac(ignMagic.z * frac(dot(pixel, ignMagic.xy)));
    let angle = noise * 2.0 * pi;
    return float2(cos(angle), sin(angle));
}

float sampleCascadePcss(
    float3 worldPosition,
    float3 normal,
    float3 toLight,
    uint cascade,
    float2 firstDirection)
{
    let texelSize = shadowUniforms.texelSizes[cascade];
    let depthRange = max(shadowUniforms.depthRanges[cascade], 1.0);
    let nDotL = saturate(dot(normal, toLight));
    let slopeFactor = sqrt(saturate(1.0 - nDotL * nDotL));
    let normalBias = texelSize * (maskParams.normalBiasTexels + maskParams.normalSlopeBiasTexels * slopeFactor);
    let clip = mul(shadowUniforms.viewProjections[cascade], float4(worldPosition + normal * normalBias, 1.0));
    let ndc = clip.xyz / clip.w;
    let uv = float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5);
    if (any(uv < 0.0) || any(uv > 1.0) || ndc.z <= 0.0 || ndc.z >= 1.0)
    {
        return 1.0;
    }

    let receiverZ = ndc.z - texelSize * maskParams.depthBiasTexels / depthRange;
    let resolution = float(shadowUniforms.resolution);
    let uvPerMeter = 1.0 / (texelSize * resolution);
    let layer = int(cascade);
    let lightTan = tan(shadowUniforms.sunAngularRadius);
    let maxBlockerMeters = maskParams.maxPenumbra / (2.0 * lightTan);
    let minFilterMeters = maskParams.minFilterTexels * texelSize;
    let searchMeters = max(min(receiverZ * depthRange, maxBlockerMeters) * lightTan, minFilterMeters);
    let maxTexel = int2(int(shadowUniforms.resolution) - 1);

    var blockerSum = 0.0;
    var blockerCount = 0.0;
    var direction = firstDirection;
    for (uint i = 0u; i < maskParams.blockerSamples; i++)
    {
        let distanceNormalized = float(i) / float(maskParams.blockerSamples);
        let radialMeters = distanceNormalized * searchMeters;
        let sampleUv = uv + direction * (radialMeters * uvPerMeter);
        direction = mul(fibonacciStep, direction);
        let texel = int2(floor(sampleUv * resolution));
        if (any(texel < 0) || any(texel > maxTexel))
        {
            continue;
        }
        let coneZ = receiverZ - radialMeters / (maskParams.coneTan * depthRange);
        let depth = shadowMap.Load(int4(texel, layer, 0));
        if (depth < coneZ)
        {
            blockerSum += depth;
            blockerCount += 1.0;
        }
    }
    if (blockerCount == 0.0)
    {
        return 1.0;
    }

    let averageBlocker = blockerSum / blockerCount;
    let blockerMeters = min(
        (receiverZ - averageBlocker) * depthRange * maskParams.blockerDistanceScale,
        maxBlockerMeters);
    let filterMeters = blockerMeters * lightTan;
    let samplingMeters = max(filterMeters, minFilterMeters);
    let maxOffsetMeters = min(maskParams.maxCompareOffset, maskParams.maxCompareOffsetFraction * blockerMeters);

    var lit = 0.0;
    var taken = 0.0;
    direction = firstDirection;
    for (uint i = 0u; i < maskParams.pcfSamples; i++)
    {
        let distanceNormalized = sqrt((float(i) + 0.5) / float(maskParams.pcfSamples));
        let sampleUv = uv + direction * (distanceNormalized * samplingMeters * uvPerMeter);
        direction = mul(fibonacciStep, direction);
        if (any(sampleUv < 0.0) || any(sampleUv > 1.0))
        {
            continue;
        }
        let offsetMeters = min(filterMeters * distanceNormalized / maskParams.coneTan, maxOffsetMeters);
        let compareZ = receiverZ - offsetMeters / depthRange;
        lit += shadowMap.SampleCmpLevelZero(shadowSampler, float3(sampleUv, float(layer)), compareZ);
        taken += 1.0;
    }
    return taken > 0.0 ? lit / taken : 1.0;
}

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= maskParams.width || id.y >= maskParams.height)
    {
        return;
    }

    let coord = int2(id.xy);
    let z = depthTexture.Load(int3(coord, 0));
    if (z <= 0.0 || shadowUniforms.enabled == 0u)
    {
        destinationShadow.Store(id.xy, 1.0);
        return;
    }

    let dims = float2(float(maskParams.width), float(maskParams.height));
    let worldPosition = reconstructWorldPosition(coord, z, dims);
    let viewDepth = dot(worldPosition - maskParams.cameraPosition, shadowUniforms.cameraForward);
    let maxDistance = shadowUniforms.cascadeSplits[3];
    let toLight = safeNormalize(frame.toLight, float3(0.0, 1.0, 0.0));
    let normal = safeNormalize(depthNormals.Load(int3(coord, 0)).rgb * 2.0 - 1.0, toLight);

    var shadow = 1.0;
    if (viewDepth > 0.0 && viewDepth < maxDistance)
    {
        let firstDirection = firstSampleDirection(coord);
        let cascade = shadowUniforms.selectCascade(viewDepth);
        let blend = shadowUniforms.cascadeBlendWeight(viewDepth, cascade);
        var cascadeShadow = sampleCascadePcss(worldPosition, normal, toLight, cascade, firstDirection);
        if (blend > 0.0)
        {
            let nextShadow = sampleCascadePcss(worldPosition, normal, toLight, cascade + 1u, firstDirection);
            cascadeShadow = lerp(cascadeShadow, nextShadow, blend);
        }
        let distanceFade = smoothstep(maxDistance * (1.0 - maskParams.fadeFraction), maxDistance, viewDepth);
        shadow = lerp(cascadeShadow, 1.0, distanceFade);
    }

    if (shadowUniforms.contactEnabled != 0u)
    {
        let nDotL = saturate(dot(normal, toLight));
        let nDotLWeight = smoothstep(0.0, 0.18, nDotL);
        let rawContact = contactShadowMap.Load(int3(coord, 0)).r;
        shadow = min(shadow, lerp(1.0, rawContact, nDotLWeight));
    }

    destinationShadow.Store(id.xy, shadow);
}
