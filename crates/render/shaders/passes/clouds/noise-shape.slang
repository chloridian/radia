import clouds;

[[vk::binding(0, 0)]] [format("rgba8")] WTexture3D<float4> shapeOut;

[shader("compute")]
[numthreads(4, 4, 4)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    uint depth;
    shapeOut.GetDimensions(width, height, depth);
    if (id.x >= width || id.y >= height || id.z >= depth)
    {
        return;
    }

    let uvw = (float3(id) + 0.5) / float3(float(width), float(height), float(depth));

    var perlinFbm = 0.0;
    var amp = 0.5;
    var freq = 4;
    for (int octave = 0; octave < 4; octave++)
    {
        perlinFbm += amp * tileablePerlin3D(uvw, freq);
        freq *= 2;
        amp *= 0.5;
    }
    perlinFbm = saturate(perlinFbm / 0.9375);

    let worley0 = tileableWorley3D(uvw, 4) * 0.625
        + tileableWorley3D(uvw, 8) * 0.25
        + tileableWorley3D(uvw, 16) * 0.125;
    let worleyContrast = saturate(pow(worley0, 1.35));
    let perlinWorley = saturate(lerp(perlinFbm, worleyContrast, 0.55));

    let worley1 = tileableWorley3D(uvw, 4);
    let worley2 = tileableWorley3D(uvw, 8);
    let worley3 = tileableWorley3D(uvw, 16);

    shapeOut.Store(id, float4(perlinWorley, worley1, worley2, worley3));
}
