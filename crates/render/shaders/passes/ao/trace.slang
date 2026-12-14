import common;
import ao;
import noise;

static const uint stepsPerSide = 4u;
static const uint bentSectors = 8u;
static const float halfPi = 1.57079632679;

[[vk::binding(0, 0)]] ConstantBuffer<AoUniforms> params;
[[vk::binding(1, 0)]] Texture2D<uint> depthNormalPyramid;
[[vk::binding(2, 0)]] Texture3D<float2> stbnVec2Tex;
[[vk::binding(3, 0)]] [format("rgba8")] WTexture2D<float4> dstAo;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    if (id.x >= params.targetSize.x || id.y >= params.targetSize.y)
    {
        return;
    }

    let packed = depthNormalPyramid.Load(int3(int2(id.xy), 0));
    let receiver = unpackDepthNormal(packed);
    if (receiver.linearDepth >= aoSkyThreshold)
    {
        dstAo.Store(id.xy, float4(0.5, 1.0, 0.5, 1.0));
        return;
    }

    let uv = (float2(id.xy) + 0.5) * params.invTargetSize;
    let viewN = receiver.viewNormal;
    let worldN = safeNormalize(viewToWorld(params, viewN), float3(0.0, 1.0, 0.0));
    let viewPos = uvToViewPosition(params, uv, receiver.linearDepth);
    let origin = viewPos + viewN * (0.0035 * receiver.linearDepth);
    let viewDir = safeNormalize(-viewPos, float3(0.0, 0.0, -1.0));

    let noise = stbnVec2(stbnVec2Tex, int2(id.xy), params.frameIndex);
    let sliceCount = clamp(params.rays / 8u, 1u, 4u);
    let radius = max(params.radius, 0.05);
    let radiusSq = radius * radius;
    let thickness = clamp(radius * 0.25, 0.08, 0.35) * (1.0 + receiver.linearDepth * 0.035);
    let targetSizeF = float2(params.targetSize);
    let maxScreenRadiusPx = clamp(
        (radius / max(2.0 * params.tanHalfFov.y * receiver.linearDepth, 1e-4)) * targetSizeF.y,
        3.0,
        180.0);

    var visSum = 0.0;
    var weightSum = 0.0;
    var bentViewSum = float3(0.0);

    for (uint slice = 0u; slice < sliceCount; slice++)
    {
        let phi = (float(slice) + noise.x) * (pi / float(sliceCount));
        let omega = float2(cos(phi), sin(phi));
        let sliceDir = float3(omega.x, -omega.y, 0.0);
        let planeNormal = safeNormalize(cross(sliceDir, viewDir), float3(0.0, 1.0, 0.0));
        let sliceTangent = safeNormalize(sliceDir - viewDir * dot(sliceDir, viewDir), sliceDir);
        let projNormal = viewN - planeNormal * dot(viewN, planeNormal);
        let projNormalLen = length(projNormal);
        if (projNormalLen < 1e-4)
        {
            continue;
        }
        let projNormalNorm = projNormal / projNormalLen;
        let cosN = clamp(dot(projNormalNorm, viewDir), -1.0, 1.0);
        let sinN = dot(projNormalNorm, sliceTangent);
        let slicePerp = sliceTangent * cosN - viewDir * sinN;

        var bitmask = 0u;
        let stepUvScale = omega * params.invTargetSize;

        for (int sideIdx = 0; sideIdx < 2; sideIdx++)
        {
            let side = sideIdx == 0 ? -1.0 : 1.0;
            let stepJitter = frac(noise.y + float(slice) * 0.61803399 + float(sideIdx) * 0.5);

            for (uint step = 0u; step < stepsPerSide; step++)
            {
                let fracStep = (float(step) + 0.25 + 0.75 * stepJitter) / float(stepsPerSide);
                let stepPx = max(fracStep * fracStep * maxScreenRadiusPx, 1.25);
                let sampleUv = uv + stepUvScale * (side * stepPx);
                if (sampleUv.x < 0.0 || sampleUv.x > 1.0 || sampleUv.y < 0.0 || sampleUv.y > 1.0)
                {
                    break;
                }

                let mip = min(uint(floor(log2(max(stepPx * 0.25, 1.0)))), params.maxMip);
                let mipSize = max(params.targetSize >> mip, uint2(1u));
                let mipSizeF = float2(mipSize);
                let sampleCoord = clamp(int2(sampleUv * mipSizeF), 0, int2(mipSize) - 1);
                let samplePacked = depthNormalPyramid.Load(int3(sampleCoord, int(mip)));
                let sampleDepth = unpackLinearDepth(samplePacked);
                if (sampleDepth >= aoSkyThreshold)
                {
                    continue;
                }

                let sampleCenterUv = (float2(sampleCoord) + 0.5) / mipSizeF;
                let samplePos = uvToViewPosition(params, sampleCenterUv, sampleDepth);
                let frontVec = samplePos - origin;
                let distSq = dot(frontVec, frontVec);
                if (distSq <= 1e-6 || distSq > radiusSq)
                {
                    continue;
                }

                let dist = sqrt(distSq);
                let frontDir = frontVec / dist;
                let backVec = frontVec - viewDir * thickness;
                let backDir = safeNormalize(backVec, frontDir);

                let d0 = atan2(dot(frontDir, slicePerp), dot(frontDir, projNormalNorm));
                let d1 = atan2(dot(backDir, slicePerp), dot(backDir, projNormalNorm));
                if (abs(d1 - d0) > pi)
                {
                    continue;
                }
                let minD = min(d0, d1);
                let maxD = max(d0, d1);
                if (maxD <= -halfPi || minD >= halfPi)
                {
                    continue;
                }

                let falloff = 1.0 - smoothstep(radius * 0.65, radius, dist);
                let cMin = clamp(minD, -halfPi, halfPi);
                let cMax = clamp(maxD, -halfPi, halfPi);
                let u0 = 0.5 + 0.5 * sin(cMin);
                let u1 = 0.5 + 0.5 * sin(cMax);
                let uMid = 0.5 * (u0 + u1);
                let uHalf = 0.5 * (u1 - u0) * falloff;
                let a = saturate(uMid - uHalf);
                let b = saturate(uMid + uHalf);

                let startBit = min(uint(round(a * 32.0)), 31u);
                let endBit = min(uint(round(b * 32.0)), 32u);
                if (endBit > startBit)
                {
                    let count = endBit - startBit;
                    let mask = (count >= 32u ? 0xFFFFFFFFu : ((1u << count) - 1u)) << startBit;
                    bitmask |= mask;
                }
            }
        }

        let sliceVis = 1.0 - float(countbits(bitmask)) * (1.0 / 32.0);
        visSum += sliceVis * projNormalLen;
        weightSum += projNormalLen;

        let unoccluded = ~bitmask;
        var sliceBent = float3(0.0);
        for (uint k = 0u; k < bentSectors; k++)
        {
            let openBits = countbits((unoccluded >> (k * 4u)) & 0xFu);
            if (openBits > 0u)
            {
                let sinDelta = (float(k) + 0.5) * (2.0 / float(bentSectors)) - 1.0;
                let cosDelta = sqrt(max(1.0 - sinDelta * sinDelta, 0.0));
                sliceBent += (projNormalNorm * cosDelta + slicePerp * sinDelta) * float(openBits);
            }
        }
        bentViewSum += sliceBent * projNormalLen;
    }

    let ao = pow(saturate(visSum / max(weightSum, 1e-5)), params.power);
    let bentView = safeNormalize(bentViewSum, viewN);
    let bentWorld = safeNormalize(viewToWorld(params, bentView), worldN);
    dstAo.Store(id.xy, float4(bentWorld * 0.5 + 0.5, ao));
}
