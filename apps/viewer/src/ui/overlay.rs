use std::{collections::HashMap, mem};

use egui::{ClippedPrimitive, Rect, TextureId, epaint::Primitive};
use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};
use profiler::PassStats;
use render::{Overlay, OverlayError, OverlayGpu, Reservation};

use crate::ui::textures::{self, TextureChanges, TextureCopies};

pub struct UiFrame {
    pub primitives: Vec<ClippedPrimitive>,
    pub textures: TextureChanges,
    pub screen: ScreenDescriptor,
}

#[derive(Default)]
pub struct EguiOverlay {
    renderer: Option<Renderer>,
    copies: TextureCopies,
    pending_free: Vec<TextureId>,
    reservations: HashMap<TextureId, Reservation>,
    freed: Vec<Reservation>,
    rebuilt: bool,
}

impl EguiOverlay {
    fn free_copies(&mut self, ids: &[TextureId]) {
        self.copies.free(ids);
        for id in ids {
            if let Some(reservation) = self.reservations.remove(id) {
                self.freed.push(reservation);
            }
        }
    }

    fn reserve_batch(
        gpu: &mut OverlayGpu<'_>,
        entries: impl IntoIterator<Item = (TextureId, u64)>,
    ) -> Result<Vec<(TextureId, Reservation)>, OverlayError> {
        let mut reserved = Vec::new();
        for (id, bytes) in entries {
            match gpu.reserve("egui texture", bytes) {
                Ok(reservation) => reserved.push((id, reservation)),
                Err(error) => {
                    for (_, reservation) in reserved {
                        gpu.release_unused(reservation);
                    }
                    return Err(OverlayError::Failed(error.to_string()));
                }
            }
        }
        Ok(reserved)
    }
}

impl Overlay for EguiOverlay {
    type Frame = UiFrame;

    fn rebuild(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Result<(), OverlayError> {
        self.renderer = None;
        self.freed.extend(self.reservations.drain().map(|(_, reservation)| reservation));
        let mut renderer = Renderer::new(device, format, RendererOptions::default());
        for (id, delta) in self.copies.deltas() {
            renderer.update_texture(device, queue, id, &delta);
        }
        self.renderer = Some(renderer);
        self.rebuilt = true;
        Ok(())
    }

    fn record(&mut self, frame: &UiFrame) -> Result<(), OverlayError> {
        let pending = mem::take(&mut self.pending_free);
        if !pending.is_empty() {
            self.free_copies(&pending);
        }
        self.rebuilt = false;
        if let Err(error) = self.copies.record(&frame.textures) {
            self.free_copies(frame.textures.free());
            return Err(OverlayError::Failed(error.to_string()));
        }
        self.pending_free.extend_from_slice(frame.textures.free());
        Ok(())
    }

    fn apply(&mut self, mut gpu: OverlayGpu<'_>, frame: &UiFrame) -> Result<(), OverlayError> {
        for reservation in self.freed.drain(..) {
            gpu.release(reservation);
        }
        if self.renderer.is_none() {
            return Err(OverlayError::Failed("the egui renderer is missing".to_owned()));
        }
        let rebuilt = mem::take(&mut self.rebuilt);
        if rebuilt {
            let reserved = Self::reserve_batch(&mut gpu, self.copies.sizes())?;
            for (id, reservation) in reserved {
                if let Some(old) = self.reservations.insert(id, reservation) {
                    gpu.release(old);
                }
            }
        } else {
            let reserved = Self::reserve_batch(
                &mut gpu,
                frame
                    .textures
                    .set()
                    .iter()
                    .filter(|(_, delta)| delta.pos.is_none())
                    .map(|(id, delta)| (*id, textures::delta_bytes(delta))),
            )?;
            let Some(renderer) = self.renderer.as_mut() else {
                for (_, reservation) in reserved {
                    gpu.release_unused(reservation);
                }
                return Err(OverlayError::Failed("the egui renderer is missing".to_owned()));
            };
            for (id, delta) in frame.textures.set() {
                renderer.update_texture(gpu.device, gpu.queue, *id, delta);
            }
            for (id, reservation) in reserved {
                if let Some(old) = self.reservations.insert(id, reservation) {
                    gpu.release(old);
                }
            }
        }
        let renderer = self
            .renderer
            .as_mut()
            .ok_or_else(|| OverlayError::Failed("the egui renderer is missing".to_owned()))?;
        let callbacks = renderer.update_buffers(
            gpu.device,
            gpu.queue,
            gpu.encoder,
            &frame.primitives,
            &frame.screen,
        );
        if callbacks.is_empty() {
            Ok(())
        } else {
            Err(OverlayError::Failed("egui paint callbacks aren't supported".to_owned()))
        }
    }

    fn draw(&mut self, pass: &mut wgpu::RenderPass<'static>, frame: &UiFrame) -> PassStats {
        let Some(renderer) = &self.renderer else {
            return PassStats::default();
        };
        renderer.render(pass, &frame.primitives, &frame.screen);
        stats(&frame.primitives, &frame.screen)
    }

    fn finish(&mut self, frame: &UiFrame) {
        if let Some(renderer) = &mut self.renderer {
            for id in frame.textures.free() {
                renderer.free_texture(id);
            }
        }
        self.free_copies(frame.textures.free());
        self.pending_free.clear();
    }

    fn device_lost(&mut self) {
        self.renderer = None;
        self.reservations.clear();
        self.freed.clear();
        self.rebuilt = false;
    }
}

fn stats(primitives: &[ClippedPrimitive], screen: &ScreenDescriptor) -> PassStats {
    let mut stats = PassStats::default();
    for primitive in primitives {
        let Primitive::Mesh(mesh) = &primitive.primitive else {
            continue;
        };
        if !visible(primitive.clip_rect, screen) {
            continue;
        }
        let indices = mesh.indices.len() as u64;
        stats.draw_calls = stats.draw_calls.saturating_add(1);
        stats.vertices = stats.vertices.saturating_add(indices);
        stats.triangles = stats.triangles.saturating_add(indices / 3);
    }
    stats.batches = stats.draw_calls;
    stats.pipeline_switches = u32::from(stats.draw_calls > 0);
    stats
}

fn visible(clip: Rect, screen: &ScreenDescriptor) -> bool {
    let scale = screen.pixels_per_point;
    let [width, height] = screen.size_in_pixels.map(|side| side as f32);
    let left = (clip.min.x * scale).round().clamp(0.0, width);
    let right = (clip.max.x * scale).round().clamp(left, width);
    let top = (clip.min.y * scale).round().clamp(0.0, height);
    let bottom = (clip.max.y * scale).round().clamp(top, height);
    right > left && bottom > top
}

#[cfg(test)]
mod tests {
    use egui::{Pos2, epaint::Mesh};

    use super::*;

    fn mesh(clip: [f32; 4], indices: usize) -> ClippedPrimitive {
        let [left, top, right, bottom] = clip;
        ClippedPrimitive {
            clip_rect: Rect::from_min_max(Pos2::new(left, top), Pos2::new(right, bottom)),
            primitive: Primitive::Mesh(Mesh { indices: vec![0; indices], ..Mesh::default() }),
        }
    }

    #[test]
    fn stats_count_meshes_egui_draws() {
        let screen = ScreenDescriptor { size_in_pixels: [100, 100], pixels_per_point: 2.0 };
        let primitives = [
            mesh([0.0, 0.0, 10.0, 10.0], 6),
            mesh([5.0, 5.0, 5.0, 20.0], 30),
            mesh([60.0, 0.0, 80.0, 10.0], 9),
            mesh([0.0, 0.0, 50.0, 50.0], 3),
        ];
        let expected = PassStats {
            draw_calls: 2,
            batches: 2,
            pipeline_switches: 1,
            triangles: 3,
            vertices: 9,
        };
        assert_eq!(stats(&primitives, &screen), expected);
        assert_eq!(stats(&[], &screen), PassStats::default());
    }
}
