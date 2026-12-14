import common;
import ao;
import noise;

static const uint ringCount = 3u;
static const uint samplesPerRing = 4u;
static const uint maxOccluders = 12u;
static const float cosGoldenAngle = -0.73736888;
static const float sinGoldenAngle = 0.67549029;

[[vk::binding(0, 0)]] ConstantBuffer<AoUniforms> params;
[[vk::binding(1, 0)]] Texture2D<uint> depthNormalPyramid;
[[vk::binding(2, 0)]] Texture3D<float2> stbnVec2Tex;
[[vk::binding(3, 0)]] [format("rgba8")] WTexture2D<float4> dstAo;

void buildTangentBasis(float3 n, out float3 t, out float3 b)
{
    let s = n.z >= 0.0 ? 1.0 : -1.0;
    let a = -1.0 / (s + n.z);
    let c = n.x * n.y * a;
    t = float3(1.0 + s * n.x * n.x * a, s * c, -s * n.x);
    b = float3(c, s + n.y * n.y * a, -n.y);
}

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
    let origin = viewPos + viewN * (0.002 * receiver.linearDepth);

    float3 tangent;
    float3 bitangent;
    buildTangentBasis(viewN, tangent, bitangent);

    let noise = stbnVec2(stbnVec2Tex, int2(id.xy), params.frameIndex);
    let radius = max(params.radius, 0.05);
    let radiusSq = radius * radius;
    let targetSizeF = float2(params.targetSize);
    let maxScreenRadiusPx = clamp(
        (radius / max(2.0 * params.tanHalfFov.y * receiver.linearDepth, 1e-4)) * targetSizeF.y,
        3.0,
        160.0);

    float4 occluders[maxOccluders];
    uint occluderCount = 0u;
    let ringAngleBase = noise.y * (2.0 * pi);

    for (uint ring = 0u; ring < ringCount; ring++)
    {
        let ringFrac = (float(ring) + 0.40 + 0.30 * noise.x) / float(ringCount);
        let ringPx = max(ringFrac * ringFrac * maxScreenRadiusPx, 1.5);
        let mip = min(uint(floor(log2(max(ringPx * 0.25, 1.0)))), params.maxMip);
        let mipSize = max(params.targetSize >> mip, uint2(1u));
        let mipSizeF = float2(mipSize);
        let maxMipCoord = int2(mipSize) - 1;
        let mipScale = float(1u << mip);
        let ringAngle = ringAngleBase + float(ring) * 0.52359878;
        let dir0 = float2(cos(ringAngle), sin(ringAngle));
        float2 ringDirs[samplesPerRing] = {
            dir0,
            float2(-dir0.y, dir0.x),
            -dir0,
            float2(dir0.y, -dir0.x),
        };
        let ringUvRadius = ringPx * params.invTargetSize;
        let allowBackface = mip < 2u;

        for (uint s = 0u; s < samplesPerRing; s++)
        {
            let sampleUv = uv + ringDirs[s] * ringUvRadius;
            if (sampleUv.x < 0.0 || sampleUv.x > 1.0 || sampleUv.y < 0.0 || sampleUv.y > 1.0)
            {
                continue;
            }

            let sampleCoord = clamp(int2(sampleUv * mipSizeF), 0, maxMipCoord);
            let samplePacked = depthNormalPyramid.Load(int3(sampleCoord, int(mip)));
            let occluder = unpackDepthNormal(samplePacked);
            if (occluder.linearDepth >= aoSkyThreshold)
            {
                continue;
            }

            let sampleCenterUv = (float2(sampleCoord) + 0.5) / mipSizeF;
            let q = uvToViewPosition(params, sampleCenterUv, occluder.linearDepth);
            let toQ = q - origin;
            let distSq = dot(toQ, toQ);
            if (distSq <= 1e-6 || distSq > radiusSq)
            {
                continue;
            }

            let invDist = rsqrt(distSq);
            let dist = distSq * invDist;
            let dirToQ = toQ * invDist;
            let toQZ = dot(dirToQ, viewN);
            if (toQZ <= 0.04)
            {
                continue;
            }

            let facing = dot(dirToQ, occluder.viewNormal);
            if (facing > 0.0 && !allowBackface)
            {
                continue;
            }

            let texelWorld =
                2.0 * params.tanHalfFov.y * occluder.linearDepth * params.invTargetSize.y * mipScale;
            let discRadius = clamp(max(texelWorld * 1.4, dist * 0.45), 0.02, radius * 0.55);
            let falloff = 1.0 - smoothstep(radius * 0.35, radius, dist);
            let orientScale = facing < 0.0
                ? lerp(0.65, 1.0, saturate(-facing))
                : (mip == 0u ? 0.40 : 0.20);
            let effRadius = discRadius * orientScale * falloff;
            let sinAlpha = saturate(effRadius * invDist);
            if (sinAlpha <= 0.01)
            {
                continue;
            }

            let cosCone = sqrt(max(1.0 - sinAlpha * sinAlpha, 0.0));
            let dirLocal = float3(dot(dirToQ, tangent), dot(dirToQ, bitangent), toQZ);
            occluders[occluderCount] = float4(dirLocal, cosCone);
            occluderCount++;
        }
    }

    if (occluderCount == 0u)
    {
        dstAo.Store(id.xy, float4(worldN * 0.5 + 0.5, 1.0));
        return;
    }

    let rayCount = clamp(params.rays, 1u, 32u);
    let invRays = 1.0 / float(rayCount);
    let phiOffset = noise.x * (2.0 * pi);
    var c = cos(phiOffset);
    var sn = sin(phiOffset);

    var unoccludedWeight = 0.0;
    var unoccludedDirLocal = float3(0.0);

    for (uint r = 0u; r < rayCount; r++)
    {
        let u = (float(r) + 0.5) * invRays;
        let sinTheta = sqrt(u);
        let cosTheta = sqrt(max(1.0 - u, 0.0));
        let dirLocal = float3(c * sinTheta, sn * sinTheta, cosTheta);

        var occluded = false;
        for (uint k = 0u; k < occluderCount; k++)
        {
            if (dot(dirLocal, occluders[k].xyz) >= occluders[k].w)
            {
                occluded = true;
                break;
            }
        }

        if (!occluded)
        {
            unoccludedWeight += 1.0;
            unoccludedDirLocal += dirLocal;
        }

        let nextC = c * cosGoldenAngle - sn * sinGoldenAngle;
        let nextS = sn * cosGoldenAngle + c * sinGoldenAngle;
        c = nextC;
        sn = nextS;
    }

    let ao = pow(saturate(unoccludedWeight * invRays), params.power);
    let bentView = safeNormalize(
        tangent * unoccludedDirLocal.x
            + bitangent * unoccludedDirLocal.y
            + viewN * unoccludedDirLocal.z,
        viewN);
    let bentWorld = safeNormalize(viewToWorld(params, bentView), worldN);
    dstAo.Store(id.xy, float4(bentWorld * 0.5 + 0.5, ao));
}
