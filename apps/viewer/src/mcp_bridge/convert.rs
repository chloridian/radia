use std::{path::PathBuf, time::Duration};

use assets::{LibraryMap, RecentMap};
use glam::Vec3;
use mcp::{
    CategoryMemory, FrameLimit, FrameState, LightState, MapEntry, MapList, MapLoadStatus, MapState,
    MemoryResource, ObjectState, Objects, PassMs, PassResource, Profile, ProfileQuery, Resources,
    SavedViewState, SettingsChange, SettingsState, StatsMs, TextureResource, VramState,
};
use profiler::{FrameRecord, GpuFrame, PassMean, Profiler, Stats, Summary, Vram};
use render::{
    DebugView, DirectionalLight, MemoryCategory, RenderSize, ResourcesSnapshot, SurfaceSize,
    ToneMapper,
};
use world::World;

use crate::{
    loading::{self, LoadPhase, MapStatus},
    settings::{Settings, SettingsPatch},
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

pub fn settings_state(settings: &Settings) -> SettingsState {
    let render = &settings.render;
    SettingsState {
        ev100: render.ev100,
        light: LightState {
            direction: render.light.to_light.to_array(),
            color: render.light.color.to_array(),
            illuminance: render.light.illuminance,
        },
        fov_degrees: settings.fov_degrees,
        render_size: match render.render_size {
            RenderSize::Window => mcp::RenderSize::Window,
            RenderSize::Fixed(size) => {
                mcp::RenderSize::Fixed { width: size.width.get(), height: size.height.get() }
            }
        },
        frame_limit: settings.frame_limit.map_or(FrameLimit::Off, FrameLimit::Fps),
        vsync: settings.vsync,
        tone_mapper: match render.tone_mapper {
            ToneMapper::AgX => mcp::ToneMapper::Agx,
            ToneMapper::PbrNeutral => mcp::ToneMapper::PbrNeutral,
        },
        debug_view: match render.debug_view {
            DebugView::Lit => mcp::DebugView::Lit,
            DebugView::BaseColor => mcp::DebugView::BaseColor,
            DebugView::Normal => mcp::DebugView::Normal,
            DebugView::Roughness => mcp::DebugView::Roughness,
            DebugView::Metallic => mcp::DebugView::Metallic,
            DebugView::Depth => mcp::DebugView::Depth,
            DebugView::Brightness => mcp::DebugView::Brightness,
            DebugView::Wireframe => mcp::DebugView::Wireframe,
            DebugView::ShadowCascades => mcp::DebugView::ShadowCascades,
            DebugView::ContactShadows => mcp::DebugView::ContactShadows,
            DebugView::AmbientOcclusion => mcp::DebugView::AmbientOcclusion,
        },
        show_ground: render.show_ground,
        shadows: render.shadows,
        contact_shadows: render.contact_shadows,
        ambient_occlusion: render.ambient_occlusion,
        sky_intensity: render.sky_intensity,
        sky_rotation_degrees: render.sky_rotation_degrees,
        panels: settings.panels,
        profiler_window: settings.profiler_window,
    }
}

pub fn settings_patch(
    settings: &Settings,
    change: &SettingsChange,
) -> Result<SettingsPatch, &'static str> {
    let current = &settings.render;
    let render_size = match change.render_size {
        None => None,
        Some(mcp::RenderSize::Window) => Some(RenderSize::Window),
        Some(mcp::RenderSize::Fixed { width, height }) => Some(RenderSize::Fixed(
            SurfaceSize::new(width, height).ok_or("the render size can't be zero")?,
        )),
    };
    Ok(SettingsPatch {
        ev100: change.ev100,
        light: change.light.map(|light| DirectionalLight {
            to_light: light.direction.map_or(current.light.to_light, Vec3::from_array),
            color: light.color.map_or(current.light.color, Vec3::from_array),
            illuminance: light.illuminance.unwrap_or(current.light.illuminance),
        }),
        fov_degrees: change.fov_degrees,
        render_size,
        frame_limit: change.frame_limit.map(|limit| match limit {
            FrameLimit::Off => None,
            FrameLimit::Fps(fps) => Some(fps),
        }),
        vsync: change.vsync,
        tone_mapper: change.tone_mapper.map(|tone_mapper| match tone_mapper {
            mcp::ToneMapper::Agx => ToneMapper::AgX,
            mcp::ToneMapper::PbrNeutral => ToneMapper::PbrNeutral,
        }),
        debug_view: change.debug_view.map(debug_view),
        show_ground: change.show_ground,
        shadows: change.shadows,
        contact_shadows: change.contact_shadows,
        ambient_occlusion: change.ambient_occlusion,
        sky_intensity: change.sky_intensity,
        sky_rotation_degrees: change.sky_rotation_degrees,
        panels: change.panels,
        profiler_window: change.profiler_window,
    })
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

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambient_occlusion_and_debug_view_round_trip_between_mcp_and_viewer() {
        let mut settings = Settings::default();
        assert!(settings_state(&settings).ambient_occlusion);

        let change = SettingsChange {
            ambient_occlusion: Some(false),
            debug_view: Some(mcp::DebugView::AmbientOcclusion),
            ..SettingsChange::default()
        };
        let patch = settings_patch(&settings, &change).expect("settings patch failed");
        settings.apply(&patch).expect("apply patch failed");

        let state = settings_state(&settings);
        assert!(!state.ambient_occlusion);
        assert_eq!(state.debug_view, mcp::DebugView::AmbientOcclusion);
        assert_eq!(debug_view(state.debug_view), DebugView::AmbientOcclusion);
    }
}
