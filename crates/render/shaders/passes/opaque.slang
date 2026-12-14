import common;
import brdf;
import shadows;
import atmosphere;
import clouds;

struct Material
{
    float3 baseColor;
    float metallic;
    float roughness;
    float normalScale;
    uint baseColorTexture;
    uint normalTexture;
    uint roughnessMetallicTexture;
    uint occlusionTexture;
    float occlusionStrength;
}

struct InstanceVertex
{
    float3 world;
    float3 normal;
    float4 tangent;
}

struct DepthVertexInput
{
    [[vk::location(0)]] float3 position;
    [[vk::location(1)]] uint frame;
}

struct DepthVertexOutput
{
    float4 clip : SV_Position;
    [[vk::location(0)]] float3 normal;
    [[vk::location(1)]] float4 currClip;
    [[vk::location(2)]] float4 prevClip;
}

struct DepthFragmentOutput
{
    [[vk::location(0)]] float4 normal : SV_Target0;
    [[vk::location(1)]] float2 velocity : SV_Target1;
}

struct VertexInput
{
    [[vk::location(0)]] float3 position;
    [[vk::location(1)]] uint frame;
    [[vk::location(2)]] float2 uv;
}

struct VertexOutput
{
    float4 clip : SV_Position;
    [[vk::location(0)]] float3 world;
    [[vk::location(1)]] float3 normal;
    [[vk::location(2)]] nointerpolation uint material;
    [[vk::location(3)]] float2 uv;
    [[vk::location(4)]] float4 tangent;
}

static const float depthViewNear = 0.05;
static const float depthViewRange = 10000.0;
static const float specularAaVariance = 0.15;
static const float specularAaThreshold = 0.2;
static const float aerialFadeNearKm = 0.005;
static const float aerialFadeFarKm = 0.025;
static const float3 upDirection = float3(0.0, 1.0, 0.0);

[[vk::binding(0, 0)]] ConstantBuffer<Frame> frame;
[[vk::binding(0, 1)]] StructuredBuffer<Instance> instances;
[[vk::binding(1, 1)]] StructuredBuffer<Material> materials;
[[vk::binding(0, 2)]] Texture2D<float4> textures[4096];
[[vk::binding(1, 2)]] SamplerState materialSampler;
[[vk::binding(0, 3)]] ConstantBuffer<ShadowUniforms> shadowUniforms;
[[vk::binding(1, 3)]] Texture2D<float4> sunShadowMask;
[[vk::binding(2, 3)]] Texture2D<float4> contactShadowMap;
[[vk::binding(3, 3)]] ConstantBuffer<IblIrradiance> iblIrradiance;
[[vk::binding(4, 3)]] TextureCube<float4> environmentCube;
[[vk::binding(5, 3)]] Texture2D<float4> brdfLut;
[[vk::binding(6, 3)]] Texture3D<float4> aerialPerspectiveLut;
[[vk::binding(7, 3)]] SamplerState environmentSampler;
[[vk::binding(8, 3)]] ConstantBuffer<AtmosphereUniforms> atmosphereUniforms;
[[vk::binding(9, 3)]] Texture2D<float4> aoMap;
[[vk::binding(10, 3)]] ConstantBuffer<CloudUniforms> cloudUniforms;
[[vk::binding(11, 3)]] Texture2D<float4> cloudShadowMap;

InstanceVertex transformVertex(Instance instance, float3 position, uint frameBits)
{
    let column0 = float3(instance.row0.x, instance.row1.x, instance.row2.x);
    let column1 = float3(instance.row0.y, instance.row1.y, instance.row2.y);
    let column2 = float3(instance.row0.z, instance.row1.z, instance.row2.z);
    let cofactor = float3x3(cross(column1, column2), cross(column2, column0), cross(column0, column1));
    let mirrorSign = dot(column0, cross(column1, column2)) < 0.0 ? -1.0 : 1.0;
    let tangentFrame = TangentFrame.decode(frameBits);
    InstanceVertex output;
    output.world = instance.worldPosition(position);
    output.normal = mul(tangentFrame.normal, cofactor) * mirrorSign;
    output.tangent = float4(
        mul(tangentFrame.tangent, float3x3(column0, column1, column2)),
        tangentFrame.handedness * mirrorSign);
    return output;
}

[shader("vertex")]
DepthVertexOutput depthVertexMain(DepthVertexInput input, uint instanceIndex : SV_InstanceID)
{
    let instance = instances[instanceIndex];
    let transformed = transformVertex(instance, input.position, input.frame);
    let prevWorld = instance.prevWorldPosition(input.position);
    DepthVertexOutput output;
    output.clip = mul(frame.viewProjection, float4(transformed.world, 1.0));
    output.normal = transformed.normal;
    output.currClip = mul(frame.unjitteredViewProjection, float4(transformed.world, 1.0));
    output.prevClip = mul(frame.prevUnjitteredViewProjection, float4(prevWorld, 1.0));
    return output;
}

[shader("fragment")]
DepthFragmentOutput depthFragmentMain(DepthVertexOutput input)
{
    let normal = safeNormalize(input.normal, upDirection);
    let currUv = (input.currClip.xy / input.currClip.w) * float2(0.5, -0.5) + 0.5;
    let prevUv = (input.prevClip.xy / input.prevClip.w) * float2(0.5, -0.5) + 0.5;
    DepthFragmentOutput output;
    output.normal = float4(normal * 0.5 + 0.5, 1.0);
    output.velocity = prevUv - currUv;
    return output;
}

[shader("vertex")]
VertexOutput opaqueVertexMain(VertexInput input, uint instanceIndex : SV_InstanceID)
{
    let instance = instances[instanceIndex];
    let transformed = transformVertex(instance, input.position, input.frame);
    VertexOutput output;
    output.clip = mul(frame.viewProjection, float4(transformed.world, 1.0));
    output.world = transformed.world;
    output.normal = transformed.normal;
    output.tangent = transformed.tangent;
    output.uv = input.uv;
    output.material = instance.material;
    return output;
}

float specularAntialiasedRoughness(float roughness, float3 normal)
{
    let du = ddx(normal);
    let dv = ddy(normal);
    let variance = specularAaVariance * (dot(du, du) + dot(dv, dv));
    let kernel = min(2.0 * variance, specularAaThreshold);
    let alpha = roughness * roughness;
    return sqrt(sqrt(saturate(alpha * alpha + kernel)));
}

Surface surfaceAt(VertexOutput input, float3 geometric)
{
    let material = materials[input.material];
    let base = textures[material.baseColorTexture].Sample(materialSampler, input.uv);
    let packed = textures[material.roughnessMetallicTexture].Sample(materialSampler, input.uv);
    let encoded = textures[material.normalTexture].Sample(materialSampler, input.uv);
    let occlusion = textures[material.occlusionTexture].Sample(materialSampler, input.uv).r;
    let xy = encoded.rg * 2.0 - 1.0;
    let tangentNormal = float3(xy * material.normalScale, sqrt(saturate(1.0 - dot(xy, xy))));
    let tangent = safeNormalize(
        input.tangent.xyz - geometric * dot(geometric, input.tangent.xyz),
        float3(1.0, 0.0, 0.0));
    let bitangent = cross(geometric, tangent) * input.tangent.w;
    let mapped = safeNormalize(
        tangent * tangentNormal.x + bitangent * tangentNormal.y + geometric * tangentNormal.z,
        geometric);
    let roughness = max(material.roughness * packed.r, minRoughness);

    uint aoWidth;
    uint aoHeight;
    aoMap.GetDimensions(aoWidth, aoHeight);
    let aoCoord = clamp(int2(input.clip.xy), 0, int2(aoWidth, aoHeight) - 1);
    let aoTexel = aoMap.Load(int3(aoCoord, 0));

    Surface surface;
    surface.baseColor = material.baseColor * base.rgb;
    surface.metallic = material.metallic * packed.g;
    surface.roughness = specularAntialiasedRoughness(roughness, geometric);
    surface.normal = material.normalTexture != 0u ? mapped : geometric;
    let materialAo = lerp(1.0, occlusion, material.occlusionStrength);
    surface.ao = min(materialAo, aoTexel.a);
    let aoBentNormal = aoTexel.rgb * 2.0 - 1.0;
    surface.bentNormal =
        dot(aoBentNormal, aoBentNormal) > 0.01 ? normalize(aoBentNormal) : surface.normal;
    surface.materialAo = materialAo;
    return surface;
}

float depthShade(float3 world)
{
    let distance = max(length(frame.cameraPosition - world), depthViewNear);
    return 1.0 - saturate(log2(distance / depthViewNear) / log2(depthViewRange));
}

float3 sunDirection()
{
    return safeNormalize(frame.toLight, upDirection);
}

float sunShadowAt(float2 pixel)
{
    if (shadowUniforms.enabled == 0u)
    {
        return 1.0;
    }
    return sunShadowMask.Load(int3(int2(pixel), 0)).r;
}

float cloudShadowAt(float3 world)
{
    if (cloudUniforms.enabled == 0u || cloudUniforms.shadowStrength <= 0.001)
    {
        return 1.0;
    }
    let clip = mul(cloudUniforms.shadowViewProjection, float4(world, 1.0));
    let uv = float2(clip.x * 0.5 + 0.5, 0.5 - clip.y * 0.5);
    let edge = min(min(uv.x, 1.0 - uv.x), min(uv.y, 1.0 - uv.y));
    if (edge <= 0.0)
    {
        return 1.0;
    }
    let fade = smoothstep(0.0, 0.1, edge);
    let shadowSample = cloudShadowMap.SampleLevel(environmentSampler, saturate(uv), 0.0).r;
    return lerp(1.0, shadowSample, fade);
}

float litShadow(VertexOutput input, float3 geometric)
{
    let nDotL = dot(geometric, sunDirection());
    if (nDotL <= 0.0)
    {
        return 0.0;
    }
    var shadow = sunShadowAt(input.clip.xy);
    if (shadowUniforms.contactEnabled != 0u)
    {
        let nDotLWeight = smoothstep(0.0, 0.18, nDotL);
        let rawContact = contactShadowMap.Load(int3(int2(input.clip.xy), 0)).r;
        shadow = min(shadow, lerp(1.0, rawContact, nDotLWeight));
    }
    return shadow * cloudShadowAt(input.world);
}

float3 shadeSurface(Surface surface, float3 toView, float shadow)
{
    let nDotV = max(dot(surface.normal, toView), minNDotV);
    let reflection = reflect(-toView, surface.normal);
    uint width;
    uint height;
    uint levels;
    environmentCube.GetDimensions(0, width, height, levels);
    let lod = saturate(surface.roughness) * float(max(levels, 1u) - 1u);
    let diffuseIrradiance = iblIrradiance.evaluate(surface.bentNormal);
    let prefiltered = environmentCube.SampleLevel(environmentSampler, reflection, lod).rgb;
    let environmentBrdf =
        brdfLut.SampleLevel(environmentSampler, float2(nDotV, saturate(surface.roughness)), 0.0).rg;
    return surface.shade(
        toView,
        sunDirection(),
        frame.light,
        shadow,
        diffuseIrradiance,
        prefiltered,
        environmentBrdf);
}

float3 applyAerialPerspective(float3 lit, float3 world)
{
    let distanceKm = length(world - frame.cameraPosition) * 0.001;
    let fade = smoothstep(aerialFadeNearKm, aerialFadeFarKm, distanceKm);
    if (fade <= 0.0)
    {
        return lit;
    }
    let slice = sqrt(saturate(distanceKm / max(atmosphereUniforms.aerialMaxDistanceKm, 0.001)));
    let clip = mul(frame.viewProjection, float4(world, 1.0));
    let ndc = clip.xy / max(abs(clip.w), 1e-6);
    let screenUv = saturate(float2(ndc.x * 0.5 + 0.5, 0.5 - ndc.y * 0.5));
    let aerial = aerialPerspectiveLut.SampleLevel(environmentSampler, float3(screenUv, slice), 0.0);
    return lerp(lit, lit * aerial.a + aerial.rgb, fade);
}

[shader("fragment")]
float4 litFragmentMain(VertexOutput input) : SV_Target
{
    let geometric = safeNormalize(input.normal, upDirection);
    let surface = surfaceAt(input, geometric);
    let toView = safeNormalize(frame.cameraPosition - input.world, surface.normal);
    switch (frame.viewMode)
    {
    case ViewMode.BaseColor:
        return float4(surface.baseColor, 1.0);
    case ViewMode.Normal:
        return float4(surface.normal * 0.5 + 0.5, 1.0);
    case ViewMode.Roughness:
        return float4(surface.roughness.xxx, 1.0);
    case ViewMode.Metallic:
        return float4(surface.metallic.xxx, 1.0);
    case ViewMode.Depth:
        return float4(depthShade(input.world).xxx, 1.0);
    case ViewMode.ShadowCascades:
    {
        let viewDepth = dot(input.world - frame.cameraPosition, shadowUniforms.cameraForward);
        return float4(shadowUniforms.debugColor(sunShadowAt(input.clip.xy), viewDepth), 1.0);
    }
    case ViewMode.ContactShadows:
    {
        let contact = shadowUniforms.contactEnabled != 0u
            ? contactShadowMap.Load(int3(int2(input.clip.xy), 0)).r
            : 1.0;
        return float4(contact.xxx, 1.0);
    }
    case ViewMode.AmbientOcclusion:
        return float4(surface.ao.xxx, 1.0);
    default:
    {
        var lit = shadeSurface(surface, toView, litShadow(input, geometric));
        if (atmosphereUniforms.skyMode == 0u)
        {
            lit = applyAerialPerspective(lit, input.world);
        }
        return float4(limitHalf(lit * frame.exposure), 1.0);
    }
    }
}

[shader("fragment")]
float luminanceFragmentMain(VertexOutput input) : SV_Target
{
    let geometric = safeNormalize(input.normal, upDirection);
    let surface = surfaceAt(input, geometric);
    let toView = safeNormalize(frame.cameraPosition - input.world, surface.normal);
    return max(luminance(shadeSurface(surface, toView, litShadow(input, geometric))), 0.0);
}

[shader("fragment")]
float4 wireframeFragmentMain(VertexOutput input) : SV_Target
{
    return float4(1.0);
}
