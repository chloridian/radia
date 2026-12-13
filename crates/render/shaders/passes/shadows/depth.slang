struct ShadowCascade
{
    float4x4 viewProjection;
}

struct Instance
{
    float4 row0;
    float4 row1;
    float4 row2;
    float4 prevRow0;
    float4 prevRow1;
    float4 prevRow2;
    uint material;
    uint mesh;
    uint2 reserved;
}

struct VertexInput
{
    [[vk::location(0)]] float3 position;
}

[[vk::binding(0, 0)]] ConstantBuffer<ShadowCascade> cascade;
[[vk::binding(0, 1)]] StructuredBuffer<Instance> instances;

[shader("vertex")]
float4 vertexMain(VertexInput input, uint instanceIndex : SV_InstanceID) : SV_Position
{
    let instance = instances[instanceIndex];
    let local = float4(input.position, 1.0);
    let world = float3(dot(instance.row0, local), dot(instance.row1, local), dot(instance.row2, local));
    return mul(cascade.viewProjection, float4(world, 1.0));
}
