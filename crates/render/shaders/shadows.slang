module shadows;

public struct ShadowUniforms
{
    public float4x4 viewProjections[4];
    public float4 cascadeSplits;
    public float4 texelSizes;
    public float4 depthRanges;
    public float3 cameraForward;
    public uint enabled;
    public uint resolution;
    public float sunAngularRadius;
    public float blendFraction;
    public uint contactEnabled;
    public uint temporalFrame;
    public uint maxCascades;

    public uint selectCascade(float viewDepth)
    {
        for (uint cascade = 0u; cascade + 1u < maxCascades; cascade++)
        {
            if (viewDepth < cascadeSplits[cascade])
            {
                return cascade;
            }
        }
        return maxCascades - 1u;
    }

    public float cascadeBlendWeight(float viewDepth, uint cascade)
    {
        if (cascade + 1u >= maxCascades)
        {
            return 0.0;
        }
        let splitNear = cascade > 0u ? cascadeSplits[cascade - 1u] : 0.0;
        let splitFar = cascadeSplits[cascade];
        let band = (splitFar - splitNear) * blendFraction;
        if (band <= 0.0)
        {
            return 0.0;
        }
        return saturate((viewDepth - (splitFar - band)) / band);
    }

    public float3 debugColor(float shadow, float viewDepth)
    {
        static const float3 cascadeColors[4] = {
            float3(1.0, 0.2, 0.2),
            float3(0.2, 0.9, 0.2),
            float3(0.2, 0.4, 1.0),
            float3(1.0, 0.9, 0.2),
        };
        static const float3 outsideColor = float3(0.5, 0.5, 0.5);

        let shadeFactor = 0.35 + 0.65 * shadow;
        if (enabled == 0u || viewDepth <= 0.0 || viewDepth >= cascadeSplits[3])
        {
            return outsideColor * shadeFactor;
        }
        let cascade = selectCascade(viewDepth);
        var tint = cascadeColors[cascade];
        let blend = cascadeBlendWeight(viewDepth, cascade);
        if (blend > 0.0)
        {
            tint = lerp(tint, cascadeColors[cascade + 1u], blend);
        }
        return tint * shadeFactor;
    }
}
