module gtao;

public struct GtaoUniforms
{
    public uint2 viewportSize;
    public float2 viewportPixelSize;
    public float2 depthUnpackConsts;
    public float2 cameraTanHalfFov;
    public float2 ndcToViewMul;
    public float2 ndcToViewAdd;
    public float2 ndcToViewMulXPixelSize;
    public float radius;
    public float falloffRange;
    public uint maxMip;
    public float power;
    public float denoiseBlurBeta;
    public float sampleDistributionPower;
    public float thinOccluderCompensation;
    public float depthMipOffset;
    public uint noiseIndex;
    public uint sliceCount;
    public uint stepsPerSlice;
    public float4 viewRow0;
    public float4 viewRow1;
    public float4 viewRow2;
}

public static const float occlusionTermScale = 1.5;

[[vk::binding(0, 0)]] public ConstantBuffer<GtaoUniforms> params;
