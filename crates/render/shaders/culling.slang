module culling;

public struct MeshSpan
{
    public uint firstIndex;
    public uint indexCount;
    public int firstVertex;
    public uint resident;
    public float3 boundsCenter;
    public float boundsRadius;
}

public struct CullObject
{
    public float4 worldBounds;
    public uint instanceIndex;
    public uint meshIndex;
    public uint flags;
    public uint reserved;
}

public struct DrawIndexedIndirectArgs
{
    public uint indexCount;
    public uint instanceCount;
    public uint firstIndex;
    public int baseVertex;
    public uint firstInstance;

    public static DrawIndexedIndirectArgs empty()
    {
        return { 0u, 0u, 0u, 0, 0u };
    }

    public static DrawIndexedIndirectArgs of(MeshSpan mesh, uint instanceIndex)
    {
        return { mesh.indexCount, 1u, mesh.firstIndex, mesh.firstVertex, instanceIndex };
    }
}

public struct DrawLists
{
    public RWStructuredBuffer<DrawIndexedIndirectArgs> draws;
    public RWStructuredBuffer<Atomic<uint>> counts;
    public uint stride;

    public void emitCounted(uint list, DrawIndexedIndirectArgs draw)
    {
        let slot = counts[list].add(1u);
        if (slot < stride)
        {
            draws[list * stride + slot] = draw;
        }
    }

    public void writeSlot(uint list, uint id, DrawIndexedIndirectArgs draw)
    {
        draws[list * stride + id] = draw;
    }
}

public static const uint flagMirrored = 1u << 0u;
public static const uint flagResident = 1u << 2u;
public static const uint flagDynamic = 1u << 3u;
public static const uint cullMultiDrawCount = 1u << 1u;

public bool inFrustum(float4 planes[6], float3 center, float radius)
{
    for (uint i = 0u; i < 6u; i++)
    {
        let plane = planes[i];
        if (dot(plane.xyz, center) + plane.w < -radius)
        {
            return false;
        }
    }
    return true;
}
