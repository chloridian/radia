module brdf;

import common;

public static const float minNDotV = 1e-4;
public static const float minRoughness = 0.045;
static const float brdfEpsilon = 1e-7;
static const float dielectricF0 = 0.04;

public struct IblIrradiance
{
    public float4 coefficients[9];

    public float3 evaluate(float3 n)
    {
        var irradiance = coefficients[0].rgb * 0.28209479;
        irradiance += coefficients[1].rgb * (0.48860251 * n.y);
        irradiance += coefficients[2].rgb * (0.48860251 * n.z);
        irradiance += coefficients[3].rgb * (0.48860251 * n.x);
        irradiance += coefficients[4].rgb * (1.09254843 * n.x * n.y);
        irradiance += coefficients[5].rgb * (1.09254843 * n.y * n.z);
        irradiance += coefficients[6].rgb * (0.31539157 * (3.0 * n.z * n.z - 1.0));
        irradiance += coefficients[7].rgb * (1.09254843 * n.x * n.z);
        irradiance += coefficients[8].rgb * (0.54627422 * (n.x * n.x - n.y * n.y));
        return max(irradiance, 0.0);
    }
}

float ggxDistribution(float nDotH, float alpha)
{
    let alphaSquared = alpha * alpha;
    let denom = nDotH * nDotH * (alphaSquared - 1.0) + 1.0;
    return alphaSquared / max(pi * denom * denom, brdfEpsilon);
}

public float smithVisibility(float nDotV, float nDotL, float alpha)
{
    let alphaSquared = alpha * alpha;
    let view = nDotL * sqrt(nDotV * nDotV * (1.0 - alphaSquared) + alphaSquared);
    let light = nDotV * sqrt(nDotL * nDotL * (1.0 - alphaSquared) + alphaSquared);
    return 0.5 / max(view + light, brdfEpsilon);
}

float3 schlickFresnel(float3 f0, float vDotH)
{
    let weight = pow(1.0 - vDotH, 5.0);
    return f0 + (1.0 - f0) * weight;
}

float3 aoMultiBounce(float ao, float3 albedo)
{
    let a = 2.0404 * albedo - 0.3324;
    let b = -4.7951 * albedo + 0.6417;
    let c = 2.7552 * albedo + 0.6903;
    return max(ao, ((ao * a + b) * ao + c) * ao);
}

float specularOcclusion(float nDotV, float ao, float roughness)
{
    return saturate(pow(nDotV + ao, exp2(-16.0 * roughness - 1.0)) - 1.0 + ao);
}

public struct Surface
{
    public float3 baseColor;
    public float metallic;
    public float roughness;
    public float3 normal;
    public float3 bentNormal;
    public float ao;
    public float materialAo;

    public float3 shade(
        float3 toView,
        float3 toLight,
        float3 lightColor,
        float shadow,
        float3 diffuseIrradiance,
        float3 prefiltered,
        float2 envBrdf)
    {
        let halfVector = safeNormalize(toView + toLight, normal);
        let nDotL = saturate(dot(normal, toLight));
        let nDotV = max(dot(normal, toView), minNDotV);
        let nDotH = saturate(dot(normal, halfVector));
        let vDotH = saturate(dot(toView, halfVector));
        let alpha = roughness * roughness;
        let f0 = lerp(dielectricF0, baseColor, metallic);
        let diffuseColor = baseColor * (1.0 - metallic);
        let fresnel = schlickFresnel(f0, vDotH);
        let specular = ggxDistribution(nDotH, alpha) * smithVisibility(nDotV, nDotL, alpha) * fresnel;
        let microShadow = saturate(2.0 * materialAo - 1.0 + nDotL);
        let direct = (diffuseColor / pi + specular) * lightColor * nDotL * (shadow * microShadow);

        let fssEss = f0 * envBrdf.x + envBrdf.y;
        let ess = envBrdf.x + envBrdf.y;
        let ems = max(1.0 - ess, 0.0);
        let fAvg = f0 + (1.0 - f0) / 21.0;
        let fmsEms = fssEss * fAvg * ems / max(1.0 - fAvg * ems, 1e-4);
        let kd = diffuseColor * max(1.0 - fssEss - fmsEms, 0.0);
        let aoDiffuse = aoMultiBounce(ao, diffuseColor);
        let reflection = reflect(-toView, normal);
        let bentAlignment = saturate(dot(reflection, bentNormal) * 0.5 + 0.5);
        let aoSpecular = specularOcclusion(nDotV, ao, roughness)
            * lerp(1.0, lerp(0.7, 1.0, bentAlignment), 1.0 - ao);
        let ibl = (kd / pi) * diffuseIrradiance * aoDiffuse
            + (fssEss + fmsEms) * prefiltered * aoSpecular;
        return direct + ibl;
    }
}
