module fullscreen;

public struct FullscreenOutput
{
    public float4 position : SV_Position;
    public float2 uv : TEXCOORD0;
}

public FullscreenOutput fullscreenVertex(uint index)
{
    let uv = float2(float((index << 1u) & 2u), float(index & 2u));
    FullscreenOutput output;
    output.position = float4(uv * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    output.uv = uv;
    return output;
}
