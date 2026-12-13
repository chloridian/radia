module noise;

import common;

static const int stbnSpatialMask = 127;
static const uint stbnTemporalMask = 63u;

public float stbnScalar(Texture3D<float> stbn, int2 pixel, uint frameIndex)
{
    return stbn.Load(int4(pixel.x & stbnSpatialMask, pixel.y & stbnSpatialMask, int(frameIndex & stbnTemporalMask), 0)).x;
}

public float2 stbnVec2(Texture3D<float2> stbn, int2 pixel, uint frameIndex)
{
    return stbn.Load(int4(pixel.x & stbnSpatialMask, pixel.y & stbnSpatialMask, int(frameIndex & stbnTemporalMask), 0)).xy;
}

public float2 stbnUnitVec2(Texture3D<float> stbn, int2 pixel, uint frameIndex)
{
    let angle = stbnScalar(stbn, pixel, frameIndex) * (2.0 * pi);
    return float2(cos(angle), sin(angle));
}
