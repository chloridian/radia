use std::path::{Path, PathBuf};

use assets::ProjectScene;
use egui::{Button, CollapsingHeader, ComboBox, Label, ProgressBar, RichText, TextEdit};

use crate::{
    loading::{LoadPhase, SceneStatus, SceneTarget},
    views::View,
};

const BENCHMARK_DISABLED: &str = "Unavailable while a benchmark is running";
const PICKER_OPEN: &str = "A folder picker is already open";
const BUILTIN_SCENES: [(&str, &str); 3] = [
    ("test", "Built-in test scene"),
    ("shadow_test", "Built-in shadow test scene"),
    ("culling_stress", "Built-in culling stress scene"),
];
const MIB: f64 = (1024 * 1024) as f64;

#[derive(Default)]
pub struct ScenePickerState {
    pub project_title: Option<String>,
    pub recent_projects: Vec<PathBuf>,
    pub picking_project: bool,
    pub scenes: Vec<ProjectScene>,
    pub list_error: Option<String>,
    pub open_error: Option<String>,
    pub filter: String,
    pub picker_open: bool,
}

pub enum PanelAction {
    RefreshScenes,
    OpenScene(SceneTarget),
    PickProject,
    OpenProject(PathBuf),
    ShowProjectFolder,
    JumpToView(String),
    ClearEnvironment,
    SetTimeOfDay { hours: Option<f32>, scale: Option<f32> },
    ResumeTimeOfDay,
    SyncTimeOfDay,
    RestoreDefaults,
}

pub fn show_scenes(
    ui: &mut egui::Ui,
    scene_status: Option<&SceneStatus>,
    views: &[View],
    benchmark_running: bool,
    picker: &mut ScenePickerState,
    actions: &mut Vec<PanelAction>,
) {
    CollapsingHeader::new("Scenes").default_open(true).show(ui, |ui| {
        show_current_project(ui, benchmark_running, picker, actions);
        show_current_scene(ui, scene_status, benchmark_running, actions);
        if let Some(status) = scene_status {
            show_loading_status(ui, status);
        }
        if let Some(error) = &picker.open_error {
            ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
        }
        if !views.is_empty() {
            show_saved_views(ui, views, benchmark_running, actions);
        }
        show_open_picker(ui, benchmark_running, picker, actions);
    });
}

fn show_current_project(
    ui: &mut egui::Ui,
    benchmark_running: bool,
    picker: &ScenePickerState,
    actions: &mut Vec<PanelAction>,
) {
    match picker.project_title.as_deref() {
        Some(title) => {
            ui.add(Label::new(format!("Project: {title}")).truncate());
        }
        None => {
            ui.label("No project open");
        }
    }
    ui.horizontal_wrapped(|ui| {
        let can_pick = !benchmark_running && !picker.picking_project;
        let pick_tip = if benchmark_running { BENCHMARK_DISABLED } else { PICKER_OPEN };
        if ui
            .add_enabled(can_pick, Button::new("Open project…"))
            .on_disabled_hover_text(pick_tip)
            .clicked()
        {
            actions.push(PanelAction::PickProject);
        }
        if ui
            .add_enabled(picker.project_title.is_some(), Button::new("Show project folder"))
            .on_disabled_hover_text("No project is open")
            .clicked()
        {
            actions.push(PanelAction::ShowProjectFolder);
        }
    });
    if !picker.recent_projects.is_empty() {
        CollapsingHeader::new("Recent projects").show(ui, |ui| {
            for root in &picker.recent_projects {
                let button = ui
                    .add_enabled(!benchmark_running, Button::new(folder_name(root)).truncate())
                    .on_hover_text(root.display().to_string())
                    .on_disabled_hover_text(BENCHMARK_DISABLED);
                if button.clicked() {
                    actions.push(PanelAction::OpenProject(root.clone()));
                }
            }
        });
    }
}

fn folder_name(root: &Path) -> String {
    root.file_name()
        .map_or_else(|| root.display().to_string(), |name| name.to_string_lossy().into_owned())
}

fn show_current_scene(
    ui: &mut egui::Ui,
    scene_status: Option<&SceneStatus>,
    benchmark_running: bool,
    actions: &mut Vec<PanelAction>,
) {
    match scene_status {
        Some(status) => {
            let label = ui.add(Label::new(&status.name).truncate());
            if let Some(path) = &status.path {
                label.on_hover_text(path.display().to_string());
            }
        }
        None => {
            ui.label("No scene open");
        }
    }
    ui.horizontal_wrapped(|ui| {
        let can_reopen = scene_status.is_some() && !benchmark_running;
        let reopen_tip = if benchmark_running { BENCHMARK_DISABLED } else { "No scene is open" };
        let reopen = ui
            .add_enabled(can_reopen, Button::new("Reopen scene"))
            .on_disabled_hover_text(reopen_tip);
        if reopen.clicked()
            && let Some(status) = scene_status
        {
            let target = match &status.path {
                Some(path) => SceneTarget::Path(path.clone()),
                None => SceneTarget::Name(status.name.clone()),
            };
            actions.push(PanelAction::OpenScene(target));
        }
    });
}

fn show_loading_status(ui: &mut egui::Ui, status: &SceneStatus) {
    if status.phase == LoadPhase::Loading {
        let bar = if status.jobs_submitted > 0 {
            let fraction =
                (status.jobs_loaded as f32 / status.jobs_submitted as f32).clamp(0.0, 1.0);
            ProgressBar::new(fraction)
                .text(format!("Loading {}/{}", status.jobs_loaded, status.jobs_submitted))
        } else {
            ProgressBar::new(0.0).text("Loading scene…").animate(true)
        };
        ui.add(bar);
        if status.upload_pending_bytes > 0 {
            let pending_mib = status.upload_pending_bytes as f64 / MIB;
            ui.label(format!("{pending_mib:.1} MiB to upload"));
        }
    }
    if status.error_count > 0 {
        let error_color = ui.visuals().error_fg_color;
        CollapsingHeader::new(format!("Errors ({})", status.error_count))
            .id_salt("scene_errors")
            .show(ui, |ui| {
                for error in &status.errors {
                    ui.label(RichText::new(error).color(error_color));
                }
                let hidden = status.error_count.saturating_sub(status.errors.len());
                if hidden > 0 {
                    ui.label(RichText::new(format!("…and {hidden} more")).color(error_color));
                }
            });
    }
}

fn show_saved_views(
    ui: &mut egui::Ui,
    views: &[View],
    benchmark_running: bool,
    actions: &mut Vec<PanelAction>,
) {
    ui.add_enabled_ui(!benchmark_running, |ui| {
        ComboBox::from_label("Saved view").selected_text("Choose view…").show_ui(ui, |ui| {
            for view in views {
                if ui.selectable_label(false, &view.name).clicked() {
                    actions.push(PanelAction::JumpToView(view.name.clone()));
                }
            }
        });
    })
    .response
    .on_disabled_hover_text(BENCHMARK_DISABLED);
}

fn show_open_picker(
    ui: &mut egui::Ui,
    benchmark_running: bool,
    picker: &mut ScenePickerState,
    actions: &mut Vec<PanelAction>,
) {
    let was_open = picker.picker_open;
    let response = CollapsingHeader::new("Open scene")
        .show(ui, |ui| show_project_section(ui, benchmark_running, picker, actions));
    let is_open = response.body_returned.is_some();
    if !was_open && is_open {
        actions.push(PanelAction::RefreshScenes);
    }
    picker.picker_open = is_open;
}

fn show_project_section(
    ui: &mut egui::Ui,
    benchmark_running: bool,
    picker: &mut ScenePickerState,
    actions: &mut Vec<PanelAction>,
) {
    ui.strong("Available scenes");
    ui.horizontal(|ui| {
        ui.add(TextEdit::singleline(&mut picker.filter).hint_text("Filter scenes…"));
        if !picker.filter.is_empty() && ui.button("Clear filter").clicked() {
            picker.filter.clear();
        }
    });
    if let Some(error) = &picker.list_error {
        ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
    }
    let needle = picker.filter.trim().to_lowercase();
    let matches = |name: &str| needle.is_empty() || name.to_lowercase().contains(&needle);
    let mut shown = false;
    for (name, description) in BUILTIN_SCENES {
        if !matches(name) {
            continue;
        }
        shown = true;
        let button = ui
            .add_enabled(!benchmark_running, Button::new(name).truncate())
            .on_hover_text(description)
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if button.clicked() {
            actions.push(PanelAction::OpenScene(SceneTarget::Name(name.to_owned())));
        }
    }
    for entry in &picker.scenes {
        if !matches(&entry.name) {
            continue;
        }
        shown = true;
        let button = ui
            .add_enabled(!benchmark_running, Button::new(&entry.name).truncate())
            .on_hover_text(entry.path.display().to_string())
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if button.clicked() {
            actions.push(PanelAction::OpenScene(SceneTarget::Path(entry.path.clone())));
        }
    }
    if !shown {
        ui.label("No matching scenes");
    }
}
