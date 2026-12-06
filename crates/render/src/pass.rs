use std::ops::Range;

use profiler::PassStats;

pub struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    topology: wgpu::PrimitiveTopology,
}

impl Pipeline {
    pub(crate) fn new(device: &wgpu::Device, desc: &wgpu::RenderPipelineDescriptor<'_>) -> Self {
        Self { pipeline: device.create_render_pipeline(desc), topology: desc.primitive.topology }
    }
}

pub struct PassEncoder<'e> {
    pass: wgpu::RenderPass<'e>,
    topology: wgpu::PrimitiveTopology,
    state_changed: bool,
    stats: PassStats,
}

impl<'e> PassEncoder<'e> {
    pub(crate) fn new(pass: wgpu::RenderPass<'e>) -> Self {
        Self {
            pass,
            topology: wgpu::PrimitiveTopology::TriangleList,
            state_changed: true,
            stats: PassStats::default(),
        }
    }

    pub(crate) fn finish(self) -> PassStats {
        self.stats
    }

    pub fn set_pipeline(&mut self, pipeline: &Pipeline) {
        self.pass.set_pipeline(&pipeline.pipeline);
        self.topology = pipeline.topology;
        self.state_changed = true;
        self.stats.pipeline_switches = self.stats.pipeline_switches.saturating_add(1);
    }

    pub fn set_bind_group(&mut self, index: u32, group: &wgpu::BindGroup) {
        self.pass.set_bind_group(index, group, &[]);
        self.state_changed = true;
    }

    pub fn set_vertex_buffer(&mut self, slot: u32, buffer: wgpu::BufferSlice<'_>) {
        self.pass.set_vertex_buffer(slot, buffer);
        self.state_changed = true;
    }

    pub fn set_index_buffer(&mut self, buffer: wgpu::BufferSlice<'_>, format: wgpu::IndexFormat) {
        self.pass.set_index_buffer(buffer, format);
        self.state_changed = true;
    }

    pub fn set_viewport(&mut self, [x, y, width, height]: [f32; 4]) {
        self.pass.set_viewport(x, y, width, height, 0.0, 1.0);
    }

    pub fn draw(&mut self, vertices: Range<u32>, instances: Range<u32>) {
        self.count(vertices.len(), instances.len());
        self.pass.draw(vertices, instances);
    }

    pub fn draw_indexed(&mut self, indices: Range<u32>, base_vertex: i32, instances: Range<u32>) {
        self.count(indices.len(), instances.len());
        self.pass.draw_indexed(indices, base_vertex, instances);
    }

    pub fn draw_indexed_indirect(&mut self, indirect_buffer: &wgpu::Buffer, indirect_offset: u64) {
        self.count_indirect();
        self.pass.draw_indexed_indirect(indirect_buffer, indirect_offset);
    }

    pub fn multi_draw_indexed_indirect_count(
        &mut self,
        indirect_buffer: &wgpu::Buffer,
        indirect_offset: u64,
        count_buffer: &wgpu::Buffer,
        count_offset: u64,
        max_count: u32,
    ) {
        self.count_indirect();
        self.pass.multi_draw_indexed_indirect_count(
            indirect_buffer,
            indirect_offset,
            count_buffer,
            count_offset,
            max_count,
        );
    }

    fn count_indirect(&mut self) {
        let stats = &mut self.stats;
        stats.draw_calls = stats.draw_calls.saturating_add(1);
        if self.state_changed {
            stats.batches = stats.batches.saturating_add(1);
            self.state_changed = false;
        }
    }

    fn count(&mut self, vertices: usize, instances: usize) {
        let vertices = vertices as u64;
        let instances = instances as u64;
        let stats = &mut self.stats;
        stats.draw_calls = stats.draw_calls.saturating_add(1);
        if self.state_changed {
            stats.batches = stats.batches.saturating_add(1);
            self.state_changed = false;
        }
        stats.vertices = stats.vertices.saturating_add(vertices.saturating_mul(instances));
        let triangles = triangles(self.topology, vertices).saturating_mul(instances);
        stats.triangles = stats.triangles.saturating_add(triangles);
    }
}

fn triangles(topology: wgpu::PrimitiveTopology, vertices: u64) -> u64 {
    match topology {
        wgpu::PrimitiveTopology::TriangleList => vertices / 3,
        wgpu::PrimitiveTopology::TriangleStrip => vertices.saturating_sub(2),
        wgpu::PrimitiveTopology::PointList
        | wgpu::PrimitiveTopology::LineList
        | wgpu::PrimitiveTopology::LineStrip => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn triangles_follow_topology() {
        let cases = [
            (wgpu::PrimitiveTopology::TriangleList, 9, 3),
            (wgpu::PrimitiveTopology::TriangleList, 2, 0),
            (wgpu::PrimitiveTopology::TriangleStrip, 5, 3),
            (wgpu::PrimitiveTopology::TriangleStrip, 1, 0),
            (wgpu::PrimitiveTopology::LineList, 6, 0),
        ];
        for (topology, vertices, expected) in cases {
            assert_eq!(triangles(topology, vertices), expected, "{topology:?} {vertices}");
        }
    }
}
