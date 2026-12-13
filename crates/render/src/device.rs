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
const BACKENDS: wgpu::Backends = wgpu::Backends::VULKAN.union(wgpu::Backends::METAL);
const REQUIRED_FEATURES: wgpu::Features = wgpu::Features::TEXTURE_BINDING_ARRAY
    .union(wgpu::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING)
    .union(wgpu::Features::TEXTURE_COMPRESSION_BC)
    .union(wgpu::Features::INDIRECT_FIRST_INSTANCE)
    .union(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES);
pub(crate) const TEXTURE_SLOTS: u32 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceGeneration(u64);

impl DeviceGeneration {
    pub const FIRST: Self = Self(1);

    pub(crate) const fn next(self) -> Self {
        Self(self.0 + 1)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

#[derive(Debug, Clone)]
pub struct AdapterSummary {
    pub name: String,
    pub backend: wgpu::Backend,
    pub driver: String,
    pub present_modes: Vec<wgpu::PresentMode>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub wireframe: bool,
    pub timestamps: bool,
    pub multi_draw_indirect_count: bool,
}

impl Capabilities {
    fn features(self) -> wgpu::Features {
        let mut features = REQUIRED_FEATURES;
        features.set(wgpu::Features::POLYGON_MODE_LINE, self.wireframe);
        features.set(wgpu::Features::TIMESTAMP_QUERY, self.timestamps);
        features.set(wgpu::Features::MULTI_DRAW_INDIRECT_COUNT, self.multi_draw_indirect_count);
        features
    }
}

#[derive(Debug, Error)]
pub(crate) enum GpuError {
    #[error("no GPU supports what the renderer needs: {0}")]
    NoAdapter(String),
    #[error("the GPU device couldn't be created: {0}")]
    NoDevice(#[from] wgpu::RequestDeviceError),
}

struct Candidate {
    name: String,
    device_type: wgpu::DeviceType,
    features: wgpu::Features,
    texture_slots: u32,
    draws_to_surface: bool,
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
            error!(count, %error, "uncaptured GPU error");
        }
    }
}

pub(crate) struct Gpu {
    pub(crate) adapter: wgpu::Adapter,
    pub(crate) device: wgpu::Device,
    pub(crate) queue: wgpu::Queue,
    pub(crate) generation: DeviceGeneration,
    pub(crate) capabilities: Capabilities,
    pub(crate) pipeline_cache: bool,
    pub(crate) lost: Arc<LostFlag>,
}

impl Gpu {
    pub(crate) fn new(
        instance: &wgpu::Instance,
        surface: &wgpu::Surface<'static>,
        generation: DeviceGeneration,
    ) -> Result<Self, GpuError> {
        let adapters = block_on(instance.enumerate_adapters(BACKENDS));
        let candidates: Vec<Candidate> = adapters
            .iter()
            .map(|adapter| {
                let info = adapter.get_info();
                Candidate {
                    name: info.name,
                    device_type: info.device_type,
                    features: adapter.features(),
                    texture_slots: adapter.limits().max_binding_array_elements_per_shader_stage,
                    draws_to_surface: adapter.is_surface_supported(surface),
                }
            })
            .collect();
        let index = choose(&candidates).map_err(GpuError::NoAdapter)?;
        let adapter = adapters
            .into_iter()
            .nth(index)
            .ok_or_else(|| GpuError::NoAdapter("no GPU found".to_owned()))?;
        let supported = adapter.features();
        let capabilities = Capabilities {
            wireframe: supported.contains(wgpu::Features::POLYGON_MODE_LINE),
            timestamps: supported.contains(wgpu::Features::TIMESTAMP_QUERY),
            multi_draw_indirect_count: supported
                .contains(wgpu::Features::MULTI_DRAW_INDIRECT_COUNT),
        };
        let pipeline_cache = supported.contains(wgpu::Features::PIPELINE_CACHE);
        let mut required_features = capabilities.features();
        required_features.set(wgpu::Features::PIPELINE_CACHE, pipeline_cache);
        let (device, queue) = block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("device"),
            required_features,
            required_limits: wgpu::Limits {
                max_binding_array_elements_per_shader_stage: TEXTURE_SLOTS,
                ..wgpu::Limits::default()
            },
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
        Ok(Self { adapter, device, queue, generation, capabilities, pipeline_cache, lost })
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
            debug!(%error, "polling the GPU device failed");
        }
    }
}

#[must_use]
pub fn create_instance(display: Box<dyn WgpuHasDisplayHandle>) -> wgpu::Instance {
    let mut descriptor = wgpu::InstanceDescriptor::new_with_display_handle_from_env(display);
    descriptor.backends &= BACKENDS;
    wgpu::Instance::new(descriptor)
}

fn choose(candidates: &[Candidate]) -> Result<usize, String> {
    if candidates.is_empty() {
        return Err("no GPU found".to_owned());
    }
    if let Some((index, _)) = candidates
        .iter()
        .enumerate()
        .filter(|(_, candidate)| rejection_reason(candidate).is_none())
        .min_by_key(|(_, candidate)| device_rank(candidate.device_type))
    {
        return Ok(index);
    }
    let reasons: Vec<String> = candidates
        .iter()
        .filter_map(|candidate| {
            rejection_reason(candidate).map(|reason| format!("{}: {reason}", candidate.name))
        })
        .collect();
    Err(reasons.join("; "))
}

fn rejection_reason(candidate: &Candidate) -> Option<String> {
    if !candidate.draws_to_surface {
        return Some("can't draw to this window".to_owned());
    }
    let missing = REQUIRED_FEATURES.difference(candidate.features);
    if !missing.is_empty() {
        return Some(format!("missing {missing:?}"));
    }
    if candidate.texture_slots < TEXTURE_SLOTS {
        return Some(format!("supports only {} textures in an array", candidate.texture_slots));
    }
    None
}

fn device_rank(device_type: wgpu::DeviceType) -> u8 {
    match device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Other => 3,
        wgpu::DeviceType::Cpu => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    enum Expected {
        Index(usize),
        ErrorExact(&'static str),
        ErrorContains(&'static str, Option<&'static str>),
    }

    fn candidate(name: &str, device_type: wgpu::DeviceType) -> Candidate {
        Candidate {
            name: name.to_owned(),
            device_type,
            features: REQUIRED_FEATURES,
            texture_slots: TEXTURE_SLOTS,
            draws_to_surface: true,
        }
    }

    #[test]
    fn choose_picks_best_qualifying_adapter() {
        let cases = [
            (
                vec![
                    candidate("igpu", wgpu::DeviceType::IntegratedGpu),
                    candidate("dgpu", wgpu::DeviceType::DiscreteGpu),
                ],
                Expected::Index(1),
            ),
            (
                vec![
                    Candidate {
                        features: REQUIRED_FEATURES
                            .difference(wgpu::Features::TEXTURE_COMPRESSION_BC),
                        ..candidate("dgpu", wgpu::DeviceType::DiscreteGpu)
                    },
                    candidate("igpu", wgpu::DeviceType::IntegratedGpu),
                ],
                Expected::Index(1),
            ),
            (
                vec![
                    Candidate {
                        draws_to_surface: false,
                        ..candidate("dgpu", wgpu::DeviceType::DiscreteGpu)
                    },
                    candidate("cpu", wgpu::DeviceType::Cpu),
                ],
                Expected::Index(1),
            ),
            (
                vec![Candidate {
                    texture_slots: 1024,
                    ..candidate("dgpu", wgpu::DeviceType::DiscreteGpu)
                }],
                Expected::ErrorContains("supports only 1024 textures in an array", None),
            ),
            (
                vec![Candidate {
                    features: REQUIRED_FEATURES.difference(wgpu::Features::TEXTURE_BINDING_ARRAY),
                    ..candidate("dgpu", wgpu::DeviceType::DiscreteGpu)
                }],
                Expected::ErrorContains("TEXTURE_BINDING_ARRAY", Some("TEXTURE_COMPRESSION_BC")),
            ),
            (Vec::new(), Expected::ErrorExact("no GPU found")),
        ];

        for (candidates, expected) in cases {
            let result = choose(&candidates);
            match expected {
                Expected::Index(index) => assert_eq!(result, Ok(index)),
                Expected::ErrorExact(message) => assert_eq!(result, Err(message.to_owned())),
                Expected::ErrorContains(present, absent) => {
                    let error = result.unwrap_err();
                    assert!(error.contains(present), "expected {present:?} in {error:?}");
                    if let Some(absent) = absent {
                        assert!(!error.contains(absent), "unexpected {absent:?} in {error:?}");
                    }
                }
            }
        }
    }
}
