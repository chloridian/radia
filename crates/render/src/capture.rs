use std::{
    fmt, mem,
    sync::{Arc, Mutex, PoisonError},
};

use thiserror::Error;

use crate::{
    device::{ErrorScope, Gpu},
    frame::{FrameId, NotReady},
    graph::{CaptureCopy, ResolvedCaptureTarget},
    memory::{GpuMemory, GpuSerial, MemoryCategory, MemoryError, Reservation},
    settings::ViewMode,
};

pub const MAX_READBACK_BYTES: u64 = 64 * 1024 * 1024;
pub(crate) const DISPLAY_TEXTURE: &str = "display";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CaptureId(u64);

impl CaptureId {
    #[must_use]
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for CaptureId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptureFormat {
    Rgba8Unorm,
    Bgra8Unorm,
    Rgba16Float,
    R32Float,
    Depth32Float,
}

impl CaptureFormat {
    #[must_use]
    pub const fn from_wgpu(format: wgpu::TextureFormat) -> Option<Self> {
        match format {
            wgpu::TextureFormat::Rgba8Unorm => Some(Self::Rgba8Unorm),
            wgpu::TextureFormat::Bgra8Unorm => Some(Self::Bgra8Unorm),
            wgpu::TextureFormat::Rgba16Float => Some(Self::Rgba16Float),
            wgpu::TextureFormat::R32Float => Some(Self::R32Float),
            wgpu::TextureFormat::Depth32Float => Some(Self::Depth32Float),
            _ => None,
        }
    }

    #[must_use]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::Rgba8Unorm | Self::Bgra8Unorm | Self::R32Float | Self::Depth32Float => 4,
            Self::Rgba16Float => 8,
        }
    }

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Rgba8Unorm => "Rgba8Unorm",
            Self::Bgra8Unorm => "Bgra8Unorm",
            Self::Rgba16Float => "Rgba16Float",
            Self::R32Float => "R32Float",
            Self::Depth32Float => "Depth32Float",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    Final,
    Texture(String),
}

impl CaptureTarget {
    pub(crate) fn texture_name(&self) -> &str {
        match self {
            Self::Final => DISPLAY_TEXTURE,
            Self::Texture(name) => name.as_str(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureRequest {
    pub id: CaptureId,
    pub target: CaptureTarget,
    pub view_mode: Option<ViewMode>,
    pub allow_stale_shaders: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedImage {
    pub id: CaptureId,
    pub frame: FrameId,
    pub width: u32,
    pub height: u32,
    pub format: CaptureFormat,
    pub bytes: Vec<u8>,
    pub stale_shaders: bool,
    pub shader_error: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Error)]
pub enum CaptureError {
    #[error("another capture is already in flight")]
    Busy,
    #[error("graph texture {name} was not found")]
    UnknownTexture { name: String },
    #[error("texture {name} uses unsupported capture format {format:?}")]
    UnsupportedFormat { name: &'static str, format: wgpu::TextureFormat },
    #[error("texture {name} cannot be copied")]
    NotCopyable { name: &'static str },
    #[error("capture readback needs {bytes} bytes, exceeding the {limit} byte limit")]
    TooLarge { bytes: u64, limit: u64 },
    #[error(transparent)]
    Memory(#[from] MemoryError),
    #[error("no working shaders are available")]
    NoWorkingShaders,
    #[error("shader compilation failed: {0}")]
    ShaderError(String),
    #[error("the GPU device was lost")]
    DeviceLost,
    #[error("the frame could not be drawn ({0:?})")]
    FrameNotDrawn(NotReady),
    #[error("creating capture readback buffer failed: {0}")]
    BufferCreate(String),
    #[error("mapping capture readback buffer failed: {0}")]
    MapFailed(String),
}

#[derive(Debug)]
pub struct CaptureResult {
    pub id: CaptureId,
    pub result: Result<CapturedImage, CaptureError>,
}

struct PendingCapture {
    buffer: wgpu::Buffer,
    reservation: Reservation,
    id: CaptureId,
    frame: FrameId,
    width: u32,
    height: u32,
    format: CaptureFormat,
    padded_row: u32,
    size: u64,
    stale_shaders: bool,
    shader_error: Option<String>,
}

struct MappedCapture {
    pending: PendingCapture,
    state: Arc<Mutex<Option<Result<(), wgpu::BufferAsyncError>>>>,
}

#[derive(Default)]
enum SlotState {
    #[default]
    Empty,
    Prepared(PendingCapture),
    Mapping(MappedCapture),
}

#[derive(Default)]
pub(crate) struct CaptureSlot {
    state: SlotState,
}

impl CaptureSlot {
    pub(crate) fn is_busy(&self) -> bool {
        !matches!(self.state, SlotState::Empty)
    }

    pub(crate) fn prepare(
        &mut self,
        gpu: &Gpu,
        memory: &mut GpuMemory,
        id: CaptureId,
        frame: FrameId,
        target: ResolvedCaptureTarget,
        stale_shaders: bool,
        shader_error: Option<String>,
    ) -> Result<CaptureCopy<'_>, CaptureError> {
        if self.is_busy() {
            return Err(CaptureError::Busy);
        }
        let bpp = target.format.bytes_per_pixel();
        let Some(padded_row) = padded_bytes_per_row(target.width, bpp) else {
            return Err(CaptureError::TooLarge { bytes: u64::MAX, limit: MAX_READBACK_BYTES });
        };
        let Some(size) = readback_size(target.width, target.height, bpp) else {
            return Err(CaptureError::TooLarge { bytes: u64::MAX, limit: MAX_READBACK_BYTES });
        };
        if size > MAX_READBACK_BYTES {
            return Err(CaptureError::TooLarge { bytes: size, limit: MAX_READBACK_BYTES });
        }
        let reservation =
            memory.reserve("capture readback", MemoryCategory::CaptureReadback, size)?;
        let scope = ErrorScope::push(&gpu.device);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("capture readback"),
            size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        if let Some(error) = scope.pop() {
            memory.release_unused(reservation);
            return Err(CaptureError::BufferCreate(error.to_string()));
        }
        self.state = SlotState::Prepared(PendingCapture {
            buffer,
            reservation,
            id,
            frame,
            width: target.width,
            height: target.height,
            format: target.format,
            padded_row,
            size,
            stale_shaders,
            shader_error,
        });
        let SlotState::Prepared(pending) = &self.state else {
            unreachable!();
        };
        Ok(CaptureCopy {
            texture_index: target.texture_index,
            last_write_pass: target.last_write_pass,
            buffer: &pending.buffer,
            bytes_per_row: padded_row,
            rows_per_image: target.height,
            width: target.width,
            height: target.height,
        })
    }

    pub(crate) fn discard_prepared(&mut self, memory: &mut GpuMemory) -> bool {
        if !matches!(self.state, SlotState::Prepared(_)) {
            return false;
        }
        let SlotState::Prepared(pending) = mem::take(&mut self.state) else {
            return false;
        };
        memory.release_unused(pending.reservation);
        true
    }

    pub(crate) fn begin_map(&mut self) {
        if !matches!(self.state, SlotState::Prepared(_)) {
            return;
        }
        let SlotState::Prepared(pending) = mem::take(&mut self.state) else {
            return;
        };
        let state = Arc::new(Mutex::new(None));
        let callback_state = Arc::clone(&state);
        pending.buffer.slice(..).map_async(wgpu::MapMode::Read, move |result| {
            let mut guard = callback_state.lock().unwrap_or_else(PoisonError::into_inner);
            *guard = Some(result);
        });
        self.state = SlotState::Mapping(MappedCapture { pending, state });
    }

    pub(crate) fn poll(
        &mut self,
        memory: &mut GpuMemory,
        last_submitted: GpuSerial,
    ) -> Option<CaptureResult> {
        let outcome = match &self.state {
            SlotState::Mapping(mapped) => {
                let mut guard = mapped.state.lock().unwrap_or_else(PoisonError::into_inner);
                guard.take()
            }
            SlotState::Empty | SlotState::Prepared(_) => None,
        }?;
        let SlotState::Mapping(mapped) = mem::take(&mut self.state) else {
            return None;
        };
        let PendingCapture {
            buffer,
            reservation,
            id,
            frame,
            width,
            height,
            format,
            padded_row,
            size,
            stale_shaders,
            shader_error,
        } = mapped.pending;
        let result = match outcome {
            Ok(()) => match buffer.get_mapped_range(0..size) {
                Ok(view) => {
                    let bytes = strip_row_padding(
                        &view,
                        width,
                        height,
                        format.bytes_per_pixel(),
                        padded_row,
                    );
                    drop(view);
                    buffer.unmap();
                    Ok(CapturedImage {
                        id,
                        frame,
                        width,
                        height,
                        format,
                        bytes,
                        stale_shaders,
                        shader_error,
                    })
                }
                Err(error) => {
                    buffer.unmap();
                    Err(CaptureError::MapFailed(error.to_string()))
                }
            },
            Err(error) => Err(CaptureError::MapFailed(error.to_string())),
        };
        memory.release_after(reservation, last_submitted);
        Some(CaptureResult { id, result })
    }

    pub(crate) fn cancel_on_loss(&mut self, memory: &mut GpuMemory) -> Option<CaptureResult> {
        match mem::take(&mut self.state) {
            SlotState::Empty => None,
            SlotState::Prepared(pending) => {
                memory.release_unused(pending.reservation);
                Some(CaptureResult { id: pending.id, result: Err(CaptureError::DeviceLost) })
            }
            SlotState::Mapping(mapped) => {
                memory.release_unused(mapped.pending.reservation);
                Some(CaptureResult { id: mapped.pending.id, result: Err(CaptureError::DeviceLost) })
            }
        }
    }
}

#[must_use]
pub fn padded_bytes_per_row(width: u32, bpp: u32) -> Option<u32> {
    width.checked_mul(bpp)?.checked_next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

#[must_use]
pub fn readback_size(width: u32, height: u32, bpp: u32) -> Option<u64> {
    let padded_row = padded_bytes_per_row(width, bpp)?;
    u64::from(padded_row).checked_mul(u64::from(height))
}

#[must_use]
pub fn strip_row_padding(
    mapped: &[u8],
    width: u32,
    height: u32,
    bpp: u32,
    padded_row: u32,
) -> Vec<u8> {
    let row_bytes = (width as usize).saturating_mul(bpp as usize);
    let stride = padded_row as usize;
    let rows = height as usize;
    if row_bytes == 0 || rows == 0 || stride < row_bytes {
        return Vec::new();
    }
    let total = row_bytes.saturating_mul(rows);
    if stride == row_bytes {
        return mapped.get(..total).unwrap_or_default().to_vec();
    }
    let mut output = Vec::with_capacity(total.min(mapped.len()));
    for row in 0..rows {
        let start = row.saturating_mul(stride);
        let Some(slice) = mapped.get(start..start.saturating_add(row_bytes)) else {
            break;
        };
        output.extend_from_slice(slice);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padded_bytes_per_row_aligns_to_256() {
        let cases = [
            (1, 4, Some(256)),
            (63, 4, Some(256)),
            (64, 4, Some(256)),
            (65, 4, Some(512)),
            (100, 8, Some(1024)),
            (4096, 4, Some(16_384)),
            (4096, 8, Some(32_768)),
            (u32::MAX, 4, None),
        ];
        for (width, bpp, expected) in cases {
            assert_eq!(padded_bytes_per_row(width, bpp), expected, "width={width} bpp={bpp}");
        }
    }

    #[test]
    fn readback_size_checks_limit() {
        let rgba8_4k = readback_size(4096, 4096, 4).unwrap();
        assert_eq!(rgba8_4k, MAX_READBACK_BYTES);

        let rgba16f_4k = readback_size(4096, 4096, 8).unwrap();
        assert_eq!(rgba16f_4k, 2 * MAX_READBACK_BYTES);
        assert!(rgba16f_4k > MAX_READBACK_BYTES);

        assert_eq!(readback_size(3, 5, 4), Some(256 * 5));
        assert_eq!(readback_size(u32::MAX, 1, 4), None);
    }

    #[test]
    fn strip_row_padding_removes_trailing_alignment_bytes() {
        let width = 3;
        let height = 4;
        let bpp = 4;
        let padded_row = padded_bytes_per_row(width, bpp).unwrap();
        let row_bytes = (width * bpp) as usize;
        let mut mapped = vec![0xEE; (padded_row * height) as usize];
        let mut expected = Vec::with_capacity(row_bytes * height as usize);
        for row in 0..height as usize {
            let start = row * padded_row as usize;
            for col in 0..row_bytes {
                let value = (row * row_bytes + col) as u8;
                mapped[start + col] = value;
                expected.push(value);
            }
        }
        assert_eq!(strip_row_padding(&mapped, width, height, bpp, padded_row), expected);
    }

    #[test]
    fn strip_row_padding_handles_aligned_rows() {
        let width = 64;
        let height = 2;
        let bpp = 4;
        let padded_row = padded_bytes_per_row(width, bpp).unwrap();
        let mapped: Vec<u8> =
            (0..(padded_row * height) as usize).map(|i| (i & 0xFF) as u8).collect();
        assert_eq!(strip_row_padding(&mapped, width, height, bpp, padded_row), mapped);
    }
}
