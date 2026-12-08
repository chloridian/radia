use std::{collections::BTreeMap, path::PathBuf, time::Duration};

use assets::{LibraryMap, RecentMap};
use cvars::{Kind, Range, Registry, Source, Value};
use glam::Vec3;
use mcp::{
    CVarState, CVarValue, CategoryMemory, FrameState, LightState, LightingChange, LightingState,
    MapEntry, MapList, MapLoadStatus, MapState, MemoryResource, ObjectState, Objects, PassMs,
    PassResource, Profile, ProfileQuery, Resources, SavedViewState, StatsMs, TextureResource,
    VramState,
};
use profiler::{FrameRecord, GpuFrame, PassMean, Profiler, Stats, Summary, Vram};
use render::{DebugView, DirectionalLight, Lighting, MemoryCategory, ResourcesSnapshot};
use world::World;

use crate::{
    lighting::LightingPatch,
    loading::{self, LoadPhase, MapStatus},
    settings::Settings,
    views::View,
};

pub fn saved_views(views: &[View]) -> Vec<SavedViewState> {
    views
        .iter()
        .map(|view| SavedViewState {
            name: view.name.clone(),
            position: view.position.to_array(),
            forward: view.forward.to_array(),
            fov_degrees: view.fov_degrees,
        })
        .collect()
}

pub fn cvar_states(registry: &Registry<Settings>) -> Vec<CVarState> {
    registry
        .entries()
        .into_iter()
        .map(|entry| {
            let (min, max) = match entry.range {
                Range::Any => (None, None),
                Range::Int(range) => (Some(*range.start() as f64), Some(*range.end() as f64)),
                Range::Float(range) => (Some(*range.start()), Some(*range.end())),
            };
            let (kind, choices, format) = match entry.kind {
                Kind::Bool => ("bool", Vec::new(), None),
                Kind::Int => ("int", Vec::new(), None),
                Kind::OptionalInt => ("optional_int", Vec::new(), None),
                Kind::Float => ("float", Vec::new(), None),
                Kind::Choice(names) => ("choice", names, None),
                Kind::Text(hint) => ("text", Vec::new(), Some(hint)),
            };
            CVarState {
                name: entry.name,
                help: entry.help,
                kind,
                min,
                max,
                choices,
                format,
                value: mcp_value(entry.value),
                source: match entry.source {
                    Source::Default => "default",
                    Source::User => "user",
                    Source::Session => "session",
                },
            }
        })
        .collect()
}

pub fn cvar_values(registry: &Registry<Settings>) -> BTreeMap<&'static str, CVarValue> {
    registry.entries().into_iter().map(|entry| (entry.name, mcp_value(entry.value))).collect()
}

pub fn cvar_value(value: &CVarValue) -> Value {
    match value {
        CVarValue::Bool(value) => Value::Bool(*value),
        CVarValue::Int(value) => Value::Int(*value),
        CVarValue::Float(value) => Value::Float(*value),
        CVarValue::Text(value) => Value::Text(value.clone()),
    }
}

pub fn lighting_state(lighting: &Lighting) -> LightingState {
    LightingState {
        ev100: lighting.ev100,
        light: LightState {
            direction: lighting.light.to_light.to_array(),
            color: lighting.light.color.to_array(),
            illuminance: lighting.light.illuminance,
        },
        sky_intensity: lighting.sky_intensity,
        sky_rotation_degrees: lighting.sky_rotation_degrees,
    }
}

pub fn lighting_patch(lighting: &Lighting, change: &LightingChange) -> LightingPatch {
    let current = lighting.light;
    LightingPatch {
        ev100: change.ev100,
        light: change.light.map(|light| DirectionalLight {
            to_light: light.direction.map_or(current.to_light, Vec3::from_array),
            color: light.color.map_or(current.color, Vec3::from_array),
            illuminance: light.illuminance.unwrap_or(current.illuminance),
        }),
        sky_intensity: change.sky_intensity,
        sky_rotation_degrees: change.sky_rotation_degrees,
    }
}

pub fn debug_view(view: mcp::DebugView) -> DebugView {
    match view {
        mcp::DebugView::Lit => DebugView::Lit,
        mcp::DebugView::BaseColor => DebugView::BaseColor,
        mcp::DebugView::Normal => DebugView::Normal,
        mcp::DebugView::Roughness => DebugView::Roughness,
        mcp::DebugView::Metallic => DebugView::Metallic,
        mcp::DebugView::Depth => DebugView::Depth,
        mcp::DebugView::Brightness => DebugView::Brightness,
        mcp::DebugView::Wireframe => DebugView::Wireframe,
        mcp::DebugView::ShadowCascades => DebugView::ShadowCascades,
        mcp::DebugView::ContactShadows => DebugView::ContactShadows,
        mcp::DebugView::AmbientOcclusion => DebugView::AmbientOcclusion,
    }
}

pub fn capture_target(target: &mcp::CaptureTarget) -> render::CaptureTarget {
    match target {
        mcp::CaptureTarget::Final => render::CaptureTarget::Final,
        mcp::CaptureTarget::Texture(name) => render::CaptureTarget::Texture(name.clone()),
    }
}

pub fn map_target(target: &mcp::MapTarget) -> loading::MapTarget {
    match target {
        mcp::MapTarget::Name(name) => loading::MapTarget::Name(name.clone()),
        mcp::MapTarget::Path(path) => loading::MapTarget::Path(PathBuf::from(path)),
    }
}

pub fn map_status(status: &MapStatus) -> MapState {
    MapState {
        name: status.name.clone(),
        path: status.path.as_ref().map(|path| path.to_string_lossy().into_owned()),
        scene: status.scene.map(|id| id.0),
        status: match status.phase {
            LoadPhase::Loading => MapLoadStatus::Loading,
            LoadPhase::Loaded => MapLoadStatus::Loaded,
            LoadPhase::Failed => MapLoadStatus::Failed,
        },
        jobs_submitted: status.jobs_submitted,
        jobs_waiting: status.jobs_waiting,
        jobs_loaded: status.jobs_loaded,
        error_count: status.error_count,
        errors: status.errors.clone(),
        upload_pending_bytes: status.upload_pending_bytes,
        cpu_budget_in_use_bytes: status.cpu_budget_in_use_bytes,
        cpu_budget_bytes: status.cpu_budget_bytes,
    }
}

pub fn map_list(maps: &[LibraryMap], recent: &[RecentMap], page: mcp::Page) -> MapList {
    let entries = maps
        .iter()
        .skip(page.offset)
        .take(page.limit)
        .map(|map| MapEntry {
            name: map.name.clone(),
            path: map.path.to_string_lossy().into_owned(),
        })
        .collect();
    let recent = recent
        .iter()
        .map(|map| MapEntry {
            name: map.name.clone(),
            path: map.path.to_string_lossy().into_owned(),
        })
        .collect();
    MapList { total: maps.len(), maps: entries, recent }
}

pub fn objects(world: &World, page: mcp::Page) -> Objects {
    let all = world.snapshot();
    let objects = all
        .iter()
        .skip(page.offset)
        .take(page.limit)
        .map(|object| ObjectState {
            id: object.id.to_bits(),
            position: object.transform.position().to_array(),
            rotation: object.transform.rotation().to_array(),
            scale: object.transform.scale().to_array(),
            mesh: object.model.mesh.get(),
            material: object.model.material.get(),
        })
        .collect();
    let end = page.offset.saturating_add(page.limit);
    Objects { total: all.len(), next_offset: (end < all.len()).then_some(end), objects }
}

pub fn profile(profiler: &Profiler, query: ProfileQuery) -> Profile {
    let records = profiler.history().records();
    let wanted = usize::try_from(query.frames).unwrap_or(usize::MAX).min(records.len());
    let newest = records.range(records.len() - wanted..);
    let summary = Summary::of(newest.clone());
    let last = records.back();
    Profile {
        recording: profiler.recording(),
        frames: summary.frames,
        frame_time: summary.frame_time.map(stats_ms),
        over_16_7_ms: summary.over_budget,
        spikes: summary.spikes,
        input_delay: summary.input_delay.map(stats_ms),
        main_thread: summary.main.map(stats_ms),
        render_thread: summary.render.map(stats_ms),
        gpu: summary.gpu.map(stats_ms),
        gpu_missing: summary.gpu_missing,
        dropped_timings: summary.dropped_timings,
        gpu_passes: summary.passes.iter().map(pass_ms).collect(),
        ram_bytes: last.and_then(|record| record.ram),
        vram: last.map(|record| vram_state(record.vram)),
        recent: newest.rev().take(query.recent).map(frame_state).collect(),
    }
}

fn frame_state(record: &FrameRecord) -> FrameState {
    FrameState {
        frame: record.frame.get(),
        frame_time_ms: record.frame_time.map(ms),
        main_thread_ms: record.main.as_ref().map(|main| ms(main.total_work())),
        render_thread_ms: record.render.as_ref().map(|render| ms(render.total_work())),
        gpu_ms: match &record.gpu {
            GpuFrame::Measured(times) => Some(ms(times.span)),
            GpuFrame::Unavailable | GpuFrame::Pending | GpuFrame::Missing => None,
        },
    }
}

pub fn stats_ms(stats: Stats) -> StatsMs {
    StatsMs {
        mean: ms(stats.mean),
        p50: ms(stats.p50),
        p95: ms(stats.p95),
        p99: ms(stats.p99),
        max: ms(stats.max),
    }
}

pub fn pass_ms(pass: &PassMean) -> PassMs {
    PassMs { name: pass.name, mean_ms: ms(pass.mean), frames: pass.frames }
}

pub fn vram_state(vram: Vram) -> VramState {
    VramState {
        estimated_bytes: vram.estimated,
        allocated_bytes: vram.allocator.map(|allocator| allocator.allocated),
        os_usage_bytes: vram.os.map(|os| os.usage),
        os_budget_bytes: vram.os.map(|os| os.budget),
    }
}

pub fn resources(frame: Option<u64>, snapshot: Option<&ResourcesSnapshot>) -> Resources {
    let Some(snapshot) = snapshot else {
        return Resources {
            frame,
            textures: Vec::new(),
            passes: Vec::new(),
            pipelines: Vec::new(),
            memory: None,
        };
    };
    let textures = snapshot
        .graph
        .textures
        .iter()
        .map(|texture| TextureResource {
            name: texture.name,
            width: texture.width,
            height: texture.height,
            format: format!("{:?}", texture.format),
            samples: texture.samples,
            mips: texture.mips,
            slot: texture.slot,
            copyable: texture.copyable,
        })
        .collect();
    let passes = snapshot
        .graph
        .passes
        .iter()
        .map(|pass| PassResource {
            name: pass.name,
            category: pass.category.label(),
            reads: pass.reads.clone(),
            writes: pass.writes.clone(),
        })
        .collect();
    let memory = snapshot.memory;
    let categories = memory
        .categories
        .iter()
        .map(|usage| CategoryMemory {
            category: memory_category_name(usage.category),
            used_bytes: usage.used_bytes,
            limit_bytes: usage.limit_bytes,
        })
        .collect();
    Resources {
        frame,
        textures,
        passes,
        pipelines: snapshot.graph.pipelines.clone(),
        memory: Some(MemoryResource {
            total_bytes: memory.total_bytes,
            limit_bytes: memory.limit_bytes,
            pooled_textures: memory.pooled_textures,
            categories,
            vram: VramState {
                estimated_bytes: memory.vram.estimated,
                allocated_bytes: memory.vram.allocator.map(|allocator| allocator.allocated),
                os_usage_bytes: memory.vram.os.map(|os| os.usage),
                os_budget_bytes: memory.vram.os.map(|os| os.budget),
            },
        }),
    }
}

fn memory_category_name(category: MemoryCategory) -> &'static str {
    match category {
        MemoryCategory::RenderTargets => "render_targets",
        MemoryCategory::Scene => "scene",
        MemoryCategory::Geometry => "geometry",
        MemoryCategory::Textures => "textures",
        MemoryCategory::CaptureReadback => "capture_readback",
        MemoryCategory::SceneUploads => "scene_uploads",
        MemoryCategory::OtherUploads => "other_uploads",
        MemoryCategory::Overlay => "overlay",
    }
}

fn mcp_value(value: Value) -> CVarValue {
    match value {
        Value::Bool(value) => CVarValue::Bool(value),
        Value::Int(value) => CVarValue::Int(value),
        Value::Float(value) => CVarValue::Float(value),
        Value::Text(value) => CVarValue::Text(value),
    }
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use cvars::Layer;

    use super::*;
    use crate::settings;

    #[test]
    fn mcp_values_set_render_cvars() {
        let mut registry = settings::registry().expect("building the registry failed");
        let values = [
            ("r.ambient_occlusion", CVarValue::Bool(false)),
            ("r.viewmode", CVarValue::Text("ambient_occlusion".to_owned())),
        ];
        let applied = registry
            .set(Layer::Session, values.iter().map(|(name, value)| (name, cvar_value(value))));
        assert_eq!(applied, Ok(()));
        assert!(!registry.settings().render.ambient_occlusion);
        assert_eq!(registry.settings().render.debug_view, DebugView::AmbientOcclusion);
    }
}
