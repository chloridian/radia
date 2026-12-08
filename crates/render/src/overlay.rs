use std::{
    mem,
    panic::{self, AssertUnwindSafe},
};

use profiler::{GpuMarker, PassStats};
use thiserror::Error;
use tracing::warn;

use crate::{
    device::Gpu,
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    timing::FrameQueries,
};

pub struct OverlayGpu<'g> {
    pub device: &'g wgpu::Device,
    pub queue: &'g wgpu::Queue,
    pub encoder: &'g mut wgpu::CommandEncoder,
    memory: &'g mut GpuMemory,
    last_submitted: GpuSerial,
}

impl OverlayGpu<'_> {
    pub fn reserve(&mut self, name: &'static str, bytes: u64) -> Result<Reservation, MemoryError> {
        self.memory.reserve(name, MemoryCategory::Overlay, bytes)
    }

    pub fn release(&mut self, reservation: Reservation) {
        self.memory.release_after(reservation, self.last_submitted);
    }

    pub fn release_unused(&mut self, reservation: Reservation) {
        self.memory.release_unused(reservation);
    }
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum OverlayError {
    #[error("the overlay failed: {0}")]
    Failed(String),
    #[error("the overlay panicked during {0}")]
    Panicked(&'static str),
}

pub trait Overlay: Send + 'static {
    type Frame: Send;

    fn rebuild(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
    ) -> Result<(), OverlayError>;
    fn record(&mut self, frame: &Self::Frame) -> Result<(), OverlayError>;
    fn apply(&mut self, gpu: OverlayGpu<'_>, frame: &Self::Frame) -> Result<(), OverlayError>;
    fn draw(&mut self, pass: &mut wgpu::RenderPass<'static>, frame: &Self::Frame) -> PassStats;
    fn finish(&mut self, frame: &Self::Frame);
    fn device_lost(&mut self);
}

pub(crate) struct OverlayPass<'p> {
    pub(crate) texture: &'p wgpu::Texture,
    pub(crate) load: wgpu::LoadOp<wgpu::Color>,
    pub(crate) marker: GpuMarker,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Ready { format: wgpu::TextureFormat, retried: bool },
    NeedsRebuild { retried: bool },
    Hidden,
}

impl State {
    fn on_failure(self) -> Self {
        match self {
            Self::Ready { retried, .. } | Self::NeedsRebuild { retried } => {
                if retried {
                    Self::Hidden
                } else {
                    Self::NeedsRebuild { retried: true }
                }
            }
            Self::Hidden => Self::Hidden,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FramePhase {
    Idle,
    Recorded,
    RecordFailed,
    Applied,
}

struct DrawContext<'a> {
    encoder: &'a mut wgpu::CommandEncoder,
    queries: Option<&'a mut FrameQueries>,
    memory: &'a mut GpuMemory,
    timed: bool,
}

pub(crate) struct OverlayHost<O: Overlay> {
    overlay: O,
    state: State,
    phase: FramePhase,
}

impl<O: Overlay> OverlayHost<O> {
    pub(crate) fn new(overlay: O) -> Self {
        Self { overlay, state: State::NeedsRebuild { retried: false }, phase: FramePhase::Idle }
    }

    pub(crate) fn record(&mut self, frame: &O::Frame) -> Result<(), OverlayError> {
        if self.state == State::Hidden {
            return Ok(());
        }
        if self.phase == FramePhase::Recorded
            && let State::Ready { retried, .. } = self.state
        {
            self.state = State::NeedsRebuild { retried };
        }
        let result = catch("record", || self.overlay.record(frame));
        if result.is_err() {
            self.phase = FramePhase::RecordFailed;
            self.state = self.state.on_failure();
        } else {
            self.phase = FramePhase::Recorded;
        }
        result
    }

    pub(crate) fn draw(
        &mut self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        pass: OverlayPass<'_>,
        frame: &O::Frame,
        queries: Option<&mut FrameQueries>,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
    ) -> Result<(), OverlayError> {
        profiler::scope!("Overlay.Draw", ui);
        let format = pass.texture.format();
        let mut context = DrawContext { encoder, queries, memory, timed: false };
        self.draw_with(
            format,
            gpu.lost.is_lost(),
            &mut context,
            |overlay, _| overlay.rebuild(&gpu.device, &gpu.queue, format),
            |overlay, context| {
                overlay.apply(
                    OverlayGpu {
                        device: &gpu.device,
                        queue: &gpu.queue,
                        encoder: context.encoder,
                        memory: context.memory,
                        last_submitted,
                    },
                    frame,
                )
            },
            |overlay, context| {
                let view = pass.texture.create_view(&wgpu::TextureViewDescriptor::default());
                let timestamps =
                    context.queries.as_deref_mut().and_then(|queries| queries.pass(pass.marker, 0));
                context.timed = timestamps.is_some();
                let mut render_pass = context
                    .encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some(pass.marker.name),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations { load: pass.load, store: wgpu::StoreOp::Store },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: timestamps,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    })
                    .forget_lifetime();
                let stats = overlay.draw(&mut render_pass, frame);
                if context.timed
                    && let Some(queries) = context.queries.as_deref_mut()
                {
                    queries.stats(stats);
                }
                Ok(())
            },
            |context| {
                if context.timed
                    && let Some(queries) = context.queries.as_deref_mut()
                {
                    queries.forget_last();
                }
            },
        )
    }

    pub(crate) fn finish(&mut self, frame: &O::Frame) -> Result<(), OverlayError> {
        if self.phase != FramePhase::Applied {
            return Ok(());
        }
        self.phase = FramePhase::Idle;
        let overlay = &mut self.overlay;
        let result = catch("finish", || {
            overlay.finish(frame);
            Ok(())
        });
        if result.is_err() {
            self.state = State::Hidden;
        }
        result
    }

    pub(crate) fn device_lost(&mut self) {
        self.phase = FramePhase::Idle;
        let overlay = &mut self.overlay;
        match catch("device_lost", || {
            overlay.device_lost();
            Ok(())
        }) {
            Ok(()) => self.state = State::NeedsRebuild { retried: false },
            Err(error) => {
                warn!(%error, "the overlay couldn't handle the lost device");
                self.state = State::Hidden;
            }
        }
    }

    fn draw_with<C>(
        &mut self,
        format: wgpu::TextureFormat,
        device_lost: bool,
        context: &mut C,
        rebuild: impl FnOnce(&mut O, &mut C) -> Result<(), OverlayError>,
        apply: impl FnOnce(&mut O, &mut C) -> Result<(), OverlayError>,
        draw: impl FnOnce(&mut O, &mut C) -> Result<(), OverlayError>,
        on_draw_error: impl FnOnce(&mut C),
    ) -> Result<(), OverlayError> {
        if mem::replace(&mut self.phase, FramePhase::Idle) == FramePhase::RecordFailed {
            return Ok(());
        }
        if let State::Ready { format: current, retried } = self.state
            && current != format
        {
            self.state = State::NeedsRebuild { retried };
        }
        if let State::NeedsRebuild { retried } = self.state {
            let overlay = &mut self.overlay;
            match catch("rebuild", || rebuild(overlay, context)) {
                Ok(()) => self.state = State::Ready { format, retried },
                Err(error) => {
                    self.state = State::Hidden;
                    return Err(error);
                }
            }
        }
        if self.state == State::Hidden {
            return Ok(());
        }
        self.phase = FramePhase::Applied;
        let overlay = &mut self.overlay;
        let result = catch("apply", || apply(overlay, context)).and_then(|()| {
            let drawn = catch("draw", || draw(overlay, context));
            if drawn.is_err() {
                on_draw_error(context);
            }
            drawn
        });
        if result.is_err() && !device_lost {
            self.state = self.state.on_failure();
        }
        result
    }
}

fn catch(
    stage: &'static str,
    call: impl FnOnce() -> Result<(), OverlayError>,
) -> Result<(), OverlayError> {
    panic::catch_unwind(AssertUnwindSafe(call)).unwrap_or(Err(OverlayError::Panicked(stage)))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Bgra8Unorm;

    #[derive(Clone, Copy, Default)]
    enum Outcome {
        #[default]
        Ok,
        Fail,
        Panic,
    }

    #[derive(Default)]
    struct FakeOverlay {
        record_outcome: Outcome,
        rebuild_outcome: Outcome,
        apply_outcome: Outcome,
        draw_outcome: Outcome,
        rebuilds: usize,
        applies: usize,
        draws: usize,
        finishes: usize,
        device_losses: usize,
    }

    impl FakeOverlay {
        fn run(outcome: Outcome) -> Result<(), OverlayError> {
            match outcome {
                Outcome::Ok => Ok(()),
                Outcome::Fail => Err(OverlayError::Failed("boom".to_owned())),
                Outcome::Panic => panic!("boom"),
            }
        }
    }

    impl Overlay for FakeOverlay {
        type Frame = ();

        fn rebuild(
            &mut self,
            _: &wgpu::Device,
            _: &wgpu::Queue,
            _: wgpu::TextureFormat,
        ) -> Result<(), OverlayError> {
            Ok(())
        }

        fn record(&mut self, _: &()) -> Result<(), OverlayError> {
            Self::run(self.record_outcome)
        }

        fn apply(&mut self, _: OverlayGpu<'_>, _: &()) -> Result<(), OverlayError> {
            Ok(())
        }

        fn draw(&mut self, _: &mut wgpu::RenderPass<'static>, _: &()) -> PassStats {
            PassStats::default()
        }

        fn finish(&mut self, _: &()) {
            self.finishes += 1;
        }

        fn device_lost(&mut self) {
            self.device_losses += 1;
        }
    }

    fn draw(host: &mut OverlayHost<FakeOverlay>) -> (Result<(), OverlayError>, bool) {
        let mut forgotten = false;
        let result = host.draw_with(
            FORMAT,
            false,
            &mut forgotten,
            |overlay, _| {
                overlay.rebuilds += 1;
                FakeOverlay::run(overlay.rebuild_outcome)
            },
            |overlay, _| {
                overlay.applies += 1;
                FakeOverlay::run(overlay.apply_outcome)
            },
            |overlay, _| {
                overlay.draws += 1;
                FakeOverlay::run(overlay.draw_outcome)
            },
            |forgotten| *forgotten = true,
        );
        (result, forgotten)
    }

    #[test]
    fn apply_or_draw_panic_rebuilds_once_then_hides() {
        for panic_in_draw in [false, true] {
            let mut host = OverlayHost::new(FakeOverlay {
                apply_outcome: if panic_in_draw { Outcome::Ok } else { Outcome::Panic },
                draw_outcome: if panic_in_draw { Outcome::Panic } else { Outcome::Ok },
                ..FakeOverlay::default()
            });
            let expected = OverlayError::Panicked(if panic_in_draw { "draw" } else { "apply" });

            host.record(&()).unwrap();
            let (first, forgotten) = draw(&mut host);
            assert_eq!(first, Err(expected.clone()));
            assert_eq!(forgotten, panic_in_draw);
            assert_eq!(host.state, State::NeedsRebuild { retried: true });
            host.finish(&()).unwrap();

            host.record(&()).unwrap();
            let (second, _) = draw(&mut host);
            assert_eq!(second, Err(expected));
            assert_eq!(host.state, State::Hidden);
            host.finish(&()).unwrap();

            host.record(&()).unwrap();
            let (third, _) = draw(&mut host);
            assert_eq!(third, Ok(()));
            host.finish(&()).unwrap();

            assert_eq!(host.overlay.rebuilds, 2);
            assert_eq!(host.overlay.applies, 2);
            assert_eq!(host.overlay.finishes, 2);
        }
    }

    #[test]
    fn missed_draw_triggers_rebuild() {
        let mut host = OverlayHost::new(FakeOverlay::default());
        host.record(&()).unwrap();
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.rebuilds, 1);

        host.record(&()).unwrap();

        host.record(&()).unwrap();
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.rebuilds, 2);
    }

    #[test]
    fn finish_runs_only_when_apply_ran() {
        let mut host = OverlayHost::new(FakeOverlay {
            rebuild_outcome: Outcome::Fail,
            ..FakeOverlay::default()
        });
        host.record(&()).unwrap();
        assert!(draw(&mut host).0.is_err());
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.finishes, 0);

        let mut host = OverlayHost::new(FakeOverlay::default());
        host.record(&()).unwrap();
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.finishes, 1);

        host.overlay.record_outcome = Outcome::Fail;
        assert!(host.record(&()).is_err());
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.applies, 1);
        assert_eq!(host.overlay.draws, 1);
        assert_eq!(host.overlay.finishes, 1);
        assert_eq!(host.state, State::NeedsRebuild { retried: true });

        host.overlay.record_outcome = Outcome::Ok;
        host.record(&()).unwrap();
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.rebuilds, 2);
        assert_eq!(host.overlay.finishes, 2);

        host.overlay.record_outcome = Outcome::Fail;
        assert!(host.record(&()).is_err());
        assert_eq!(host.state, State::Hidden);
    }

    #[test]
    fn device_lost_resets_state_for_rebuild() {
        let mut host = OverlayHost::new(FakeOverlay::default());
        host.record(&()).unwrap();
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.rebuilds, 1);

        host.device_lost();
        assert_eq!(host.overlay.device_losses, 1);
        assert_eq!(host.state, State::NeedsRebuild { retried: false });

        host.record(&()).unwrap();
        assert_eq!(draw(&mut host).0, Ok(()));
        host.finish(&()).unwrap();
        assert_eq!(host.overlay.rebuilds, 2);
    }
}
