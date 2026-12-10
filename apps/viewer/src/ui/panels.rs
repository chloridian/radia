use std::{net::SocketAddr, ops::RangeInclusive};

use egui::{
    Button, Checkbox, CollapsingHeader, ComboBox, Grid, Label, RichText, ScrollArea, Slider,
};
use glam::Vec3;
use profiler::Profiler;
use render::{
    EV100, HDRI_INTENSITY, HDRI_ROTATION_DEGREES, ILLUMINANCE, SUN_AZIMUTH_DEGREES,
    SUN_ELEVATION_DEGREES, ToneMapper, ViewMode,
};
use world::World;

use super::scenes::{self, PanelAction, ScenePickerState};
use crate::{
    environment::EnvironmentUiStatus,
    loading::SceneStatus,
    settings::{FOV_DEGREES, MAX_FPS, Settings},
    views::View,
};

const TONE_MAPPERS: [(ToneMapper, &str); 2] =
    [(ToneMapper::AgX, "AgX"), (ToneMapper::PbrNeutral, "PBR Neutral")];
const VIEW_MODES: [(ViewMode, &str); 11] = [
    (ViewMode::Lit, "Lit"),
    (ViewMode::BaseColor, "Base color"),
    (ViewMode::WorldNormal, "World normal"),
    (ViewMode::Roughness, "Roughness"),
    (ViewMode::Metallic, "Metallic"),
    (ViewMode::Depth, "Depth"),
    (ViewMode::Luminance, "Luminance"),
    (ViewMode::Wireframe, "Wireframe"),
    (ViewMode::ShadowCascades, "Shadow cascades"),
    (ViewMode::ContactShadows, "Contact shadows"),
    (ViewMode::AmbientOcclusion, "Ambient occlusion"),
];
const DEFAULT_FRAME_LIMIT: u32 = 60;
const MIN_FRAME_LIMIT: u32 = 30;

pub struct Panels<'a> {
    pub settings: &'a Settings,
    pub speed: f32,
    pub position: Vec3,
    pub draw_error: Option<&'a str>,
    pub world: &'a World,
    pub profiler: &'a Profiler,
    pub profiler_error: Option<&'a str>,
    pub mcp_error: Option<&'a str>,
    pub mcp_address: Option<SocketAddr>,
    pub scene_status: Option<&'a SceneStatus>,
    pub environment: EnvironmentUiStatus<'a>,
    pub views: &'a [View],
    pub benchmark_running: bool,
}

pub struct PanelOutput {
    pub settings: Settings,
    pub actions: Vec<PanelAction>,
}

pub fn show_panels(
    ui: &mut egui::Ui,
    panels: &Panels<'_>,
    picker: &mut ScenePickerState,
) -> PanelOutput {
    let mut edited = *panels.settings;
    let mut actions = Vec::new();
    egui::Panel::left("tools").default_size(280.0).show(ui, |ui| {
        ScrollArea::vertical().show(ui, |ui| {
            status(ui, panels);
            profiler(ui, panels, &mut edited.profiler_window);
            scenes::show_scenes(
                ui,
                panels.scene_status,
                panels.views,
                panels.benchmark_running,
                picker,
                &mut actions,
            );
            CollapsingHeader::new("Settings").default_open(true).show(ui, |ui| {
                settings_editor(
                    ui,
                    &mut edited,
                    panels.environment,
                    panels.benchmark_running,
                    &mut actions,
                );
            });
            CollapsingHeader::new("Objects").show(ui, |ui| objects(ui, panels.world));
        });
    });
    PanelOutput { settings: edited, actions }
}

fn status(ui: &mut egui::Ui, panels: &Panels<'_>) {
    match panels.draw_error {
        None => ui.label("Rendering normally"),
        Some(error) => ui.label(RichText::new(error).color(ui.visuals().error_fg_color)),
    };
    let Vec3 { x, y, z } = panels.position;
    ui.label(format!("Camera at {x:.1}, {y:.1}, {z:.1}, speed ×{:.2}", panels.speed));
    match (panels.mcp_error, panels.mcp_address) {
        (Some(error), _) => ui.label(RichText::new(error).color(ui.visuals().error_fg_color)),
        (None, Some(address)) => ui.label(format!("MCP at {address}")),
        (None, None) => ui.label("MCP is off"),
    };
}

fn profiler(ui: &mut egui::Ui, panels: &Panels<'_>, open: &mut bool) {
    ui.horizontal(|ui| {
        if let Some(average) = panels.profiler.recent_frame_time() {
            let fps = 1.0 / average.as_secs_f64().max(f64::EPSILON);
            ui.label(format!("{:.2} ms · {fps:.0} fps", average.as_secs_f64() * 1000.0));
        }
        ui.toggle_value(open, "Profiler (F12)");
    });
    if let Some(error) = panels.profiler_error {
        ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
    }
}

fn settings_editor(
    ui: &mut egui::Ui,
    edited: &mut Settings,
    environment: EnvironmentUiStatus<'_>,
    benchmark_running: bool,
    actions: &mut Vec<PanelAction>,
) {
    let render = &mut edited.render;
    Grid::new("settings").num_columns(2).show(ui, |ui| {
        ui.label("Field of view");
        ui.add(Slider::new(&mut edited.fov_degrees, f32_range(&FOV_DEGREES)).suffix("°"));
        ui.end_row();

        ui.label("Tone mapper");
        dropdown(ui, "tone mapper", &mut render.tone_mapper, &TONE_MAPPERS);
        ui.end_row();

        ui.label("EV100");
        ui.add(Slider::new(&mut render.ev100, f32_range(&EV100)).step_by(0.1));
        ui.end_row();

        ui.label("View mode");
        dropdown(ui, "view mode", &mut render.view_mode, &VIEW_MODES);
        ui.end_row();

        ui.label("Shadows");
        ui.checkbox(&mut render.shadow.enabled, "");
        ui.end_row();

        ui.label("Contact shadows");
        ui.add_enabled(
            render.shadow.enabled,
            Checkbox::new(&mut render.shadow.contact.enabled, ""),
        )
        .on_disabled_hover_text("Enable shadows to use contact shadows");
        ui.end_row();

        ui.label("Ambient occlusion");
        ui.checkbox(&mut render.ao.enabled, "");
        ui.end_row();

        ui.label("Vsync");
        ui.checkbox(&mut edited.vsync, "");
        ui.end_row();

        ui.label("Frame limit");
        frame_limit(ui, &mut edited.max_fps);
        ui.end_row();
    });
    ui.separator();
    ui.label("Sun");
    let sun = &mut edited.environment.sun;
    Grid::new("sun").num_columns(2).show(ui, |ui| {
        ui.label("Illuminance");
        ui.add(
            Slider::new(&mut sun.illuminance, f32_range(&ILLUMINANCE))
                .suffix(" lx")
                .logarithmic(true),
        );
        ui.end_row();
        ui.label("Color");
        color(ui, &mut sun.color);
        ui.end_row();
        ui.label("Elevation");
        ui.add(
            Slider::new(&mut sun.elevation_degrees, f32_range(&SUN_ELEVATION_DEGREES)).suffix("°"),
        );
        ui.end_row();
        ui.label("Azimuth");
        ui.add(Slider::new(&mut sun.azimuth_degrees, f32_range(&SUN_AZIMUTH_DEGREES)).suffix("°"));
        ui.end_row();
    });
    ui.separator();
    ui.label("Environment");
    match environment.active {
        Some(active) => {
            let name = active
                .path
                .file_name()
                .map_or_else(|| active.path.to_string_lossy(), |name| name.to_string_lossy());
            ui.horizontal(|ui| {
                ui.add(Label::new(name.as_ref()).truncate())
                    .on_hover_text(active.path.display().to_string());
                let clear = ui
                    .add_enabled(!benchmark_running, Button::new("Clear sky"))
                    .on_disabled_hover_text("Unavailable while a benchmark is running");
                if clear.clicked() {
                    actions.push(PanelAction::ClearEnvironment);
                }
            });
            Grid::new("environment").num_columns(2).show(ui, |ui| {
                ui.label("Sky intensity");
                ui.add(
                    Slider::new(&mut edited.environment.hdri_intensity, f32_range(&HDRI_INTENSITY))
                        .logarithmic(true),
                );
                ui.end_row();
                ui.label("Sky rotation");
                ui.add(
                    Slider::new(
                        &mut edited.environment.hdri_rotation_degrees,
                        f32_range(&HDRI_ROTATION_DEGREES),
                    )
                    .suffix("°"),
                );
                ui.end_row();
            });
        }
        None => {
            ui.label("Procedural sky");
        }
    }
    if let Some(loading) = environment.loading {
        let name = loading
            .file_name()
            .map_or_else(|| loading.to_string_lossy(), |name| name.to_string_lossy());
        ui.add(Label::new(format!("Loading {name}…")).truncate())
            .on_hover_text(loading.display().to_string());
    }
    if let Some(error) = environment.error {
        ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
    }
    ui.separator();
    if ui.button("Restore defaults").clicked() {
        actions.push(PanelAction::RestoreDefaults);
    }
}

fn dropdown<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    id: &str,
    value: &mut T,
    options: &[(T, &str)],
) {
    let selected = options.iter().find(|(option, _)| option == value).map_or("", |(_, name)| name);
    ComboBox::from_id_salt(id).selected_text(selected).show_ui(ui, |ui| {
        for (option, name) in options {
            ui.selectable_value(value, *option, *name);
        }
    });
}

fn f32_range(range: &RangeInclusive<f64>) -> RangeInclusive<f32> {
    (*range.start() as f32)..=(*range.end() as f32)
}

fn u32_range(range: &RangeInclusive<i64>) -> RangeInclusive<u32> {
    let start = u32::try_from(*range.start()).unwrap_or(0);
    let end = u32::try_from(*range.end()).unwrap_or(u32::MAX);
    start..=end
}

fn frame_limit(ui: &mut egui::Ui, max_fps: &mut u32) {
    ui.horizontal(|ui| {
        let mut on = *max_fps != 0;
        if ui.checkbox(&mut on, "").changed() {
            *max_fps = if on { DEFAULT_FRAME_LIMIT } else { 0 };
        }
        if on {
            let range = MIN_FRAME_LIMIT..=*u32_range(&MAX_FPS).end();
            ui.add(Slider::new(max_fps, range).suffix(" fps").logarithmic(true));
        }
    });
}

fn color(ui: &mut egui::Ui, color: &mut Vec3) {
    let mut rgb = color.to_array();
    if ui.color_edit_button_rgb(&mut rgb).changed() {
        *color = Vec3::from_array(rgb).clamp(Vec3::ZERO, Vec3::ONE);
    }
}

fn objects(ui: &mut egui::Ui, world: &World) {
    Grid::new("objects").num_columns(3).striped(true).show(ui, |ui| {
        for object in world.snapshot() {
            let Vec3 { x, y, z } = object.transform.position();
            ui.label(object.id.to_string());
            ui.label(format!(
                "mesh {} material {}",
                object.model.mesh.get(),
                object.model.material.get()
            ));
            ui.label(format!("{x:.2}, {y:.2}, {z:.2}"));
            ui.end_row();
        }
    });
}
