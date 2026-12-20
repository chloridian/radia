import common;
import brdf;

static const uint workgroupSize = 64u;

[[vk::binding(0, 0)]] Texture2DArray<float4> environmentMip;
[[vk::binding(1, 0)]] RWStructuredBuffer<IblIrradiance> irradianceSh;

groupshared float4 accumulators[workgroupSize][9];

[shader("compute")]
[numthreads(64, 1, 1)]
void computeMain(uint lane : SV_GroupIndex)
{
    uint width;
    uint height;
    uint layers;
    environmentMip.GetDimensions(width, height, layers);
    let faceTexels = width * height;
    let totalTexels = faceTexels * 6u;

    float3 localSh[9];
    for (uint k = 0u; k < 9u; k++)
    {
        localSh[k] = float3(0.0);
    }
    var localWeight = 0.0;

    for (uint index = lane; index < totalTexels; index += workgroupSize)
    {
        let face = index / faceTexels;
        let remainder = index - face * faceTexels;
        let y = remainder / width;
        let x = remainder - y * width;

        let uv = (float2(float(x), float(y)) + 0.5) / float2(width, height) * 2.0 - 1.0;
        let n = cubeFaceDirection(face, uv);
        let solidAngle = 4.0 / pow(1.0 + uv.x * uv.x + uv.y * uv.y, 1.5);
        let radiance = environmentMip.Load(int4(int(x), int(y), int(face), 0)).rgb;
        let weighted = radiance * solidAngle;

        localSh[0] += weighted * 0.28209479;
        localSh[1] += weighted * (0.48860251 * n.y);
        localSh[2] += weighted * (0.48860251 * n.z);
        localSh[3] += weighted * (0.48860251 * n.x);
        localSh[4] += weighted * (1.09254843 * n.x * n.y);
        localSh[5] += weighted * (1.09254843 * n.y * n.z);
        localSh[6] += weighted * (0.31539157 * (3.0 * n.z * n.z - 1.0));
        localSh[7] += weighted * (1.09254843 * n.x * n.z);
        localSh[8] += weighted * (0.54627422 * (n.x * n.x - n.y * n.y));
        localWeight += solidAngle;
    }

    for (uint k = 0u; k < 9u; k++)
    {
        accumulators[lane][k] = float4(localSh[k], k == 0u ? localWeight : 0.0);
    }
    GroupMemoryBarrierWithGroupSync();

    for (uint stride = workgroupSize >> 1u; stride > 0u; stride >>= 1u)
    {
        if (lane < stride)
        {
            for (uint k = 0u; k < 9u; k++)
            {
                accumulators[lane][k] += accumulators[lane + stride][k];
            }
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (lane == 0u)
    {
        let totalWeight = max(accumulators[0][0].w, 1e-6);
        let norm = 4.0 * pi / totalWeight;
        let hanningL1 = 0.5 * (1.0 + cos(pi / 4.0));
        let hanningL2 = 0.5 * (1.0 + cos(2.0 * pi / 4.0));
        let w0 = pi * norm;
        let w1 = (2.0 * pi / 3.0) * norm * hanningL1;
        let w2 = (pi / 4.0) * norm * hanningL2;

        irradianceSh[0].coefficients[0] = float4(accumulators[0][0].rgb * w0, 0.0);
        irradianceSh[0].coefficients[1] = float4(accumulators[0][1].rgb * w1, 0.0);
        irradianceSh[0].coefficients[2] = float4(accumulators[0][2].rgb * w1, 0.0);
        irradianceSh[0].coefficients[3] = float4(accumulators[0][3].rgb * w1, 0.0);
        irradianceSh[0].coefficients[4] = float4(accumulators[0][4].rgb * w2, 0.0);
        irradianceSh[0].coefficients[5] = float4(accumulators[0][5].rgb * w2, 0.0);
        irradianceSh[0].coefficients[6] = float4(accumulators[0][6].rgb * w2, 0.0);
        irradianceSh[0].coefficients[7] = float4(accumulators[0][7].rgb * w2, 0.0);
        irradianceSh[0].coefficients[8] = float4(accumulators[0][8].rgb * w2, 0.0);
    }
}
