import common;
import fullscreen;

static const float bloomUpsampleScatter = 0.55;

struct BloomParams
{
    float2 texelSize;
    float threshold;
    float knee;
    float radius;
    uint firstPass;
}

[[vk::binding(0, 0)]] ConstantBuffer<BloomParams> params;
[[vk::binding(1, 0)]] Texture2D<float4> source;
[[vk::binding(2, 0)]] SamplerState linearSampler;

[shader("vertex")]
FullscreenOutput vertexMain(uint vertexId : SV_VertexID)
{
    return fullscreenVertex(vertexId);
}

[shader("fragment")]
float4 fragmentMain(FullscreenOutput input) : SV_Target
{
    let d = params.texelSize * params.radius;
    let uv = input.uv;

    var sum = source.SampleLevel(linearSampler, uv + float2(-d.x,  d.y), 0.0).rgb;
    sum += source.SampleLevel(linearSampler, uv + float2( 0.0,  d.y), 0.0).rgb * 2.0;
    sum += source.SampleLevel(linearSampler, uv + float2( d.x,  d.y), 0.0).rgb;
    sum += source.SampleLevel(linearSampler, uv + float2(-d.x,  0.0), 0.0).rgb * 2.0;
    sum += source.SampleLevel(linearSampler, uv, 0.0).rgb * 4.0;
    sum += source.SampleLevel(linearSampler, uv + float2( d.x,  0.0), 0.0).rgb * 2.0;
    sum += source.SampleLevel(linearSampler, uv + float2(-d.x, -d.y), 0.0).rgb;
    sum += source.SampleLevel(linearSampler, uv + float2( 0.0, -d.y), 0.0).rgb * 2.0;
    sum += source.SampleLevel(linearSampler, uv + float2( d.x, -d.y), 0.0).rgb;

    return float4(sum * (1.0 / 16.0), bloomUpsampleScatter);
}
