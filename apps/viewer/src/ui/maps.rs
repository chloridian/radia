use std::path::{Path, PathBuf};

use assets::{ProjectMap, RecentMap};
use egui::{Button, CollapsingHeader, ComboBox, Key, Label, ProgressBar, RichText, TextEdit};

use crate::{
    loading::{LoadPhase, MapStatus, MapTarget},
    views::View,
};

const BENCHMARK_DISABLED: &str = "Unavailable while a benchmark is running";
const PICKER_OPEN: &str = "A folder picker is already open";
const BUILTIN_MAPS: [(&str, &str); 3] = [
    ("test", "Built-in test scene"),
    ("shadow_test", "Built-in shadow test scene"),
    ("culling_stress", "Built-in culling stress scene"),
];
const MIB: f64 = (1024 * 1024) as f64;

#[derive(Default)]
pub struct MapPickerState {
    pub project_title: Option<String>,
    pub recent_projects: Vec<PathBuf>,
    pub picking_project: bool,
    pub maps: Vec<ProjectMap>,
    pub recent: Vec<RecentMap>,
    pub list_error: Option<String>,
    pub open_error: Option<String>,
    pub filter: String,
    pub path_input: String,
    pub picker_open: bool,
}

pub enum PanelAction {
    RefreshMaps,
    OpenMap(MapTarget),
    PickProject,
    OpenProject(PathBuf),
    ShowProjectFolder,
    JumpToView(String),
    ClearEnvironment,
    RestoreDefaults,
}

pub fn show_maps(
    ui: &mut egui::Ui,
    map_status: Option<&MapStatus>,
    views: &[View],
    benchmark_running: bool,
    picker: &mut MapPickerState,
    actions: &mut Vec<PanelAction>,
) {
    CollapsingHeader::new("Maps").default_open(true).show(ui, |ui| {
        show_current_project(ui, benchmark_running, picker, actions);
        show_current_map(ui, map_status, benchmark_running, actions);
        if let Some(status) = map_status {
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
    picker: &MapPickerState,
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

fn show_current_map(
    ui: &mut egui::Ui,
    map_status: Option<&MapStatus>,
    benchmark_running: bool,
    actions: &mut Vec<PanelAction>,
) {
    match map_status {
        Some(status) => {
            let label = ui.add(Label::new(&status.name).truncate());
            if let Some(path) = &status.path {
                label.on_hover_text(path.display().to_string());
            }
        }
        None => {
            ui.label("No map open");
        }
    }
    ui.horizontal_wrapped(|ui| {
        let can_reopen = map_status.is_some() && !benchmark_running;
        let reopen_tip = if benchmark_running { BENCHMARK_DISABLED } else { "No map is open" };
        let reopen =
            ui.add_enabled(can_reopen, Button::new("Reopen")).on_disabled_hover_text(reopen_tip);
        if reopen.clicked()
            && let Some(status) = map_status
        {
            let target = match &status.path {
                Some(path) => MapTarget::Path(path.clone()),
                None => MapTarget::Name(status.name.clone()),
            };
            actions.push(PanelAction::OpenMap(target));
        }
    });
}

fn show_loading_status(ui: &mut egui::Ui, status: &MapStatus) {
    if status.phase == LoadPhase::Loading {
        let bar = if status.jobs_submitted > 0 {
            let fraction =
                (status.jobs_loaded as f32 / status.jobs_submitted as f32).clamp(0.0, 1.0);
            ProgressBar::new(fraction)
                .text(format!("Loading {}/{}", status.jobs_loaded, status.jobs_submitted))
        } else {
            ProgressBar::new(0.0).text("Loading map…").animate(true)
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
            .id_salt("map_errors")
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
    picker: &mut MapPickerState,
    actions: &mut Vec<PanelAction>,
) {
    let was_open = picker.picker_open;
    let response = CollapsingHeader::new("Open map").show(ui, |ui| {
        if !picker.recent.is_empty() {
            ui.strong("Recent maps");
            for entry in &picker.recent {
                let button = ui
                    .add_enabled(!benchmark_running, Button::new(&entry.name).truncate())
                    .on_hover_text(entry.path.display().to_string())
                    .on_disabled_hover_text(BENCHMARK_DISABLED);
                if button.clicked() {
                    actions.push(PanelAction::OpenMap(MapTarget::Path(entry.path.clone())));
                }
            }
            ui.separator();
        }
        show_project_section(ui, benchmark_running, picker, actions);
        ui.separator();
        show_path_section(ui, benchmark_running, picker, actions);
    });
    let is_open = response.body_returned.is_some();
    if !was_open && is_open {
        actions.push(PanelAction::RefreshMaps);
    }
    picker.picker_open = is_open;
}

fn show_project_section(
    ui: &mut egui::Ui,
    benchmark_running: bool,
    picker: &mut MapPickerState,
    actions: &mut Vec<PanelAction>,
) {
    ui.strong("Available maps");
    ui.horizontal(|ui| {
        ui.add(TextEdit::singleline(&mut picker.filter).hint_text("Filter maps…"));
        if !picker.filter.is_empty() && ui.button("Clear").clicked() {
            picker.filter.clear();
        }
    });
    if let Some(error) = &picker.list_error {
        ui.label(RichText::new(error).color(ui.visuals().error_fg_color));
    }
    let needle = picker.filter.trim().to_lowercase();
    let matches = |name: &str| needle.is_empty() || name.to_lowercase().contains(&needle);
    let mut shown = false;
    for (name, description) in BUILTIN_MAPS {
        if !matches(name) {
            continue;
        }
        shown = true;
        let button = ui
            .add_enabled(!benchmark_running, Button::new(name).truncate())
            .on_hover_text(description)
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if button.clicked() {
            actions.push(PanelAction::OpenMap(MapTarget::Name(name.to_owned())));
        }
    }
    for entry in &picker.maps {
        if !matches(&entry.name) {
            continue;
        }
        shown = true;
        let button = ui
            .add_enabled(!benchmark_running, Button::new(&entry.name).truncate())
            .on_hover_text(entry.path.display().to_string())
            .on_disabled_hover_text(BENCHMARK_DISABLED);
        if button.clicked() {
            actions.push(PanelAction::OpenMap(MapTarget::Name(entry.name.clone())));
        }
    }
    if !shown {
        ui.label("No matching maps");
    }
}

fn show_path_section(
    ui: &mut egui::Ui,
    benchmark_running: bool,
    picker: &mut MapPickerState,
    actions: &mut Vec<PanelAction>,
) {
    ui.horizontal(|ui| {
        let input =
            ui.add(TextEdit::singleline(&mut picker.path_input).hint_text("Path to .map file"));
        let trimmed = picker.path_input.trim();
        let can_open = !trimmed.is_empty() && !benchmark_running;
        let disabled_tip =
            if benchmark_running { BENCHMARK_DISABLED } else { "Enter a path to a .map file" };
        let open_clicked = ui
            .add_enabled(can_open, Button::new("Open"))
            .on_disabled_hover_text(disabled_tip)
            .clicked();
        let submitted =
            input.lost_focus() && ui.input(|state| state.key_pressed(Key::Enter)) && can_open;
        if open_clicked || submitted {
            actions.push(PanelAction::OpenMap(MapTarget::Path(PathBuf::from(trimmed))));
        }
    });
}
