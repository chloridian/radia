use egui::{Align2, Color32, FontFamily, FontId, Painter, Pos2};

use crate::ui::theme;

const CAPTION_GLYPH: f32 = 10.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    StepBack,
    StepForward,
    SkipForward,
    ChevronDown,
    ChevronUp,
    ChevronRight,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Caption {
    Minimize,
    Maximize,
    Restore,
    Close,
}

impl Icon {
    fn glyph(self) -> char {
        match self {
            Self::StepBack => '\u{e3e9}',
            Self::StepForward => '\u{e3ea}',
            Self::SkipForward => '\u{e160}',
            Self::ChevronDown => '\u{e06d}',
            Self::ChevronUp => '\u{e070}',
            Self::ChevronRight => '\u{e06f}',
        }
    }
}

impl Caption {
    #[cfg(windows)]
    fn glyph(self) -> char {
        match self {
            Self::Minimize => '\u{e921}',
            Self::Maximize => '\u{e922}',
            Self::Restore => '\u{e923}',
            Self::Close => '\u{e8bb}',
        }
    }

    #[cfg(not(windows))]
    fn glyph(self) -> char {
        match self {
            Self::Minimize => '\u{e11c}',
            Self::Maximize | Self::Restore => '\u{e167}',
            Self::Close => '\u{e1b2}',
        }
    }
}

pub fn paint(painter: &Painter, center: Pos2, size: f32, icon: Icon, color: Color32) {
    glyph(painter, center, icon.glyph(), FontId::new(size, family(theme::ICONS)), color);
}

pub fn paint_caption(painter: &Painter, center: Pos2, caption: Caption, color: Color32) {
    let font = FontId::new(CAPTION_GLYPH, family(theme::CAPTION_ICONS));
    glyph(painter, center, caption.glyph(), font, color);
}

fn glyph(painter: &Painter, center: Pos2, glyph: char, font: FontId, color: Color32) {
    painter.text(center, Align2::CENTER_CENTER, glyph, font, color);
}

fn family(name: &str) -> FontFamily {
    FontFamily::Name(name.into())
}
