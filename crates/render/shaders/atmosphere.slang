module atmosphere;

import common;

public static const float bottomRadius = 6360.0;
public static const float topRadius = 6460.0;
public static const float atmoRadiusEps = 1e-3;

static const float3 rayleighScattering = float3(5.802e-3, 13.558e-3, 33.1e-3);
static const float rayleighScaleHeight = 8.0;

static const float3 mieScattering = float3(3.996e-3);
static const float3 mieExtinction = float3(3.996e-3 + 4.40e-3);
static const float mieScaleHeight = 1.2;
static const float miePhaseG = 0.8;

static const float3 ozoneAbsorption = float3(0.650e-3, 1.881e-3, 0.085e-3);
static const float ozoneCenterKm = 25.0;
static const float ozoneHalfWidthKm = 15.0;

static const float2 transmittanceDims = float2(256.0, 64.0);
static const float2 multiscatterDims = float2(32.0, 32.0);
public static const float2 skyViewDims = float2(192.0, 108.0);
public static const float maxRadiance = 65000.0;
public static const float3 groundAlbedo = float3(0.3);

public struct GpuCelestialBody
{
    public float3 direction;
    public float angularRadius;
    public float3 irradiance;
    public uint lit;
}

public struct AtmosphereUniforms
{
    public float4x4 invViewProjection;
    public float3 cameraPosition;
    public float cameraAltitudeKm;
    public float3 sunDirection;
    public float sunAngularRadius;
    public float3 solarIrradiance;
    public float aerialMaxDistanceKm;
    public float3 skyViewBasisX;
    public uint skyMode;
    public float3 skyViewBasisZ;
    public float hdriIntensity;
    public float hdriRotationRadians;
    public float aureoleIntensity;
    public float aureoleG;
    public uint celestialBodyCount;
    public GpuCelestialBody celestialBodies[4];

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

public struct MediumSample
{
    public float3 scatteringRayleigh;
    public float3 scatteringMie;
    public float3 scattering;
    public float3 extinction;

    public static MediumSample at(float altitudeKm)
    {
        let h = max(altitudeKm, 0.0);
        let rayleighDensity = exp(-h / rayleighScaleHeight);
        let mieDensity = exp(-h / mieScaleHeight);
        let ozoneDensity = max(0.0, 1.0 - abs(h - ozoneCenterKm) / ozoneHalfWidthKm);

        let scatteringRayleigh = rayleighScattering * rayleighDensity;
        let scatteringMie = mieScattering * mieDensity;
        let extinctionMie = mieExtinction * mieDensity;
        let absorptionOzone = ozoneAbsorption * ozoneDensity;

        let scattering = scatteringRayleigh + scatteringMie;
        let extinction = scatteringRayleigh + extinctionMie + absorptionOzone;
        return { scatteringRayleigh, scatteringMie, scattering, extinction };
    }
}

public float clampAtmosphereRadius(float r)
{
    return clamp(r, bottomRadius + atmoRadiusEps, topRadius - atmoRadiusEps);
}

public float2 fromUnitToSubUvs(float2 uv, float2 resolution)
{
    return (uv * (resolution - 1.0) + 0.5) / resolution;
}

float2 raySphereIntersect(float3 origin, float3 dir, float radius)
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

public float raySphereIntersectNearest(float3 origin, float3 dir, float radius)
{
    let hit = raySphereIntersect(origin, dir, radius);
    if (hit.y < 0.0)
    {
        return -1.0;
    }
    if (hit.x >= 0.0)
    {
        return hit.x;
    }
    return hit.y;
}

public float2 uvToTransmittanceParams(float2 uv)
{
    let xMu = clamp(uv.x, 0.0, 1.0);
    let xR = clamp(uv.y, 0.0, 1.0);
    let h = sqrt(max((topRadius - bottomRadius) * (topRadius + bottomRadius), 0.0));
    let rho = h * xR;
    let r = clampAtmosphereRadius(sqrt(rho * rho + bottomRadius * bottomRadius));
    let dMin = topRadius - r;
    let dMax = rho + h;
    let d = dMin + xMu * (dMax - dMin);
    let cosTheta = d <= 1e-6 ? 1.0 : (h * h - rho * rho - d * d) / max(2.0 * r * d, 1e-6);
    return float2(r, clamp(cosTheta, -1.0, 1.0));
}

float2 transmittanceParamsToUv(float rIn, float cosThetaIn)
{
    let r = clampAtmosphereRadius(rIn);
    let mu = clamp(cosThetaIn, -1.0, 1.0);
    let h = sqrt(max((topRadius - bottomRadius) * (topRadius + bottomRadius), 0.0));
    let rho = sqrt(max((r - bottomRadius) * (r + bottomRadius), 0.0));
    let discriminant = max((topRadius - r) * (topRadius + r) + r * r * mu * mu, 0.0);
    let d = max(0.0, -r * mu + sqrt(discriminant));
    let dMin = topRadius - r;
    let dMax = rho + h;
    let xMu = (d - dMin) / max(dMax - dMin, 1e-6);
    let xR = rho / max(h, 1e-6);
    return saturate(float2(xMu, xR));
}

public float3 sampleTransmittanceLut(
    Texture2D<float4> lut,
    SamplerState lutSampler,
    float r,
    float cosTheta)
{
    let uv = fromUnitToSubUvs(transmittanceParamsToUv(r, cosTheta), transmittanceDims);
    return lut.SampleLevel(lutSampler, uv, 0.0).rgb;
}

public float3 sampleMultiscatterLut(
    Texture2D<float4> lut,
    SamplerState lutSampler,
    float r,
    float cosSunZenith)
{
    let u = saturate(cosSunZenith * 0.5 + 0.5);
    let v = saturate((r - bottomRadius) / (topRadius - bottomRadius));
    let uv = fromUnitToSubUvs(float2(u, v), multiscatterDims);
    return lut.SampleLevel(lutSampler, uv, 0.0).rgb;
}

public float rayleighPhase(float cosTheta)
{
    return (3.0 / (16.0 * pi)) * (1.0 + cosTheta * cosTheta);
}

public float cornetteShanksPhase(float cosTheta, float g)
{
    let g2 = g * g;
    let num = (1.0 - g2) * (1.0 + cosTheta * cosTheta);
    let denomBase = max(1.0 + g2 - 2.0 * g * cosTheta, 1e-5);
    let denom = (2.0 + g2) * pow(denomBase, 1.5);
    return (3.0 / (8.0 * pi)) * (num / denom);
}

public float miePhase(float cosTheta)
{
    return cornetteShanksPhase(cosTheta, miePhaseG);
}

public float3 skyViewUvToDir(float rIn, float2 uv)
{
    let r = clampAtmosphereRadius(rIn);
    let vHorizon = sqrt(max((r - bottomRadius) * (r + bottomRadius), 0.0));
    let horizonLat = -asin(clamp(vHorizon / r, 0.0, 1.0));
    let aboveRange = 0.5 * pi - horizonLat;
    let belowRange = 0.5 * pi + horizonLat;

    let clampedUv = saturate(uv);
    float lat;
    if (clampedUv.y < 0.5)
    {
        let coord = 1.0 - 2.0 * clampedUv.y;
        lat = horizonLat - coord * coord * belowRange;
    }
    else
    {
        let coord = 2.0 * clampedUv.y - 1.0;
        lat = horizonLat + coord * coord * aboveRange;
    }
    let phi = (clampedUv.x - 0.5) * 2.0 * pi;
    let cosLat = cos(lat);
    return float3(cosLat * cos(phi), sin(lat), cosLat * sin(phi));
}

public float2 skyViewDirToUv(float rIn, float3 dirLocal)
{
    let r = clampAtmosphereRadius(rIn);
    let vHorizon = sqrt(max((r - bottomRadius) * (r + bottomRadius), 0.0));
    let horizonLat = -asin(clamp(vHorizon / r, 0.0, 1.0));
    let aboveRange = 0.5 * pi - horizonLat;
    let belowRange = 0.5 * pi + horizonLat;

    let lat = asin(clamp(dirLocal.y, -1.0, 1.0));
    float v;
    if (lat < horizonLat)
    {
        let t = saturate((horizonLat - lat) / max(belowRange, 1e-6));
        v = 0.5 - 0.5 * sqrt(t);
    }
    else
    {
        let t = saturate((lat - horizonLat) / max(aboveRange, 1e-6));
        v = 0.5 + 0.5 * sqrt(t);
    }

    var phi = 0.0;
    if (abs(dirLocal.x) > 1e-7 || abs(dirLocal.z) > 1e-7)
    {
        phi = atan2(dirLocal.z, dirLocal.x);
    }
    let u = saturate(phi / (2.0 * pi) + 0.5);
    return float2(u, saturate(v));
}

public float2 equirectangularUv(float3 dir, float rotationRadians)
{
    let cosR = cos(rotationRadians);
    let sinR = sin(rotationRadians);
    let rotDir = float3(
        dir.x * cosR + dir.z * sinR,
        dir.y,
        -dir.x * sinR + dir.z * cosR);
    var phi = 0.0;
    if (abs(rotDir.x) > 1e-7 || abs(rotDir.z) > 1e-7)
    {
        phi = atan2(rotDir.z, rotDir.x);
    }
    let u = frac(phi / (2.0 * pi) + 0.5);
    let v = acos(clamp(rotDir.y, -1.0, 1.0)) / pi;
    return float2(u, v);
}
