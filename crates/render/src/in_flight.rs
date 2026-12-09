use std::{
    collections::VecDeque,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use thiserror::Error;
use tracing::warn;

use crate::device::Gpu;

const FRAMES_IN_FLIGHT: usize = 2;
const WAIT_LIMIT: Duration = Duration::from_secs(1);

#[derive(Debug, Error)]
pub(crate) enum SlotError {
    #[error("the GPU device was lost")]
    DeviceLost,
    #[error("the renderer is closing")]
    Closing,
    #[error("waiting for the GPU failed: {0}")]
    Poll(#[from] wgpu::PollError),
}

#[derive(Default)]
pub(crate) struct InFlight {
    submissions: VecDeque<wgpu::SubmissionIndex>,
}

impl InFlight {
    pub(crate) fn wait_for_slot(
        &mut self,
        gpu: &Gpu,
        closing: &AtomicBool,
    ) -> Result<(), SlotError> {
        while self.submissions.len() >= FRAMES_IN_FLIGHT {
            let Some(oldest) = self.submissions.front().cloned() else {
                break;
            };
            match gpu.device.poll(wgpu::PollType::Wait {
                submission_index: Some(oldest),
                timeout: Some(WAIT_LIMIT),
            }) {
                Ok(_) => {
                    self.submissions.pop_front();
                }
                Err(wgpu::PollError::Timeout) => {
                    warn!(limit = ?WAIT_LIMIT, "the GPU hasn't finished a frame in time");
                    if gpu.lost.is_lost() {
                        return Err(SlotError::DeviceLost);
                    }
                    if closing.load(Ordering::Acquire) {
                        return Err(SlotError::Closing);
                    }
                }
                Err(error) => {
                    if gpu.lost.is_lost() {
                        return Err(SlotError::DeviceLost);
                    }
                    return Err(SlotError::Poll(error));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn submitted(&mut self, index: wgpu::SubmissionIndex) {
        self.submissions.push_back(index);
    }
}
