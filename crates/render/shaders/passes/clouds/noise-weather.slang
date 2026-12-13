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

    let macroRaw = tileablePerlin2D(uv, 2, uint2(17u, 53u)) * 0.65
        + tileablePerlin2D(uv, 4, uint2(31u, 89u)) * 0.35;
    let macroContrast = smoothstep(0.18, 0.82, macroRaw);
    let mediumDetail = tileablePerlin2D(uv, 8, uint2(67u, 113u)) * 0.65
        + tileablePerlin2D(uv, 16, uint2(101u, 149u)) * 0.35;
    let coverage = saturate(lerp(macroContrast, mediumDetail, 0.30));

    var cloudTypeRaw = 0.0;
    var amp = 0.5;
    var freq = 2;
    for (int octave = 0; octave < 3; octave++)
    {
        cloudTypeRaw += amp * tileablePerlin2D(uv, freq, uint2(131u, 271u));
        freq *= 2;
        amp *= 0.5;
    }
    let cloudType = smoothstep(0.20, 0.80, saturate(cloudTypeRaw / 0.875));

    let densityMod = saturate(
        tileablePerlin2D(uv, 4, uint2(409u, 617u)) * 0.5
        + tileableWorley2D(uv, 6, uint2(821u, 977u)) * 0.5);

    weatherOut.Store(id.xy, float4(coverage, cloudType, densityMod, 1.0));
}
