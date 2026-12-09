[[vk::binding(0, 0)]] DepthTexture2D sourceDepth;
[[vk::binding(1, 0)]] [format("r32f")] WTexture2D<float> destinationHiz;
[[vk::binding(2, 0)]] Texture2D<float4> sourceHiz;

[shader("compute")]
[numthreads(8, 8, 1)]
void copyDepthMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    destinationHiz.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }
    destinationHiz.Store(id.xy, sourceDepth.Load(int3(id.xy, 0)));
}

[shader("compute")]
[numthreads(8, 8, 1)]
void downsampleMain(uint3 id : SV_DispatchThreadID)
{
    uint destinationWidth;
    uint destinationHeight;
    destinationHiz.GetDimensions(destinationWidth, destinationHeight);
    if (id.x >= destinationWidth || id.y >= destinationHeight)
    {
        return;
    }
    uint sourceWidth;
    uint sourceHeight;
    sourceHiz.GetDimensions(sourceWidth, sourceHeight);
    let maxCoord = int2(sourceWidth, sourceHeight) - 1;
    let base = int2(id.xy) * 2;
    let d00 = sourceHiz.Load(int3(min(base + int2(0, 0), maxCoord), 0)).r;
    let d10 = sourceHiz.Load(int3(min(base + int2(1, 0), maxCoord), 0)).r;
    let d01 = sourceHiz.Load(int3(min(base + int2(0, 1), maxCoord), 0)).r;
    let d11 = sourceHiz.Load(int3(min(base + int2(1, 1), maxCoord), 0)).r;
    var depth = min(min(d00, d10), min(d01, d11));
    let extraX = sourceWidth > 1u && (sourceWidth & 1u) != 0u && id.x == destinationWidth - 1u;
    let extraY = sourceHeight > 1u && (sourceHeight & 1u) != 0u && id.y == destinationHeight - 1u;
    if (extraX)
    {
        let d20 = sourceHiz.Load(int3(min(base + int2(2, 0), maxCoord), 0)).r;
        let d21 = sourceHiz.Load(int3(min(base + int2(2, 1), maxCoord), 0)).r;
        depth = min(depth, min(d20, d21));
    }
    if (extraY)
    {
        let d02 = sourceHiz.Load(int3(min(base + int2(0, 2), maxCoord), 0)).r;
        let d12 = sourceHiz.Load(int3(min(base + int2(1, 2), maxCoord), 0)).r;
        depth = min(depth, min(d02, d12));
    }
    if (extraX && extraY)
    {
        let d22 = sourceHiz.Load(int3(min(base + int2(2, 2), maxCoord), 0)).r;
        depth = min(depth, d22);
    }
    destinationHiz.Store(id.xy, depth);
}
