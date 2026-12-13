import clouds;

[[vk::binding(0, 0)]] [format("rgba8")] WTexture3D<float4> detailOut;

[shader("compute")]
[numthreads(4, 4, 4)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    uint depth;
    detailOut.GetDimensions(width, height, depth);
    if (id.x >= width || id.y >= height || id.z >= depth)
    {
        return;
    }

    let uvw = (float3(id) + 0.5) / float3(float(width), float(height), float(depth));
    let w0 = tileableWorley3D(uvw, 4);
    let w1 = tileableWorley3D(uvw, 8);
    let w2 = tileableWorley3D(uvw, 16);

    detailOut.Store(id, float4(w0, w1, w2, 1.0));
}
