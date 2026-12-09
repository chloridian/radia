use std::sync::Arc;
#[cfg(windows)]
use std::{env, fs, path::PathBuf};

use egui::{Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Stroke, Visuals};
#[cfg(windows)]
use tracing::warn;

pub const BG_CANVAS: Color32 = Color32::from_rgb(0x1B, 0x1B, 0x1B);
pub const BG_PANEL: Color32 = Color32::from_rgb(0x23, 0x23, 0x23);
pub const BG_RAISED: Color32 = Color32::from_rgb(0x2A, 0x2A, 0x2A);
pub const BG_HOVER: Color32 = Color32::from_rgb(0x3A, 0x3A, 0x3A);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(0x17, 0x17, 0x17);
pub const BORDER: Color32 = Color32::from_rgb(0x3D, 0x3D, 0x3D);
pub const BORDER_STRONG: Color32 = Color32::from_rgb(0x4A, 0x4A, 0x4A);
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xD9, 0xD9, 0xD9);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xA6, 0xA6, 0xA6);
pub const TEXT_TERTIARY: Color32 = Color32::from_rgb(0x7A, 0x7A, 0x7A);
pub const TEXT_DISABLED: Color32 = Color32::from_rgb(0x55, 0x55, 0x55);
pub const ACCENT: Color32 = Color32::from_rgb(0xD9, 0xD9, 0xD9);
pub const ACCENT_STRONG: Color32 = Color32::WHITE;
pub const STATE_HOVER: Color32 = Color32::from_rgba_premultiplied(0x0F, 0x0F, 0x0F, 0x0F);
pub const DANGER: Color32 = Color32::from_rgb(0xE5, 0x60, 0x5A);

pub const RADIUS_SM: f32 = 2.0;
pub const RADIUS_LG: f32 = 4.0;

pub const SIZE_XS: f32 = 11.0;
pub const SIZE_SM: f32 = 12.0;
pub const SIZE_MD: f32 = 13.0;

pub const ICONS: &str = "Lucide";
pub const CAPTION_ICONS: &str = "Caption Icons";
const INTER_REGULAR: &str = "Inter Regular";
const INTER_MEDIUM: &str = "Inter Medium";
const INTER_SEMIBOLD: &str = "Inter SemiBold";

const FONTS: [(&str, &[u8]); 4] = [
    (INTER_REGULAR, include_bytes!("../../assets/fonts/Inter-Regular.ttf")),
    (INTER_MEDIUM, include_bytes!("../../assets/fonts/Inter-Medium.ttf")),
    (INTER_SEMIBOLD, include_bytes!("../../assets/fonts/Inter-SemiBold.ttf")),
    (ICONS, include_bytes!("../../assets/fonts/Lucide.ttf")),
];
#[cfg(windows)]
const CAPTION_FONT_FILES: [&str; 2] = ["SegoeIcons.ttf", "segmdl2.ttf"];

#[derive(Clone, Copy)]
pub enum Weight {
    Regular,
    Medium,
    SemiBold,
}

impl Weight {
    fn family(self) -> FontFamily {
        match self {
            Self::Regular => FontFamily::Proportional,
            Self::Medium => FontFamily::Name(INTER_MEDIUM.into()),
            Self::SemiBold => FontFamily::Name(INTER_SEMIBOLD.into()),
        }
    }
}

pub fn font(size: f32) -> FontId {
    weighted(size, Weight::Regular)
}

pub fn weighted(size: f32, weight: Weight) -> FontId {
    FontId::new(size, weight.family())
}

pub fn line(color: Color32) -> Stroke {
    Stroke::new(1.0, color)
}

pub fn apply(context: &Context) {
    context.set_fonts(fonts());
    let mut visuals = Visuals::dark();
    visuals.panel_fill = BG_CANVAS;
    visuals.window_fill = BG_RAISED;
    visuals.window_stroke = line(BORDER);
    visuals.extreme_bg_color = BG_CANVAS;
    visuals.override_text_color = Some(TEXT_PRIMARY);
    visuals.selection.bg_fill = BG_HOVER;
    visuals.widgets.noninteractive.bg_stroke = line(BORDER_SUBTLE);
    context.set_visuals(visuals);
}

fn fonts() -> FontDefinitions {
    let mut definitions = FontDefinitions::default();
    for (name, bytes) in FONTS {
        definitions.font_data.insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    if let Some(proportional) = definitions.families.get_mut(&FontFamily::Proportional) {
        proportional.insert(0, INTER_REGULAR.to_owned());
    }
    for name in [INTER_MEDIUM, INTER_SEMIBOLD, ICONS] {
        definitions.families.insert(FontFamily::Name(name.into()), vec![name.to_owned()]);
    }
    let caption = caption_font(&mut definitions);
    definitions.families.insert(FontFamily::Name(CAPTION_ICONS.into()), vec![caption.to_owned()]);
    definitions
}

#[cfg(windows)]
fn caption_font(definitions: &mut FontDefinitions) -> &'static str {
    let fonts = env::var_os("WINDIR").map(|windows| PathBuf::from(windows).join("Fonts"));
    let bytes = fonts.and_then(|fonts| {
        CAPTION_FONT_FILES.iter().find_map(|file| fs::read(fonts.join(file)).ok())
    });
    match bytes {
        Some(bytes) => {
            definitions
                .font_data
                .insert(CAPTION_ICONS.to_owned(), Arc::new(FontData::from_owned(bytes)));
            CAPTION_ICONS
        }
        None => {
            warn!(
                "the Windows caption icon font wasn't found, so the caption buttons have no icons"
            );
            ICONS
        }
    }
}

#[cfg(not(windows))]
fn caption_font(_definitions: &mut FontDefinitions) -> &'static str {
    ICONS
}
