use std::{net::SocketAddr, ops::RangeInclusive};

use egui::{
    Button, Checkbox, CollapsingHeader, ComboBox, DragValue, Grid, Label, RichText, ScrollArea,
    Slider,
};
use glam::Vec3;
use profiler::Profiler;
use render::{DebugView, Lighting, RENDER_SIDE, RenderSize, SurfaceSize, ToneMapper};
use world::World;

use super::maps::{self, MapPickerState, PanelAction};
use crate::{
    environment::EnvironmentUiStatus,
    lighting::{EV100, ILLUMINANCE, SKY_INTENSITY, SKY_ROTATION_DEGREES},
    loading::MapStatus,
    settings::{FOV_DEGREES, MAX_FPS, Settings},
    views::View,
};

const TONE_MAPPERS: [(ToneMapper, &str); 2] =
    [(ToneMapper::AgX, "AgX"), (ToneMapper::PbrNeutral, "PBR Neutral")];
const DEBUG_VIEWS: [(DebugView, &str); 11] = [
    (DebugView::Lit, "Lit"),
    (DebugView::BaseColor, "Base color"),
    (DebugView::Normal, "Normal"),
    (DebugView::Roughness, "Roughness"),
    (DebugView::Metallic, "Metallic"),
    (DebugView::Depth, "Depth"),
    (DebugView::Brightness, "Brightness"),
    (DebugView::Wireframe, "Wireframe"),
    (DebugView::ShadowCascades, "Shadow cascades"),
    (DebugView::ContactShadows, "Contact shadows"),
    (DebugView::AmbientOcclusion, "Ambient occlusion"),
];
const DEFAULT_FRAME_LIMIT: u32 = 60;

#[derive(Clone, Copy)]
struct SunAngles {
    elevation: f32,
    azimuth: f32,
    to_light: Vec3,
}

impl SunAngles {
    fn from_direction(to_light: Vec3) -> Self {
        Self {
            elevation: to_light.y.clamp(-1.0, 1.0).asin().to_degrees(),
            azimuth: to_light.x.atan2(to_light.z).to_degrees(),
            to_light,
        }
    }
}

pub struct Panels<'a> {
    pub settings: &'a Settings,
    pub lighting: &'a Lighting,
    pub speed: f32,
    pub position: Vec3,
    pub draw_error: Option<&'a str>,
    pub world: &'a World,
    pub profiler: &'a Profiler,
    pub profiler_error: Option<&'a str>,
    pub mcp_error: Option<&'a str>,
    pub mcp_address: Option<SocketAddr>,
    pub map_status: Option<&'a MapStatus>,
    pub environment: EnvironmentUiStatus<'a>,
    pub views: &'a [View],
    pub benchmark_running: bool,
}

pub struct PanelOutput {
    pub settings: Settings,
    pub lighting: Lighting,
    pub actions: Vec<PanelAction>,
}

pub fn show_panels(
    ui: &mut egui::Ui,
    panels: &Panels<'_>,
    picker: &mut MapPickerState,
) -> PanelOutput {
    let mut edited = *panels.settings;
    let mut lighting = *panels.lighting;
    let mut actions = Vec::new();
    egui::Panel::left("tools").default_size(280.0).show(ui, |ui| {
        ScrollArea::vertical().show(ui, |ui| {
            status(ui, panels);
            profiler(ui, panels, &mut edited.profiler_window);
            maps::show_maps(
                ui,
                panels.map_status,
                panels.views,
                panels.benchmark_running,
                picker,
                &mut actions,
            );
            CollapsingHeader::new("Settings").default_open(true).show(ui, |ui| {
                settings_editor(
                    ui,
                    &mut edited,
                    &mut lighting,
                    panels.environment,
                    panels.benchmark_running,
                    &mut actions,
                );
            });
            CollapsingHeader::new("Objects").show(ui, |ui| objects(ui, panels.world));
        });
    });
    PanelOutput { settings: edited, lighting, actions }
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
    lighting: &mut Lighting,
    environment: EnvironmentUiStatus<'_>,
    benchmark_running: bool,
    actions: &mut Vec<PanelAction>,
) {
    let render = &mut edited.render;
    Grid::new("settings").num_columns(2).show(ui, |ui| {
        ui.label("EV100");
        ui.add(Slider::new(&mut lighting.ev100, EV100).step_by(0.1));
        ui.end_row();

        ui.label("Field of view");
        ui.add(Slider::new(&mut edited.fov_degrees, f32_range(&FOV_DEGREES)).suffix("°"));
        ui.end_row();

        ui.label("Tone mapper");
        choice(ui, "tone mapper", &mut render.tone_mapper, &TONE_MAPPERS);
        ui.end_row();

        ui.label("Debug view");
        choice(ui, "debug view", &mut render.debug_view, &DEBUG_VIEWS);
        ui.end_row();

        ui.label("Shadows");
        ui.checkbox(&mut render.shadows, "");
        ui.end_row();

        ui.label("Contact shadows");
        ui.add_enabled(render.shadows, Checkbox::new(&mut render.contact_shadows, ""))
            .on_disabled_hover_text("Enable shadows to use contact shadows");
        ui.end_row();

        ui.label("Ambient occlusion");
        ui.checkbox(&mut render.ambient_occlusion, "");
        ui.end_row();

        ui.label("Vsync");
        ui.checkbox(&mut edited.vsync, "");
        ui.end_row();

        ui.label("Frame limit");
        frame_limit(ui, &mut edited.frame_limit);
        ui.end_row();

        ui.label("Render size");
        render_size(ui, &mut render.render_size);
        ui.end_row();
    });
    ui.separator();
    ui.label("Sun");
    Grid::new("sun").num_columns(2).show(ui, |ui| {
        ui.label("Illuminance");
        ui.add(
            Slider::new(&mut lighting.light.illuminance, ILLUMINANCE)
                .suffix(" lx")
                .logarithmic(true),
        );
        ui.end_row();
        ui.label("Color");
        color(ui, &mut lighting.light.color);
        ui.end_row();
        direction(ui, &mut lighting.light.to_light);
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
                    .add_enabled(!benchmark_running, Button::new("Clear"))
                    .on_disabled_hover_text("Unavailable while a benchmark is running");
                if clear.clicked() {
                    actions.push(PanelAction::ClearEnvironment);
                }
            });
            Grid::new("environment").num_columns(2).show(ui, |ui| {
                ui.label("Sky intensity");
                ui.add(Slider::new(&mut lighting.sky_intensity, SKY_INTENSITY).logarithmic(true));
                ui.end_row();
                ui.label("Sky rotation");
                ui.add(
                    Slider::new(&mut lighting.sky_rotation_degrees, SKY_ROTATION_DEGREES)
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

fn choice<T: Copy + PartialEq>(ui: &mut egui::Ui, id: &str, value: &mut T, options: &[(T, &str)]) {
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

fn frame_limit(ui: &mut egui::Ui, limit: &mut Option<u32>) {
    ui.horizontal(|ui| {
        let mut on = limit.is_some();
        if ui.checkbox(&mut on, "").changed() {
            *limit = on.then_some(DEFAULT_FRAME_LIMIT);
        }
        if let Some(fps) = limit {
            ui.add(Slider::new(fps, u32_range(&MAX_FPS)).suffix(" fps").logarithmic(true));
        }
    });
}

fn render_size(ui: &mut egui::Ui, size: &mut RenderSize) {
    ui.horizontal(|ui| {
        let mut fixed = matches!(size, RenderSize::Fixed(_));
        if ui.checkbox(&mut fixed, "Fixed").changed() {
            *size = if fixed {
                SurfaceSize::new(1920, 1080).map_or(RenderSize::Window, RenderSize::Fixed)
            } else {
                RenderSize::Window
            };
        }
        if let RenderSize::Fixed(fixed) = size {
            let (mut width, mut height) = (fixed.width.get(), fixed.height.get());
            ui.add(DragValue::new(&mut width).range(RENDER_SIDE));
            ui.add(DragValue::new(&mut height).range(RENDER_SIDE));
            if let Some(resized) = SurfaceSize::new(width, height) {
                *fixed = resized;
            }
        }
    });
}

fn direction(ui: &mut egui::Ui, to_light: &mut Vec3) {
    let id = egui::Id::unique("sun direction");
    let remembered = ui.data(|data| data.get_temp::<SunAngles>(id));
    let SunAngles { mut elevation, mut azimuth, .. } = remembered
        .filter(|angles| angles.to_light.abs_diff_eq(*to_light, 1e-5))
        .unwrap_or_else(|| SunAngles::from_direction(*to_light));
    ui.label("Elevation");
    let elevation_changed = ui.add(Slider::new(&mut elevation, -90.0..=90.0).suffix("°")).changed();
    ui.end_row();
    ui.label("Azimuth");
    let azimuth_changed = ui.add(Slider::new(&mut azimuth, -180.0..=180.0).suffix("°")).changed();
    ui.end_row();
    if elevation_changed || azimuth_changed {
        let (elevation, azimuth) = (elevation.to_radians(), azimuth.to_radians());
        let flat = elevation.cos().max(0.0);
        *to_light = Vec3::new(flat * azimuth.sin(), elevation.sin(), flat * azimuth.cos());
    }
    let angles = SunAngles { elevation, azimuth, to_light: *to_light };
    ui.data_mut(|data| data.insert_temp(id, angles));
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
