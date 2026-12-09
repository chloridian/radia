import gtao;

[[vk::binding(1, 0)]] Texture2D<float4> sourceAo;
[[vk::binding(2, 0)]] Texture2D<uint> sourceEdges;
[[vk::binding(3, 0)]] SamplerState pointSampler;
[[vk::binding(4, 0)]] [format("r32f")] WTexture2D<float> destinationAo;

float4 unpackEdges(uint packedEdges)
{
    return float4(
        float((packedEdges >> 6u) & 3u),
        float((packedEdges >> 4u) & 3u),
        float((packedEdges >> 2u) & 3u),
        float(packedEdges & 3u)) * (1.0 / 3.0);
}

void addSample(float ssaoValue, float edgeValue, inout float sum, inout float sumWeight)
{
    sum += edgeValue * ssaoValue;
    sumWeight += edgeValue;
}

void denoise(uint2 baseCoord)
{
    if (baseCoord.x >= params.viewportSize.x || baseCoord.y >= params.viewportSize.y)
    {
        return;
    }

    let blurAmount = params.denoiseBlurBeta;
    let diagonalWeight = 0.85 * 0.5;

    let gatherCenter = float2(baseCoord) * params.viewportPixelSize;
    let edgesQ0 = sourceEdges.GatherRed(pointSampler, gatherCenter, int2(0, 0));
    let edgesQ1 = sourceEdges.GatherRed(pointSampler, gatherCenter, int2(2, 0));
    let edgesQ2 = sourceEdges.GatherRed(pointSampler, gatherCenter, int2(1, 2));

    let visQ0 = sourceAo.GatherRed(pointSampler, gatherCenter, int2(0, 0));
    let visQ1 = sourceAo.GatherRed(pointSampler, gatherCenter, int2(2, 0));
    let visQ2 = sourceAo.GatherRed(pointSampler, gatherCenter, int2(0, 2));
    let visQ3 = sourceAo.GatherRed(pointSampler, gatherCenter, int2(2, 2));

    for (uint side = 0u; side < 2u; side++)
    {
        let pixelCoord = uint2(baseCoord.x + side, baseCoord.y);
        if (pixelCoord.x >= params.viewportSize.x)
        {
            continue;
        }
        let isLeft = side == 0u;

        let edgesLeft = unpackEdges(isLeft ? edgesQ0.x : edgesQ0.y);
        let edgesTop = unpackEdges(isLeft ? edgesQ0.z : edgesQ1.w);
        let edgesRight = unpackEdges(isLeft ? edgesQ1.x : edgesQ1.y);
        let edgesBottom = unpackEdges(isLeft ? edgesQ2.w : edgesQ2.z);

        var edgesCenter = unpackEdges(isLeft ? edgesQ0.y : edgesQ1.x);
        edgesCenter *= float4(edgesLeft.y, edgesRight.x, edgesTop.w, edgesBottom.z);

        let leakThreshold = 2.5;
        let leakStrength = 0.5;
        let edginess = (saturate(4.0 - leakThreshold - dot(edgesCenter, float4(1.0))) / (4.0 - leakThreshold))
            * leakStrength;
        edgesCenter = saturate(edgesCenter + edginess);

        let weightTopLeft = diagonalWeight * (edgesCenter.x * edgesLeft.z + edgesCenter.z * edgesTop.x);
        let weightTopRight = diagonalWeight * (edgesCenter.z * edgesTop.y + edgesCenter.y * edgesRight.z);
        let weightBottomLeft = diagonalWeight * (edgesCenter.w * edgesBottom.x + edgesCenter.x * edgesLeft.w);
        let weightBottomRight = diagonalWeight * (edgesCenter.y * edgesRight.w + edgesCenter.w * edgesBottom.y);

        let ssaoValue = isLeft ? visQ0.y : visQ1.x;
        let ssaoLeft = isLeft ? visQ0.x : visQ0.y;
        let ssaoTop = isLeft ? visQ0.z : visQ1.w;
        let ssaoRight = isLeft ? visQ1.x : visQ1.y;
        let ssaoBottom = isLeft ? visQ2.z : visQ3.w;
        let ssaoTopLeft = isLeft ? visQ0.w : visQ0.z;
        let ssaoBottomRight = isLeft ? visQ3.w : visQ3.z;
        let ssaoTopRight = isLeft ? visQ1.w : visQ1.z;
        let ssaoBottomLeft = isLeft ? visQ2.w : visQ2.z;

        var sumWeight = blurAmount;
        var sum = ssaoValue * sumWeight;

        addSample(ssaoLeft, edgesCenter.x, sum, sumWeight);
        addSample(ssaoRight, edgesCenter.y, sum, sumWeight);
        addSample(ssaoTop, edgesCenter.z, sum, sumWeight);
        addSample(ssaoBottom, edgesCenter.w, sum, sumWeight);

        addSample(ssaoTopLeft, weightTopLeft, sum, sumWeight);
        addSample(ssaoTopRight, weightTopRight, sum, sumWeight);
        addSample(ssaoBottomLeft, weightBottomLeft, sum, sumWeight);
        addSample(ssaoBottomRight, weightBottomRight, sum, sumWeight);

        destinationAo.Store(pixelCoord, saturate((sum / sumWeight) * occlusionTermScale));
    }
}

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    denoise(id.xy * uint2(2u, 1u));
}
