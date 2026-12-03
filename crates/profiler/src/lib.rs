mod cpu;
mod frame;
mod gpu;
mod hierarchy;
mod history;
mod memory;
mod recorder;
mod summary;
mod workers;

pub use cpu::{
    Category, CpuFrame, Marker, Scope, Span, SpanKind, WorkerSpans, dropped_worker_spans,
    end_frame, frame_thread, nanos, record_wait,
};
pub use frame::{RecordedFrame, RenderFrame};
pub use gpu::{
    GpuCategory, GpuEntry, GpuEntryKind, GpuFrame, GpuMarker, GpuPass, GpuTimes, PassStats,
};
pub use hierarchy::{Node, hierarchy};
pub use history::{FrameRecord, HISTORY_FRAMES, History};
pub use memory::{Allocated, OsBudget, Vram, physical_memory};
pub use recorder::{Profiler, RenderProfile};
pub use summary::{FRAME_BUDGET, PassMean, Stats, Summary};
pub use workers::WorkerSpan;

#[doc(hidden)]
#[macro_export]
macro_rules! category {
    (rendering) => {
        $crate::Category::Rendering
    };
    (ui) => {
        $crate::Category::Ui
    };
    (scripts) => {
        $crate::Category::Scripts
    };
    (streaming) => {
        $crate::Category::Streaming
    };
    (networking) => {
        $crate::Category::Networking
    };
    (others) => {
        $crate::Category::Others
    };
}

#[macro_export]
macro_rules! marker {
    ($name:literal, opaque) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::Opaque }
    };
    ($name:literal, transparent) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::Transparent }
    };
    ($name:literal, shadows_and_depth) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::ShadowsAndDepth }
    };
    ($name:literal, global_illumination) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::GlobalIllumination }
    };
    ($name:literal, post_processing) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::PostProcessing }
    };
    ($name:literal, ui) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::Ui }
    };
    ($name:literal, others) => {
        $crate::GpuMarker { name: $name, category: $crate::GpuCategory::Others }
    };
}

#[macro_export]
macro_rules! scope {
    ($name:literal) => {
        let _scope = {
            static MARKER: $crate::Marker = $crate::Marker::Work { name: $name, category: None };
            $crate::Scope::enter(&MARKER)
        };
    };
    ($name:literal, $category:ident) => {
        let _scope = {
            static MARKER: $crate::Marker =
                $crate::Marker::Work { name: $name, category: Some($crate::category!($category)) };
            $crate::Scope::enter(&MARKER)
        };
    };
}

#[macro_export]
macro_rules! wait {
    ($name:literal) => {
        let _scope = {
            static MARKER: $crate::Marker = $crate::Marker::Wait { name: $name };
            $crate::Scope::enter(&MARKER)
        };
    };
}

#[macro_export]
macro_rules! span {
    ($name:literal, $start:expr, $end:expr) => {{
        static MARKER: $crate::Marker = $crate::Marker::Wait { name: $name };
        $crate::record_wait(&MARKER, $start, $end)
    }};
}
