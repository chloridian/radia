use egui::{Align2, Area, Context, Id, Order, Pos2, Rect, Sense, StrokeKind, Vec2};

use crate::ui::{
    icons::{self, Icon},
    theme::{self, Weight},
};

const ROW: f32 = 24.0;
const BORDER: f32 = 1.0;
const PADDING_RIGHT: f32 = 5.0;
const TRAILING: f32 = 12.0;

pub struct MenuItem<'a> {
    pub label: &'a str,
    pub current: bool,
    pub enabled: bool,
    pub trailing: Option<Icon>,
}

pub struct Menu {
    pub clicked: Option<usize>,
    pub dismissed: bool,
}

impl Menu {
    pub fn top_for_first_row(center: f32) -> f32 {
        center - BORDER - ROW / 2.0
    }

    pub fn show(
        context: &Context,
        id: Id,
        position: Pos2,
        width: f32,
        text_left: f32,
        items: &[MenuItem<'_>],
    ) -> Self {
        let mut clicked = None;
        let area = Area::new(id).order(Order::Foreground).fixed_pos(position).show(context, |ui| {
            let size = Vec2::new(width, ROW * items.len() as f32 + BORDER * 2.0);
            let (menu, _) = ui.allocate_exact_size(size, Sense::click());
            ui.painter().rect(
                menu,
                0.0,
                theme::BG_PANEL,
                theme::line(theme::BORDER_SUBTLE),
                StrokeKind::Inside,
            );
            let mut top = menu.top() + BORDER;
            for (index, item) in items.iter().enumerate() {
                let row = Rect::from_min_size(
                    Pos2::new(menu.left() + BORDER, top),
                    Vec2::new(width - BORDER * 2.0, ROW),
                );
                top += ROW;
                let sense = if item.enabled { Sense::click() } else { Sense::hover() };
                let response = ui.interact(row, id.with(index), sense);
                let painter = ui.painter();
                if item.enabled && response.hovered() {
                    painter.rect_filled(row, 0.0, theme::STATE_HOVER);
                }
                let (font, color) = match (item.current, item.enabled) {
                    (true, _) => {
                        (theme::weighted(theme::SIZE_SM, Weight::Medium), theme::TEXT_PRIMARY)
                    }
                    (false, true) => (theme::font(theme::SIZE_SM), theme::TEXT_SECONDARY),
                    (false, false) => (theme::font(theme::SIZE_SM), theme::TEXT_DISABLED),
                };
                painter.text(
                    Pos2::new(text_left, row.center().y),
                    Align2::LEFT_CENTER,
                    item.label,
                    font,
                    color,
                );
                if let Some(icon) = item.trailing {
                    let center =
                        Pos2::new(row.right() - PADDING_RIGHT - TRAILING / 2.0, row.center().y);
                    icons::paint(painter, center, TRAILING, icon, theme::TEXT_TERTIARY);
                }
                if response.clicked() {
                    clicked = Some(index);
                }
            }
        });
        Self { clicked, dismissed: area.response.clicked_elsewhere() }
    }
}
