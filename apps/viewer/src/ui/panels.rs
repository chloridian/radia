use std::{net::SocketAddr, ops::RangeInclusive};

use egui::{
    Button, Checkbox, CollapsingHeader, ComboBox, Grid, Label, RichText, ScrollArea, Slider,
    SliderClamping,
};
use glam::Vec3;
use profiler::Profiler;
use render::{
    AntiAliasingMode, EV100, EXPOSURE_COMPENSATION, ExposureMode, HDRI_INTENSITY,
    HDRI_ROTATION_DEGREES, ILLUMINANCE, MeteringMode, TAA_SHARPNESS, ToneMapper, ViewMode,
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
const METERING_MODES: [(MeteringMode, &str); 2] =
    [(MeteringMode::CenterWeighted, "Center-weighted"), (MeteringMode::Average, "Average")];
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
const TIME_OF_DAY_SLIDER_HOURS: RangeInclusive<f32> = 0.0..=24.0;
const TIME_OF_DAY_SLIDER_SPEED: RangeInclusive<f32> = -60.0..=60.0;
const BENCHMARK_DISABLED: &str = "Unavailable while a benchmark is running";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TimeOfDayPanelState {
    pub hours: f32,
    pub scale: f32,
    pub is_override: bool,
    pub has_scene_clock: bool,
}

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
    pub time_of_day: TimeOfDayPanelState,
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
                    panels.time_of_day,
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
    time_of_day: TimeOfDayPanelState,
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

        ui.label("Anti-aliasing");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut render.anti_aliasing, AntiAliasingMode::Off, "Off");
            ui.selectable_value(&mut render.anti_aliasing, AntiAliasingMode::Taa, "TAA");
        });
        ui.end_row();

        ui.label("Sharpness");
        ui.add_enabled(
            render.anti_aliasing == AntiAliasingMode::Taa,
            Slider::new(&mut render.taa.sharpness, f32_range(&TAA_SHARPNESS)).step_by(0.05),
        )
        .on_disabled_hover_text("Enable TAA to adjust sharpness");
        ui.end_row();

        ui.label("Exposure");
        ui.horizontal(|ui| {
            ui.selectable_value(&mut render.exposure.mode, ExposureMode::Auto, "Auto");
            ui.selectable_value(&mut render.exposure.mode, ExposureMode::Manual, "Manual");
        });
        ui.end_row();

        match render.exposure.mode {
            ExposureMode::Auto => {
                ui.label("Compensation");
                ui.add(
                    Slider::new(
                        &mut render.exposure.compensation,
                        f32_range(&EXPOSURE_COMPENSATION),
                    )
                    .step_by(0.1)
                    .suffix(" EV"),
                );
                ui.end_row();

                ui.label("Metering");
                dropdown(ui, "metering", &mut render.exposure.metering, &METERING_MODES);
                ui.end_row();
            }
            ExposureMode::Manual => {
                ui.label("EV100");
                ui.add(
                    Slider::new(&mut render.exposure.ev100, f32_range(&EV100))
                        .step_by(0.1)
                        .suffix(" EV"),
                );
                ui.end_row();
            }
        }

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

        ui.label("Half resolution");
        ui.add_enabled(render.ao.enabled, Checkbox::new(&mut render.ao.half_res, ""))
            .on_disabled_hover_text("Enable ambient occlusion to change resolution");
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
        let mut hours = time_of_day.hours;
        ui.label("Time of day");
        let hours_slider = ui
            .add_enabled(
                !benchmark_running,
                Slider::new(&mut hours, TIME_OF_DAY_SLIDER_HOURS)
                    .clamping(SliderClamping::Never)
                    .custom_formatter(|value, _| format_hours_hhmm(value))
                    .custom_parser(parse_hours_hhmm),
            )
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if hours_slider.changed() && hours != time_of_day.hours {
            actions.push(PanelAction::SetTimeOfDay {
                hours: Some(hours.clamp(0.0, 24.0)),
                scale: None,
            });
        }
        ui.end_row();

        let mut scale = time_of_day.scale;
        ui.label("Speed");
        let speed_slider = ui
            .add_enabled(
                !benchmark_running,
                Slider::new(&mut scale, TIME_OF_DAY_SLIDER_SPEED)
                    .clamping(SliderClamping::Never)
                    .fixed_decimals(1)
                    .suffix(" min/s"),
            )
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if speed_slider.changed() && scale != time_of_day.scale {
            actions.push(PanelAction::SetTimeOfDay {
                hours: None,
                scale: Some(scale.clamp(-1440.0, 1440.0)),
            });
        }
        ui.end_row();
    });
    ui.horizontal(|ui| {
        let paused = time_of_day.scale == 0.0;
        let toggle_label = if paused { "Resume" } else { "Pause" };
        let toggle = ui
            .add_enabled(!benchmark_running, Button::new(toggle_label))
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if toggle.clicked() {
            if paused {
                actions.push(PanelAction::ResumeTimeOfDay);
            } else {
                actions.push(PanelAction::SetTimeOfDay { hours: None, scale: Some(0.0) });
            }
        }
        if time_of_day.has_scene_clock {
            let sync_disabled_hint = if benchmark_running {
                BENCHMARK_DISABLED
            } else {
                "Already synced to live UTC time"
            };
            let sync = ui
                .add_enabled(
                    !benchmark_running && time_of_day.is_override,
                    Button::new("Sync to live"),
                )
                .on_disabled_hover_text(sync_disabled_hint);
            if sync.clicked() {
                actions.push(PanelAction::SyncTimeOfDay);
            }
        }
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
                    .on_disabled_hover_text(BENCHMARK_DISABLED);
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

fn format_hours_hhmm(value: f64) -> String {
    let total_minutes = (value.rem_euclid(24.0) * 60.0).round() as u32 % (24 * 60);
    format!("{:02}:{:02}", total_minutes / 60, total_minutes % 60)
}

fn parse_hours_hhmm(text: &str) -> Option<f64> {
    let trimmed = text.trim();
    if let Some((hours, minutes)) = trimmed.split_once(':') {
        let h: u32 = hours.trim().parse().ok()?;
        let m: u32 = minutes.trim().parse().ok()?;
        if h > 24 || m >= 60 || (h == 24 && m > 0) {
            return None;
        }
        return Some(f64::from(h) + f64::from(m) / 60.0);
    }
    let parsed: f64 = trimmed.parse().ok()?;
    (0.0..=24.0).contains(&parsed).then_some(parsed)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn open_panel_does_not_emit_time_of_day_override_without_user_input() {
        let context = egui::Context::default();
        let settings = Settings::default();
        let world = World::default();
        let profiler = Profiler::default();
        let mut picker = ScenePickerState::default();
        for hours in [10.123_456, 10.124_012, 23.999_9] {
            let panels = Panels {
                settings: &settings,
                speed: 1.0,
                position: Vec3::ZERO,
                draw_error: None,
                world: &world,
                profiler: &profiler,
                profiler_error: None,
                mcp_error: None,
                mcp_address: None,
                scene_status: None,
                environment: EnvironmentUiStatus { active: None, loading: None, error: None },
                time_of_day: TimeOfDayPanelState {
                    hours,
                    scale: 2.0,
                    is_override: false,
                    has_scene_clock: true,
                },
                views: &[],
                benchmark_running: false,
            };
            let mut output = None;
            let mut full_output = context.run_ui(egui::RawInput::default(), |ui| {
                output = Some(show_panels(ui, &panels, &mut picker));
            });
            full_output.textures_delta.clear();
            let actions = output.expect("panel did not run").actions;
            assert!(
                actions.is_empty(),
                "passive frame at hours={hours} emitted unexpected actions"
            );
        }
    }

    #[test]
    fn hours_format_and_parse_round_trip() {
        assert_eq!(format_hours_hhmm(0.0), "00:00");
        assert_eq!(format_hours_hhmm(6.5), "06:30");
        assert_eq!(format_hours_hhmm(23.75), "23:45");
        assert_eq!(format_hours_hhmm(24.0), "00:00");

        assert_eq!(parse_hours_hhmm("06:30"), Some(6.5));
        assert_eq!(parse_hours_hhmm("14.25"), Some(14.25));
        assert_eq!(parse_hours_hhmm("24:00"), Some(24.0));
        assert_eq!(parse_hours_hhmm("24:01"), None);
        assert_eq!(parse_hours_hhmm("12:60"), None);
        assert_eq!(parse_hours_hhmm("-1"), None);
    }
}
