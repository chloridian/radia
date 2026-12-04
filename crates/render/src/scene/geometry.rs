use std::mem;

use super::{Mesh, MeshId, SceneError, VertexAttributes};
use crate::{
    device::{ErrorScope, Gpu},
    memory::{GpuMemory, GpuSerial, MemoryCategory, Reservation, Submissions},
};

const INITIAL_VERTEX_CAPACITY: u32 = 1024;
const INITIAL_INDEX_CAPACITY: u32 = 3072;
const CAPACITY_ALIGNMENT: u32 = 1024;
pub(crate) const POSITION_STRIDE: u64 = size_of::<[f32; 3]>() as u64;
pub(crate) const ATTRIBUTE_STRIDE: u64 = size_of::<VertexAttributes>() as u64;
pub(crate) const INDEX_STRIDE: u64 = size_of::<u32>() as u64;

pub(crate) struct MeshSpan {
    pub(crate) first_vertex: u32,
    #[expect(dead_code)]
    pub(crate) vertex_count: u32,
    pub(crate) first_index: u32,
    pub(crate) index_count: u32,
    #[expect(dead_code)]
    pub(crate) bounds_center: [f32; 3],
    #[expect(dead_code)]
    pub(crate) bounds_radius: f32,
    pub(crate) resident: bool,
}

pub(crate) struct GeometryGrowthPlan {
    vertex_cap: Option<u32>,
    index_cap: Option<u32>,
}

impl GeometryGrowthPlan {
    pub(crate) fn reserve(
        &self,
        memory: &mut GpuMemory,
    ) -> Result<GeometryGrowthReservations, SceneError> {
        let mut staged =
            GeometryGrowthReservations { positions: None, attributes: None, indices: None };
        if let Some(vertex_cap) = self.vertex_cap {
            let pos_bytes = u64::from(vertex_cap).saturating_mul(POSITION_STRIDE);
            match memory.reserve("scene positions", MemoryCategory::Geometry, pos_bytes) {
                Ok(reservation) => staged.positions = Some(reservation),
                Err(error) => {
                    staged.release_unused(memory);
                    return Err(error.into());
                }
            }
            let attr_bytes = u64::from(vertex_cap).saturating_mul(ATTRIBUTE_STRIDE);
            match memory.reserve("scene attributes", MemoryCategory::Geometry, attr_bytes) {
                Ok(reservation) => staged.attributes = Some(reservation),
                Err(error) => {
                    staged.release_unused(memory);
                    return Err(error.into());
                }
            }
        }
        if let Some(index_cap) = self.index_cap {
            let idx_bytes = u64::from(index_cap).saturating_mul(INDEX_STRIDE);
            match memory.reserve("scene indices", MemoryCategory::Geometry, idx_bytes) {
                Ok(reservation) => staged.indices = Some(reservation),
                Err(error) => {
                    staged.release_unused(memory);
                    return Err(error.into());
                }
            }
        }
        Ok(staged)
    }

    pub(crate) fn create_buffers(&self, device: &wgpu::Device) -> StagedGeometryGrowth {
        let vertices = self.vertex_cap.map(|cap| {
            let positions = create_geometry_buffer(
                device,
                "scene positions",
                u64::from(cap).saturating_mul(POSITION_STRIDE),
                wgpu::BufferUsages::VERTEX,
            );
            let attributes = create_geometry_buffer(
                device,
                "scene attributes",
                u64::from(cap).saturating_mul(ATTRIBUTE_STRIDE),
                wgpu::BufferUsages::VERTEX,
            );
            (positions, attributes, cap)
        });
        let indices = self.index_cap.map(|cap| {
            let buffer = create_geometry_buffer(
                device,
                "scene indices",
                u64::from(cap).saturating_mul(INDEX_STRIDE),
                wgpu::BufferUsages::INDEX,
            );
            (buffer, cap)
        });
        StagedGeometryGrowth { vertices, indices }
    }
}

pub(crate) struct GeometryGrowthReservations {
    positions: Option<Reservation>,
    attributes: Option<Reservation>,
    indices: Option<Reservation>,
}

impl GeometryGrowthReservations {
    pub(crate) fn release_unused(self, memory: &mut GpuMemory) {
        if let Some(reservation) = self.positions {
            memory.release_unused(reservation);
        }
        if let Some(reservation) = self.attributes {
            memory.release_unused(reservation);
        }
        if let Some(reservation) = self.indices {
            memory.release_unused(reservation);
        }
    }

    pub(crate) fn release_after(self, memory: &mut GpuMemory, after: GpuSerial) {
        if let Some(reservation) = self.positions {
            memory.release_after(reservation, after);
        }
        if let Some(reservation) = self.attributes {
            memory.release_after(reservation, after);
        }
        if let Some(reservation) = self.indices {
            memory.release_after(reservation, after);
        }
    }
}

pub(crate) struct StagedGeometryGrowth {
    vertices: Option<(wgpu::Buffer, wgpu::Buffer, u32)>,
    indices: Option<(wgpu::Buffer, u32)>,
}

pub(crate) struct GeometryPool {
    pub(crate) positions: wgpu::Buffer,
    pub(crate) attributes: wgpu::Buffer,
    pub(crate) indices: wgpu::Buffer,
    vertex_len: u32,
    vertex_cap: u32,
    index_len: u32,
    index_cap: u32,
    positions_reservation: Reservation,
    attributes_reservation: Reservation,
    indices_reservation: Reservation,
}

impl GeometryPool {
    pub(crate) fn new(gpu: &Gpu, memory: &mut GpuMemory) -> Result<Self, SceneError> {
        let pos_bytes = u64::from(INITIAL_VERTEX_CAPACITY).saturating_mul(POSITION_STRIDE);
        let attr_bytes = u64::from(INITIAL_VERTEX_CAPACITY).saturating_mul(ATTRIBUTE_STRIDE);
        let idx_bytes = u64::from(INITIAL_INDEX_CAPACITY).saturating_mul(INDEX_STRIDE);

        let positions_reservation =
            memory.reserve("scene positions", MemoryCategory::Geometry, pos_bytes)?;
        let attributes_reservation =
            match memory.reserve("scene attributes", MemoryCategory::Geometry, attr_bytes) {
                Ok(reservation) => reservation,
                Err(error) => {
                    memory.release_unused(positions_reservation);
                    return Err(error.into());
                }
            };
        let indices_reservation =
            match memory.reserve("scene indices", MemoryCategory::Geometry, idx_bytes) {
                Ok(reservation) => reservation,
                Err(error) => {
                    memory.release_unused(positions_reservation);
                    memory.release_unused(attributes_reservation);
                    return Err(error.into());
                }
            };

        let scope = ErrorScope::push(&gpu.device);
        let positions = create_geometry_buffer(
            &gpu.device,
            "scene positions",
            pos_bytes,
            wgpu::BufferUsages::VERTEX,
        );
        let attributes = create_geometry_buffer(
            &gpu.device,
            "scene attributes",
            attr_bytes,
            wgpu::BufferUsages::VERTEX,
        );
        let indices = create_geometry_buffer(
            &gpu.device,
            "scene indices",
            idx_bytes,
            wgpu::BufferUsages::INDEX,
        );
        let scope_error = scope.pop();
        if gpu.lost.is_lost() {
            memory.release_unused(positions_reservation);
            memory.release_unused(attributes_reservation);
            memory.release_unused(indices_reservation);
            return Err(SceneError::DeviceLost);
        }
        if let Some(error) = scope_error {
            memory.release_unused(positions_reservation);
            memory.release_unused(attributes_reservation);
            memory.release_unused(indices_reservation);
            return Err(SceneError::Gpu(error.to_string()));
        }

        Ok(Self {
            positions,
            attributes,
            indices,
            vertex_len: 0,
            vertex_cap: INITIAL_VERTEX_CAPACITY,
            index_len: 0,
            index_cap: INITIAL_INDEX_CAPACITY,
            positions_reservation,
            attributes_reservation,
            indices_reservation,
        })
    }

    pub(crate) fn plan_growth(
        &self,
        meshes: &[(MeshId, Mesh)],
        max_buffer_size: u64,
    ) -> Result<GeometryGrowthPlan, SceneError> {
        let mut add_vertices = 0u32;
        let mut add_indices = 0u32;
        for (_, mesh) in meshes {
            let first_vertex = self
                .vertex_len
                .checked_add(add_vertices)
                .ok_or(SceneError::TooLarge { buffer: "position" })?;
            if i32::try_from(first_vertex).is_err() {
                return Err(SceneError::TooLarge { buffer: "position" });
            }
            let verts = u32::try_from(mesh.positions.len())
                .map_err(|_| SceneError::TooLarge { buffer: "position" })?;
            let inds = u32::try_from(mesh.indices.len())
                .map_err(|_| SceneError::TooLarge { buffer: "index" })?;
            add_vertices = add_vertices
                .checked_add(verts)
                .ok_or(SceneError::TooLarge { buffer: "position" })?;
            add_indices =
                add_indices.checked_add(inds).ok_or(SceneError::TooLarge { buffer: "index" })?;
        }
        let needed_vertices = self
            .vertex_len
            .checked_add(add_vertices)
            .ok_or(SceneError::TooLarge { buffer: "position" })?;
        let needed_indices = self
            .index_len
            .checked_add(add_indices)
            .ok_or(SceneError::TooLarge { buffer: "index" })?;

        let vertex_cap = if needed_vertices > self.vertex_cap {
            let cap = grown_capacity(self.vertex_cap, needed_vertices)
                .ok_or(SceneError::TooLarge { buffer: "position" })?;
            let pos_bytes = u64::from(cap)
                .checked_mul(POSITION_STRIDE)
                .filter(|&bytes| bytes <= max_buffer_size)
                .ok_or(SceneError::TooLarge { buffer: "position" })?;
            let attr_bytes = u64::from(cap)
                .checked_mul(ATTRIBUTE_STRIDE)
                .filter(|&bytes| bytes <= max_buffer_size)
                .ok_or(SceneError::TooLarge { buffer: "attribute" })?;
            let _ = (pos_bytes, attr_bytes);
            Some(cap)
        } else {
            None
        };

        let index_cap = if needed_indices > self.index_cap {
            let cap = grown_capacity(self.index_cap, needed_indices)
                .ok_or(SceneError::TooLarge { buffer: "index" })?;
            let idx_bytes = u64::from(cap)
                .checked_mul(INDEX_STRIDE)
                .filter(|&bytes| bytes <= max_buffer_size)
                .ok_or(SceneError::TooLarge { buffer: "index" })?;
            let _ = idx_bytes;
            Some(cap)
        } else {
            None
        };

        Ok(GeometryGrowthPlan { vertex_cap, index_cap })
    }

    pub(crate) fn commit_growth(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        submissions: &mut Submissions,
        staged: StagedGeometryGrowth,
        reservations: GeometryGrowthReservations,
    ) {
        if staged.vertices.is_none() && staged.indices.is_none() {
            return;
        }
        let copy_vertices = staged.vertices.is_some() && self.vertex_len > 0;
        let copy_indices = staged.indices.is_some() && self.index_len > 0;
        let serial = if copy_vertices || copy_indices {
            let mut encoder = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("geometry grow"),
            });
            if let Some((new_positions, new_attributes, _)) = &staged.vertices
                && self.vertex_len > 0
            {
                let pos_bytes = u64::from(self.vertex_len).saturating_mul(POSITION_STRIDE);
                let attr_bytes = u64::from(self.vertex_len).saturating_mul(ATTRIBUTE_STRIDE);
                encoder.copy_buffer_to_buffer(&self.positions, 0, new_positions, 0, pos_bytes);
                encoder.copy_buffer_to_buffer(&self.attributes, 0, new_attributes, 0, attr_bytes);
            }
            if let Some((new_indices, _)) = &staged.indices
                && self.index_len > 0
            {
                let idx_bytes = u64::from(self.index_len).saturating_mul(INDEX_STRIDE);
                encoder.copy_buffer_to_buffer(&self.indices, 0, new_indices, 0, idx_bytes);
            }
            let (serial, _) = submissions.submit(&gpu.queue, [encoder.finish()]);
            serial
        } else {
            submissions.last_submitted()
        };
        if let Some((new_positions, new_attributes, new_cap)) = staged.vertices {
            self.positions = new_positions;
            self.attributes = new_attributes;
            self.vertex_cap = new_cap;
            if let Some(reservation) = reservations.positions {
                let old = mem::replace(&mut self.positions_reservation, reservation);
                memory.release_after(old, serial);
            }
            if let Some(reservation) = reservations.attributes {
                let old = mem::replace(&mut self.attributes_reservation, reservation);
                memory.release_after(old, serial);
            }
        }
        if let Some((new_indices, new_cap)) = staged.indices {
            self.indices = new_indices;
            self.index_cap = new_cap;
            if let Some(reservation) = reservations.indices {
                let old = mem::replace(&mut self.indices_reservation, reservation);
                memory.release_after(old, serial);
            }
        }
    }

    pub(crate) fn allocate(&mut self, positions: &[[f32; 3]], indices: &[u32]) -> MeshSpan {
        let first_vertex = self.vertex_len;
        let vertex_count = u32::try_from(positions.len()).unwrap_or(0);
        let first_index = self.index_len;
        let index_count = u32::try_from(indices.len()).unwrap_or(0);
        self.vertex_len = self.vertex_len.saturating_add(vertex_count);
        self.index_len = self.index_len.saturating_add(index_count);
        let (bounds_center, bounds_radius) = compute_bounds(positions);
        MeshSpan {
            first_vertex,
            vertex_count,
            first_index,
            index_count,
            bounds_center,
            bounds_radius,
            resident: false,
        }
    }

    pub(crate) fn release_unused(self, memory: &mut GpuMemory) {
        memory.release_unused(self.positions_reservation);
        memory.release_unused(self.attributes_reservation);
        memory.release_unused(self.indices_reservation);
    }

    pub(crate) fn release(self, memory: &mut GpuMemory, after: GpuSerial) {
        memory.release_after(self.positions_reservation, after);
        memory.release_after(self.attributes_reservation, after);
        memory.release_after(self.indices_reservation, after);
    }
}

pub(crate) fn compute_bounds(positions: &[[f32; 3]]) -> ([f32; 3], f32) {
    let Some(&first) = positions.first() else {
        return ([0.0; 3], 0.0);
    };
    let mut min = first;
    let mut max = first;
    for &p in positions.iter().skip(1) {
        min[0] = min[0].min(p[0]);
        min[1] = min[1].min(p[1]);
        min[2] = min[2].min(p[2]);
        max[0] = max[0].max(p[0]);
        max[1] = max[1].max(p[1]);
        max[2] = max[2].max(p[2]);
    }
    let center =
        [0.5 * min[0] + 0.5 * max[0], 0.5 * min[1] + 0.5 * max[1], 0.5 * min[2] + 0.5 * max[2]];
    let mut radius_sq = 0.0f32;
    for &p in positions {
        let dx = p[0] - center[0];
        let dy = p[1] - center[1];
        let dz = p[2] - center[2];
        radius_sq = radius_sq.max(dx * dx + dy * dy + dz * dz);
    }
    (center, radius_sq.sqrt())
}

fn grown_capacity(cap: u32, needed: u32) -> Option<u32> {
    let target = cap.checked_add(cap / 2).map_or(needed, |scaled| needed.max(scaled));
    target.checked_next_multiple_of(CAPACITY_ALIGNMENT)
}

fn create_geometry_buffer(
    device: &wgpu::Device,
    label: &'static str,
    size: u64,
    usage: wgpu::BufferUsages,
) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size,
        usage: usage | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_bounds_covers_every_vertex() {
        assert_eq!(compute_bounds(&[]), ([0.0; 3], 0.0));

        let single = [[3.5, -2.0, 1.25]];
        let (center, radius) = compute_bounds(&single);
        assert_eq!(center, [3.5, -2.0, 1.25]);
        assert_eq!(radius, 0.0);

        let asymmetric = [
            [-1.0, 0.0, 0.0],
            [5.0, 0.0, 0.0],
            [2.0, 4.0, -3.0],
            [2.0, -2.0, 7.0],
            [0.5, 1.5, 2.5],
        ];
        let (center, radius) = compute_bounds(&asymmetric);
        assert_eq!(center, [2.0, 1.0, 2.0]);
        assert!(radius > 0.0);
        for p in asymmetric {
            let dx = p[0] - center[0];
            let dy = p[1] - center[1];
            let dz = p[2] - center[2];
            let dist = (dx * dx + dy * dy + dz * dz).sqrt();
            assert!(dist <= radius + 1e-5, "point {p:?} distance {dist} exceeds radius {radius}");
        }
    }

    #[test]
    fn grown_capacity_grows_smoothly_and_aligns() {
        let cases = [
            (1024, 1025, Some(2048)),
            (1024, 5000, Some(5120)),
            (3072, 3073, Some(5120)),
            (1024, 1024, Some(2048)),
            (0, 1, Some(1024)),
            (u32::MAX, u32::MAX, None),
            (1024, u32::MAX, None),
            (3_000_000_000, 3_000_000_500, Some(3_000_000_512)),
        ];
        for (cap, needed, expected) in cases {
            assert_eq!(grown_capacity(cap, needed), expected, "cap={cap} needed={needed}");
        }
    }
}
