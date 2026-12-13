import clouds;

[[vk::binding(0, 0)]] [format("rgba8")] WTexture2D<float4> weatherOut;

[shader("compute")]
[numthreads(8, 8, 1)]
void computeMain(uint3 id : SV_DispatchThreadID)
{
    uint width;
    uint height;
    weatherOut.GetDimensions(width, height);
    if (id.x >= width || id.y >= height)
    {
        return;
    }

    let uv = (float2(id.xy) + 0.5) / float2(float(width), float(height));

    var coverage = 0.0;
    var amp = 0.5;
    var freq = 4;
    for (int octave = 0; octave < 4; octave++)
    {
        coverage += amp * tileablePerlin2D(uv, freq, uint2(17u, 53u));
        freq *= 2;
        amp *= 0.5;
    }
    coverage = saturate(coverage / 0.9375);

    var cloudType = 0.0;
    amp = 0.5;
    freq = 3;
    for (int octave = 0; octave < 3; octave++)
    {
        cloudType += amp * tileablePerlin2D(uv, freq, uint2(131u, 271u));
        freq *= 2;
        amp *= 0.5;
    }
    cloudType = saturate(cloudType / 0.875);

    let densityMod = saturate(
        tileablePerlin2D(uv, 4, uint2(409u, 617u)) * 0.5
        + tileableWorley2D(uv, 6, uint2(821u, 977u)) * 0.5);

    weatherOut.Store(id.xy, float4(coverage, cloudType, densityMod, 1.0));
}
