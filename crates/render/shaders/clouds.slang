module clouds;

import common;
import atmosphere;

public static const float cloudBottomKm = 1.5;
public static const float cloudTopKm = 5.0;
public static const float cloudCirrusKm = 9.5;
public static const float cloudBottomRadius = bottomRadius + cloudBottomKm;
public static const float cloudTopRadius = bottomRadius + cloudTopKm;
public static const float cloudCirrusRadius = bottomRadius + cloudCirrusKm;
public static const float cloudThicknessKm = cloudTopKm - cloudBottomKm;
public static const float cloudShapeScaleXZ = 0.045;
public static const float cloudShapeScaleY = 0.16;
public static const float cloudDetailScaleKm = 0.45;
public static const float cloudWeatherScaleKm = 0.008;
public static const float cloudExtinctionPerKm = 42.0;
static const float2 cloudWindDir = float2(0.85, 0.5267827);

public struct CloudUniforms
{
    public float4x4 invViewProjection;
    public float4x4 prevViewProjection;
    public float4x4 shadowViewProjection;
    public float3 cameraPosition;
    public float cameraAltitudeKm;
    public float3 sunDirection;
    public float coverage;
    public float3 solarIrradiance;
    public float density;
    public float3 windOffset;
    public float shadowStrength;
    public uint2 traceSize;
    public uint2 historySize;
    public uint2 fullSize;
    public uint frameIndex;
    public uint resetHistory;
    public uint enabled;
    public float shadowExtentKm;

    public float3 reconstructViewRay(float2 uv)
    {
        let ndc = float2(uv.x * 2.0 - 1.0, 1.0 - uv.y * 2.0);
        let far = mul(invViewProjection, float4(ndc, 0.0, 1.0));
        if (abs(far.w) > 1e-5)
        {
            return safeNormalize(far.xyz / far.w - cameraPosition, float3(0.0, 0.0, -1.0));
        }
        return safeNormalize(far.xyz, float3(0.0, 0.0, -1.0));
    }
}

public float remap(float value, float inMin, float inMax, float outMin, float outMax)
{
    let t = (value - inMin) / max(inMax - inMin, 1e-5);
    return outMin + t * (outMax - outMin);
}

public float2 raySphereShell(float3 origin, float3 dir, float radius)
{
    let r = length(origin);
    let b = dot(origin, dir);
    let c = (r - radius) * (r + radius);
    let discriminant = b * b - c;
    if (discriminant < 0.0)
    {
        return float2(-1.0, -1.0);
    }
    let root = sqrt(max(discriminant, 0.0));
    return float2(-b - root, -b + root);
}

public bool intersectCloudShell(float3 origin, float3 dir, out float tStart, out float tEnd)
{
    tStart = 0.0;
    tEnd = 0.0;

    let r = length(origin);
    let groundHit = raySphereShell(origin, dir, bottomRadius);
    let innerHit = raySphereShell(origin, dir, cloudBottomRadius);
    let outerHit = raySphereShell(origin, dir, cloudTopRadius);

    if (outerHit.y <= 0.0)
    {
        return false;
    }

    if (r < cloudBottomRadius)
    {
        if (groundHit.x > 0.0)
        {
            return false;
        }
        tStart = max(innerHit.y, 0.0);
        tEnd = outerHit.y;
    }
    else if (r <= cloudTopRadius)
    {
        tStart = 0.0;
        if (innerHit.x > 0.0)
        {
            tEnd = innerHit.x;
        }
        else
        {
            tEnd = outerHit.y;
        }
    }
    else
    {
        tStart = max(outerHit.x, 0.0);
        if (innerHit.x > 0.0)
        {
            tEnd = innerHit.x;
        }
        else
        {
            tEnd = outerHit.y;
        }
    }

    tEnd = min(tEnd, tStart + 44.0);
    return tEnd > tStart + 1e-3;
}

float heightGradient(float heightFraction, float cloudType)
{
    let stratus = smoothstep(0.0, 0.15, heightFraction)
        * smoothstep(0.55, 0.25, heightFraction);
    let stratocumulus = smoothstep(0.0, 0.18, heightFraction)
        * smoothstep(0.82, 0.45, heightFraction);
    let cumulus = smoothstep(0.0, 0.20, heightFraction)
        * smoothstep(0.98, 0.50, heightFraction);

    let lowBlend = saturate(cloudType * 2.0);
    let highBlend = saturate(cloudType * 2.0 - 1.0);
    return lerp(lerp(stratus, stratocumulus, lowBlend), cumulus, highBlend);
}

public float sampleCloudDensityCoarse(
    float3 planetPosKm,
    float3 windKm,
    float coverage,
    float densityScale,
    Texture3D<float4> shapeTex,
    Texture2D<float4> weatherTex,
    SamplerState repeatSampler,
    out float heightFraction)
{
    let altitudeKm = length(planetPosKm) - bottomRadius;
    heightFraction = saturate((altitudeKm - cloudBottomKm) / cloudThicknessKm);
    if (altitudeKm <= cloudBottomKm || altitudeKm >= cloudTopKm || coverage <= 0.001 || densityScale <= 0.001)
    {
        return 0.0;
    }

    let baseWeatherUv = (planetPosKm.xz + windKm.xz * 0.35) * cloudWeatherScaleKm;
    let weatherA = weatherTex.SampleLevel(repeatSampler, baseWeatherUv, 0.0);
    let rotWeatherUv = float2(
        baseWeatherUv.x * 0.8 - baseWeatherUv.y * 0.6,
        baseWeatherUv.x * 0.6 + baseWeatherUv.y * 0.8) * 2.13 + float2(0.37, 0.71);
    let weatherB = weatherTex.SampleLevel(repeatSampler, rotWeatherUv, 0.0);
    let weather = lerp(weatherA, weatherB, 0.35);

    let shear = cloudWindDir * (heightFraction * 0.55);
    let shapePos = float3(
        planetPosKm.x + windKm.x + shear.x,
        altitudeKm - cloudBottomKm + heightFraction * 0.25,
        planetPosKm.z + windKm.z + shear.y);
    let shape = shapeTex.SampleLevel(
        repeatSampler,
        shapePos * float3(cloudShapeScaleXZ, cloudShapeScaleY, cloudShapeScaleXZ),
        0.0);

    let shapeFbm = shape.g * 0.625 + shape.b * 0.25 + shape.a * 0.125;
    let baseShape = saturate(remap(shape.r, (1.0 - shapeFbm) * 0.30, 1.0, 0.0, 1.0));
    let gradient = heightGradient(heightFraction, weather.g);
    let baseCloud = baseShape * gradient;

    let localCoverage = saturate(coverage * lerp(0.55, 1.65, weather.r));
    let cloud = saturate(remap(baseCloud, 1.0 - localCoverage, 1.0, 0.0, 1.0));
    if (cloud <= 0.001)
    {
        return 0.0;
    }

    let densityProfile = lerp(0.7, 1.3, weather.b);
    return cloud * densityScale * cloudExtinctionPerKm * densityProfile;
}

public float sampleCloudDensity(
    float3 planetPosKm,
    float3 windKm,
    float coverage,
    float densityScale,
    Texture3D<float4> shapeTex,
    Texture3D<float4> detailTex,
    Texture2D<float4> weatherTex,
    SamplerState repeatSampler,
    bool sampleDetail,
    out float heightFraction)
{
    let altitudeKm = length(planetPosKm) - bottomRadius;
    heightFraction = saturate((altitudeKm - cloudBottomKm) / cloudThicknessKm);
    if (altitudeKm <= cloudBottomKm || altitudeKm >= cloudTopKm || coverage <= 0.001 || densityScale <= 0.001)
    {
        return 0.0;
    }

    let baseWeatherUv = (planetPosKm.xz + windKm.xz * 0.35) * cloudWeatherScaleKm;
    let weatherA = weatherTex.SampleLevel(repeatSampler, baseWeatherUv, 0.0);
    let rotWeatherUv = float2(
        baseWeatherUv.x * 0.8 - baseWeatherUv.y * 0.6,
        baseWeatherUv.x * 0.6 + baseWeatherUv.y * 0.8) * 2.13 + float2(0.37, 0.71);
    let weatherB = weatherTex.SampleLevel(repeatSampler, rotWeatherUv, 0.0);
    let weather = lerp(weatherA, weatherB, 0.35);

    let shear = cloudWindDir * (heightFraction * 0.55);
    let shapePos = float3(
        planetPosKm.x + windKm.x + shear.x,
        altitudeKm - cloudBottomKm + heightFraction * 0.25,
        planetPosKm.z + windKm.z + shear.y);
    let shape = shapeTex.SampleLevel(
        repeatSampler,
        shapePos * float3(cloudShapeScaleXZ, cloudShapeScaleY, cloudShapeScaleXZ),
        0.0);

    let shapeFbm = shape.g * 0.625 + shape.b * 0.25 + shape.a * 0.125;
    let baseShape = saturate(remap(shape.r, (1.0 - shapeFbm) * 0.30, 1.0, 0.0, 1.0));
    let gradient = heightGradient(heightFraction, weather.g);
    let baseCloud = baseShape * gradient;

    let localCoverage = saturate(coverage * lerp(0.55, 1.65, weather.r));
    var cloud = saturate(remap(baseCloud, 1.0 - localCoverage, 1.0, 0.0, 1.0));
    if (cloud <= 0.001)
    {
        return 0.0;
    }

    if (sampleDetail)
    {
        let curlWarp = (shape.gba - 0.5) * 0.35;
        let detailPos = float3(
            planetPosKm.x + windKm.x * 1.4 + shear.x,
            altitudeKm - cloudBottomKm,
            planetPosKm.z + windKm.z * 1.4 + shear.y) + curlWarp;
        let detail = detailTex.SampleLevel(repeatSampler, detailPos * cloudDetailScaleKm, 0.0);
        let detailFbm = detail.r * 0.625 + detail.g * 0.25 + detail.b * 0.125;
        let detailModifier = lerp(detailFbm, 1.0 - detailFbm, saturate(heightFraction * 10.0));
        cloud = saturate(remap(cloud, detailModifier * 0.2, 1.0, 0.0, 1.0));
    }

    let densityProfile = lerp(0.7, 1.3, weather.b);
    return cloud * densityScale * cloudExtinctionPerKm * densityProfile;
}

public float henyeyGreenstein(float cosTheta, float g)
{
    let g2 = g * g;
    let denom = max(1.0 + g2 - 2.0 * g * cosTheta, 1e-4);
    return (1.0 - g2) / (4.0 * pi * pow(denom, 1.5));
}

public float dualLobePhase(float cosTheta, float eccentricityScale)
{
    let forward = henyeyGreenstein(cosTheta, 0.85 * eccentricityScale);
    let backward = henyeyGreenstein(cosTheta, -0.35 * eccentricityScale);
    return lerp(forward, backward, 0.28);
}

public float3 evaluateCloudSunScatter(
    float lightOpticalDepth,
    float cosTheta,
    float3 sunLight)
{
    var scatter = 0.0;
    var attenuation = 1.0;
    var contribution = 1.0;
    var phaseScale = 1.0;

    [unroll]
    for (int octave = 0; octave < 4; octave++)
    {
        scatter += contribution
            * exp(-lightOpticalDepth * attenuation)
            * dualLobePhase(cosTheta, phaseScale);
        attenuation *= 0.5;
        contribution *= 0.55;
        phaseScale *= 0.5;
    }

    let powder = 1.0 - exp(-lightOpticalDepth * 2.0);
    let powderFactor = lerp(1.0, saturate(powder * 1.35 + 0.35), saturate(1.0 - cosTheta * 0.5));
    let silverLining = henyeyGreenstein(cosTheta, 0.90) * 0.42 * exp(-lightOpticalDepth * 0.35);
    return sunLight * (scatter * powderFactor + silverLining);
}

public float3 evaluateCloudAmbient(
    float heightFraction,
    float lightOpticalDepth,
    float3 ambientTop,
    float3 ambientBottom)
{
    let heightAo = lerp(0.38, 1.0, pow(saturate(heightFraction), 0.65));
    let creviceAo = lerp(0.55, 1.0, exp(-lightOpticalDepth * 0.25));
    return lerp(ambientBottom * 0.55, ambientTop * 0.95, saturate(heightFraction))
        * (heightAo * creviceAo);
}

public float3 sampleCloudSunLight(
    Texture2D<float4> transmittanceLut,
    SamplerState clampSampler,
    float radiusKm,
    float3 sunDir,
    float3 solarIrradiance,
    float horizonLow,
    float horizonHigh)
{
    let cosSunZenith = clamp(sunDir.y, -1.0, 1.0);
    let horizonFade = smoothstep(horizonLow, horizonHigh, sunDir.y);
    let transmittance = sampleTransmittanceLut(transmittanceLut, clampSampler, radiusKm, cosSunZenith);
    return solarIrradiance * transmittance * horizonFade;
}

public float4 evaluateCirrusLayer(
    float3 originKm,
    float3 rayDir,
    float3 sunDir,
    float3 solarIrradiance,
    float3 windKm,
    float coverage,
    float3 ambientTop,
    Texture2D<float4> weatherTex,
    Texture2D<float4> transmittanceLut,
    SamplerState repeatSampler,
    SamplerState clampSampler)
{
    if (rayDir.y <= 0.01 || length(originKm) >= cloudCirrusRadius)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    if (raySphereShell(originKm, rayDir, bottomRadius).x > 0.0)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    let hit = raySphereShell(originKm, rayDir, cloudCirrusRadius);
    if (hit.y <= 0.0)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }
    let tCirrus = hit.y;
    let distFade = smoothstep(190.0, 55.0, tCirrus);
    if (distFade <= 0.001)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    let hitPos = originKm + rayDir * tCirrus;
    let perpDir = float2(-cloudWindDir.y, cloudWindDir.x);
    let windPos = hitPos.xz + windKm.xz * 1.65;
    let stretchedUv = float2(dot(windPos, cloudWindDir) / 2.6, dot(windPos, perpDir));

    let w1 = weatherTex.SampleLevel(repeatSampler, stretchedUv * 0.014, 0.0);
    let warp = float2(w1.g - 0.5, w1.b - 0.5) * 0.08;
    let w2 = weatherTex.SampleLevel(
        repeatSampler,
        stretchedUv * 0.032 + warp + float2(0.41, 0.73),
        0.0);
    let streak = saturate(w1.r * 0.62 + w2.b * 0.38);

    let opticalDepth = smoothstep(0.54, 0.92, streak)
        * saturate(0.35 + coverage * 0.65)
        * 0.30
        * distFade;
    if (opticalDepth <= 1e-4)
    {
        return float4(0.0, 0.0, 0.0, 1.0);
    }

    let cirrusSun = sampleCloudSunLight(
        transmittanceLut,
        clampSampler,
        cloudCirrusRadius,
        sunDir,
        solarIrradiance,
        -0.085,
        0.01);
    let cosTheta = dot(rayDir, sunDir);
    let phase = lerp(
        henyeyGreenstein(cosTheta, 0.85),
        henyeyGreenstein(cosTheta, -0.25),
        0.25);
    let cirrusTransmittance = exp(-opticalDepth);
    let cirrusRgb = (cirrusSun * phase + ambientTop * 0.35) * (1.0 - cirrusTransmittance);
    return float4(cirrusRgb, cirrusTransmittance);
}

public uint3 wrapCell3(int3 cell, int period)
{
    int3 wrapped = cell % period;
    wrapped = select(wrapped < int3(0), wrapped + period, wrapped);
    return uint3(wrapped);
}

public uint2 wrapCell2(int2 cell, int period)
{
    int2 wrapped = cell % period;
    wrapped = select(wrapped < int2(0), wrapped + period, wrapped);
    return uint2(wrapped);
}

public float3 hash33(uint3 p)
{
    var q = p * uint3(1597334673u, 3812015801u, 2798796415u);
    q = (q.x ^ q.y ^ q.z) * uint3(1597334673u, 3812015801u, 2798796415u);
    return float3(q) * (1.0 / 4294967295.0);
}

public float2 hash22(uint2 p)
{
    var q = p * uint2(1597334673u, 3812015801u);
    q = (q.x ^ q.y) * uint2(1597334673u, 3812015801u);
    return float2(q) * (1.0 / 4294967295.0);
}

float3 quintic(float3 t)
{
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

float2 quintic2(float2 t)
{
    return t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
}

public float tileablePerlin3D(float3 uvw, int period)
{
    let p = uvw * float(period);
    let i = int3(floor(p));
    let f = frac(p);
    let u = quintic(f);

    float c000 = dot(hash33(wrapCell3(i + int3(0, 0, 0), period)) * 2.0 - 1.0, f - float3(0, 0, 0));
    float c100 = dot(hash33(wrapCell3(i + int3(1, 0, 0), period)) * 2.0 - 1.0, f - float3(1, 0, 0));
    float c010 = dot(hash33(wrapCell3(i + int3(0, 1, 0), period)) * 2.0 - 1.0, f - float3(0, 1, 0));
    float c110 = dot(hash33(wrapCell3(i + int3(1, 1, 0), period)) * 2.0 - 1.0, f - float3(1, 1, 0));
    float c001 = dot(hash33(wrapCell3(i + int3(0, 0, 1), period)) * 2.0 - 1.0, f - float3(0, 0, 1));
    float c101 = dot(hash33(wrapCell3(i + int3(1, 0, 1), period)) * 2.0 - 1.0, f - float3(1, 0, 1));
    float c011 = dot(hash33(wrapCell3(i + int3(0, 1, 1), period)) * 2.0 - 1.0, f - float3(0, 1, 1));
    float c111 = dot(hash33(wrapCell3(i + int3(1, 1, 1), period)) * 2.0 - 1.0, f - float3(1, 1, 1));

    let x00 = lerp(c000, c100, u.x);
    let x10 = lerp(c010, c110, u.x);
    let x01 = lerp(c001, c101, u.x);
    let x11 = lerp(c011, c111, u.x);
    let y0 = lerp(x00, x10, u.y);
    let y1 = lerp(x01, x11, u.y);
    return saturate(lerp(y0, y1, u.z) * 0.5 + 0.5);
}

public float tileableWorley3D(float3 uvw, int period)
{
    let p = uvw * float(period);
    let baseCell = int3(floor(p));
    let fracPos = frac(p);
    var minDistSq = 10.0;

    for (int z = -1; z <= 1; z++)
    {
        for (int y = -1; y <= 1; y++)
        {
            for (int x = -1; x <= 1; x++)
            {
                let offset = int3(x, y, z);
                let cell = wrapCell3(baseCell + offset, period);
                let feature = float3(offset) + hash33(cell);
                let delta = feature - fracPos;
                minDistSq = min(minDistSq, dot(delta, delta));
            }
        }
    }
    return saturate(1.0 - sqrt(minDistSq));
}

public float tileablePerlin2D(float2 uv, int period, uint2 seedOffset)
{
    let p = uv * float(period);
    let i = int2(floor(p));
    let f = frac(p);
    let u = quintic2(f);

    float c00 = dot(hash22(wrapCell2(i + int2(0, 0), period) + seedOffset) * 2.0 - 1.0, f - float2(0, 0));
    float c10 = dot(hash22(wrapCell2(i + int2(1, 0), period) + seedOffset) * 2.0 - 1.0, f - float2(1, 0));
    float c01 = dot(hash22(wrapCell2(i + int2(0, 1), period) + seedOffset) * 2.0 - 1.0, f - float2(0, 1));
    float c11 = dot(hash22(wrapCell2(i + int2(1, 1), period) + seedOffset) * 2.0 - 1.0, f - float2(1, 1));

    let x0 = lerp(c00, c10, u.x);
    let x1 = lerp(c01, c11, u.x);
    return saturate(lerp(x0, x1, u.y) * 0.5 + 0.5);
}

public float tileableWorley2D(float2 uv, int period, uint2 seedOffset)
{
    let p = uv * float(period);
    let baseCell = int2(floor(p));
    let fracPos = frac(p);
    var minDistSq = 10.0;

    for (int y = -1; y <= 1; y++)
    {
        for (int x = -1; x <= 1; x++)
        {
            let offset = int2(x, y);
            let cell = wrapCell2(baseCell + offset, period);
            let feature = float2(offset) + hash22(cell + seedOffset);
            let delta = feature - fracPos;
            minDistSq = min(minDistSq, dot(delta, delta));
        }
    }
    return saturate(1.0 - sqrt(minDistSq));
}
