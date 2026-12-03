use std::time::{Duration, Instant};

use render::{DeviceGeneration, FrameId, NotReady, Ready};

const OCCLUDED_RETRY: Duration = Duration::from_millis(250);

pub struct FrameClock {
    next: FrameId,
    generation: Option<DeviceGeneration>,
    waiting: Option<FrameId>,
    interval: Option<Duration>,
    wake_at: Option<Instant>,
}

impl FrameClock {
    pub fn new() -> Self {
        Self {
            next: FrameId::FIRST,
            generation: None,
            waiting: None,
            interval: None,
            wake_at: None,
        }
    }

    pub fn device_ready(&mut self, generation: DeviceGeneration) {
        self.generation = Some(generation);
    }

    pub fn device_lost(&mut self) {
        self.generation = None;
    }

    pub fn limit(&mut self, fps: Option<u32>) {
        self.interval = fps.map(|fps| Duration::from_secs(1) / fps.max(1));
    }

    pub fn begin(&mut self, now: Instant) -> Option<(FrameId, DeviceGeneration)> {
        let generation = self.generation?;
        if self.waiting.is_some() || self.wake_at.is_some_and(|at| now < at) {
            return None;
        }
        self.wake_at = self.interval.map(|interval| {
            let on_time = self.wake_at.filter(|&at| now.duration_since(at) < interval);
            on_time.unwrap_or(now) + interval
        });
        let frame = self.next;
        self.next = frame.next();
        self.waiting = Some(frame);
        Some((frame, generation))
    }

    pub fn ready(&mut self, ready: &Ready, now: Instant) -> bool {
        if self.waiting != Some(ready.frame) {
            return false;
        }
        self.waiting = None;
        if ready.result == Err(NotReady::Occluded) {
            self.wake_at = Some(now + OCCLUDED_RETRY);
        }
        true
    }

    pub fn is_waiting(&self) -> bool {
        self.waiting.is_some()
    }

    pub fn next_frame(&self) -> FrameId {
        self.next
    }

    pub fn wake_at(&self) -> Option<Instant> {
        if self.generation.is_none() || self.waiting.is_some() {
            return None;
        }
        self.wake_at
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_at_is_none_while_waiting_or_without_device() {
        let mut clock = FrameClock::new();
        let start = Instant::now();
        clock.limit(Some(60));
        assert_eq!(clock.wake_at(), None);
        clock.device_ready(DeviceGeneration::FIRST);
        let (frame, generation) = clock.begin(start).unwrap();
        assert_eq!(clock.wake_at(), None);
        assert!(clock.ready(&Ready { frame, generation, result: Ok(()) }, start));
        assert!(clock.wake_at().is_some());
        clock.device_lost();
        assert_eq!(clock.wake_at(), None);
    }

    #[test]
    fn begin_is_blocked_before_ready_and_after_loss() {
        let mut clock = FrameClock::new();
        let now = Instant::now();
        assert_eq!(clock.begin(now), None);

        clock.device_ready(DeviceGeneration::FIRST);
        let (frame, generation) = clock.begin(now).unwrap();
        assert!(clock.ready(&Ready { frame, generation, result: Ok(()) }, now));

        clock.device_lost();
        assert_eq!(clock.begin(now + Duration::from_secs(1)), None);
    }

    #[test]
    fn single_in_flight_blocks_begin_and_rejects_wrong_frame() {
        let mut clock = FrameClock::new();
        let now = Instant::now();
        clock.device_ready(DeviceGeneration::FIRST);
        let (first, generation) = clock.begin(now).unwrap();

        assert_eq!(clock.begin(now + Duration::from_secs(1)), None);
        assert!(!clock.ready(&Ready { frame: first.next(), generation, result: Ok(()) }, now));
        assert_eq!(clock.begin(now + Duration::from_secs(1)), None);

        assert!(clock.ready(&Ready { frame: first, generation, result: Ok(()) }, now));
        let (second, _) = clock.begin(now).unwrap();
        assert_eq!(second, first.next());
    }

    #[test]
    fn occluded_backs_off_for_250ms() {
        let mut clock = FrameClock::new();
        let start = Instant::now();
        clock.device_ready(DeviceGeneration::FIRST);
        let (frame, generation) = clock.begin(start).unwrap();

        assert!(clock.ready(&Ready { frame, generation, result: Err(NotReady::Occluded) }, start,));
        assert_eq!(clock.wake_at(), Some(start + OCCLUDED_RETRY));
        assert_eq!(clock.begin(start + OCCLUDED_RETRY - Duration::from_millis(1)), None);
        assert!(clock.begin(start + OCCLUDED_RETRY).is_some());
    }

    #[test]
    fn frame_limit_keeps_cadence_and_resets_after_stall() {
        let mut clock = FrameClock::new();
        let start = Instant::now();
        let interval = Duration::from_secs(1) / 60;
        clock.device_ready(DeviceGeneration::FIRST);
        clock.limit(Some(60));

        let (frame, generation) = clock.begin(start).unwrap();
        assert!(clock.ready(&Ready { frame, generation, result: Ok(()) }, start));
        assert_eq!(clock.wake_at(), Some(start + interval));
        assert_eq!(clock.begin(start + interval - Duration::from_millis(1)), None);

        let slight_delay = start + interval + Duration::from_millis(2);
        let (frame, generation) = clock.begin(slight_delay).unwrap();
        assert!(clock.ready(&Ready { frame, generation, result: Ok(()) }, slight_delay));
        assert_eq!(clock.wake_at(), Some(start + interval * 2));

        let stalled = start + interval * 5;
        let (frame, generation) = clock.begin(stalled).unwrap();
        assert!(clock.ready(&Ready { frame, generation, result: Ok(()) }, stalled));
        assert_eq!(clock.wake_at(), Some(stalled + interval));
    }
}
