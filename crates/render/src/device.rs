use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::Instant,
};

use futures_executor::block_on;
use thiserror::Error;
use tracing::{debug, error};
use wgpu::wgt::WgpuHasDisplayHandle;

const ERROR_LOG_INTERVAL_MS: u64 = 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceGeneration(u64);

impl DeviceGeneration {
    pub const FIRST: Self = Self(1);

    pub(crate) const fn next(self) -> Self {
        Self(self.0 + 1)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Clone, Debug)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: wgpu::Backend,
    pub driver: String,
    pub present_modes: Vec<wgpu::PresentMode>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Capabilities {
    pub wireframe: bool,
    pub timestamps: bool,
}

impl Capabilities {
    fn features(self) -> wgpu::Features {
        let mut features = wgpu::Features::empty();
        features.set(wgpu::Features::POLYGON_MODE_LINE, self.wireframe);
        features.set(wgpu::Features::TIMESTAMP_QUERY, self.timestamps);
        features
    }
}

#[derive(Debug, Error)]
pub(crate) enum GpuError {
    #[error("no supported GPU can draw to this window: {0}")]
    NoAdapter(#[from] wgpu::RequestAdapterError),
    #[error("the GPU device couldn't be created: {0}")]
    NoDevice(#[from] wgpu::RequestDeviceError),
}

pub(crate) struct ErrorScope {
    out_of_memory: wgpu::ErrorScopeGuard,
    validation: wgpu::ErrorScopeGuard,
    internal: wgpu::ErrorScopeGuard,
}

impl ErrorScope {
    pub(crate) fn push(device: &wgpu::Device) -> Self {
        Self {
            out_of_memory: device.push_error_scope(wgpu::ErrorFilter::OutOfMemory),
            validation: device.push_error_scope(wgpu::ErrorFilter::Validation),
            internal: device.push_error_scope(wgpu::ErrorFilter::Internal),
        }
    }

    pub(crate) fn pop(self) -> Option<wgpu::Error> {
        [
            block_on(self.internal.pop()),
            block_on(self.validation.pop()),
            block_on(self.out_of_memory.pop()),
        ]
        .into_iter()
        .flatten()
        .next()
    }
}

#[derive(Default)]
pub(crate) struct LostFlag {
    reason: OnceLock<String>,
}

impl LostFlag {
    pub(crate) fn set(&self, reason: String) {
        if self.reason.set(reason).is_err() {
            debug!("device loss was already recorded");
        }
    }

    pub(crate) fn is_lost(&self) -> bool {
        self.reason.get().is_some()
    }

    pub(crate) fn reason(&self) -> String {
        self.reason.get().cloned().unwrap_or_else(|| "unknown".to_owned())
    }
}

struct UncapturedErrors {
    count: AtomicU64,
    last_log_ms: AtomicU64,
    start: Instant,
}

impl UncapturedErrors {
    fn report(&self, error: &wgpu::Error) {
        let count = self.count.fetch_add(1, Ordering::Relaxed) + 1;
        let now = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let last = self.last_log_ms.load(Ordering::Relaxed);
        let due = count == 1 || now.saturating_sub(last) >= ERROR_LOG_INTERVAL_MS;
        if due
            && self
                .last_log_ms
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            error!(count, "uncaptured GPU error: {error}");
        }
    }
}

pub(crate) struct Gpu {
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) generation: DeviceGeneration,
    pub(crate) capabilities: Capabilities,
    pub(crate) lost: Arc<LostFlag>,
}

impl Gpu {
    pub(crate) fn new(
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'static>,
        generation: DeviceGeneration,
    ) -> Result<Self, GpuError> {
        let adapter = block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(surface),
            apply_limit_buckets: false,
        }))?;
        let supported = adapter.features();
        let capabilities = Capabilities {
            wireframe: supported.contains(wgpu::Features::POLYGON_MODE_LINE),
            timestamps: supported.contains(wgpu::Features::TIMESTAMP_QUERY),
        };
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("radia"),
            required_features: capabilities.features(),
            required_limits: wgpu::Limits::default(),
            experimental_features: wgpu::ExperimentalFeatures::disabled(),
            memory_hints: wgpu::MemoryHints::Performance,
            trace: wgpu::Trace::Off,
        }))?;

        let lost = Arc::new(LostFlag::default());
        let callback_lost = Arc::clone(&lost);
        device.set_device_lost_callback(move |reason, message| {
            callback_lost.set(format!("{reason:?}: {message}"));
        });
        let errors = UncapturedErrors {
            count: AtomicU64::new(0),
            last_log_ms: AtomicU64::new(0),
            start: Instant::now(),
        };
        device.on_uncaptured_error(Arc::new(move |error| errors.report(&error)));
        Ok(Self { adapter, device, queue, generation, capabilities, lost })
    }

    pub(crate) fn summary(&self, surface: &wgpu::Surface<'static>) -> AdapterSummary {
        let info = self.adapter.get_info();
        AdapterSummary {
            name: info.name,
            backend: info.backend,
            driver: info.driver_info,
            present_modes: surface.get_capabilities(&self.adapter).present_modes,
        }
    }

    pub(crate) fn poll_now(&self) {
        if let Err(error) = self.device.poll(wgpu::PollType::Poll) {
            debug!("polling the GPU device failed: {error}");
        }
    }
}

pub fn create_instance(display: Box<dyn WgpuHasDisplayHandle>) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle_from_env(display);
    descriptor.backends &= wgpu::Backends::VULKAN | wgpu::Backends::METAL;
    wgpu::Instance::new(descriptor)
}
