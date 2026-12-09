use egui::{Align2, Id, Pos2, Rect, Sense, Vec2};

use super::{Menu, MenuItem};
use crate::ui::{
    icons::{self, Icon},
    theme::{self, Weight},
};

const HEIGHT: f32 = 22.0;
const PADDING_LEFT: f32 = 6.0;
const PADDING_RIGHT: f32 = 4.0;
const CHEVRON: f32 = 12.0;

#[derive(Default)]
pub struct Dropdown {
    open: bool,
}

impl Dropdown {
    pub fn show<T: Copy + PartialEq>(
        &mut self,
        ui: &egui::Ui,
        id: Id,
        slot: Rect,
        menu_anchor: Rect,
        value: &mut T,
        options: &[(T, &str)],
        unavailable: &[&str],
    ) {
        let rect = Rect::from_center_size(slot.center(), Vec2::new(slot.width(), HEIGHT));
        let response = ui.interact(rect, id, Sense::click());
        let painter = ui.painter();
        let current = options.iter().find(|(option, _)| option == value);
        painter.text(
            Pos2::new(rect.left() + PADDING_LEFT, rect.center().y),
            Align2::LEFT_CENTER,
            current.map_or("", |&(_, label)| label),
            theme::weighted(theme::SIZE_SM, Weight::Medium),
            theme::TEXT_PRIMARY,
        );
        icons::paint(
            painter,
            Pos2::new(rect.right() - PADDING_RIGHT - CHEVRON / 2.0, rect.center().y),
            CHEVRON,
            Icon::ChevronDown,
            theme::TEXT_TERTIARY,
        );
        if response.clicked() {
            self.open = true;
            return;
        }
        if !self.open {
            return;
        }
        let order: Vec<(T, &str)> = current
            .into_iter()
            .chain(options.iter().filter(|(option, _)| option != value))
            .copied()
            .collect();
        let item = |label, current: bool, enabled| MenuItem {
            label,
            current,
            enabled,
            trailing: current.then_some(Icon::ChevronUp),
        };
        let items: Vec<MenuItem<'_>> = order
            .iter()
            .map(|&(option, label)| item(label, option == *value, true))
            .chain(unavailable.iter().map(|&label| item(label, false, false)))
            .collect();
        let position = Pos2::new(menu_anchor.left(), Menu::top_for_first_row(rect.center().y));
        let text_left = rect.left() + PADDING_LEFT;
        let menu =
            Menu::show(ui.ctx(), id.with("menu"), position, menu_anchor.width(), text_left, &items);
        if let Some(&(option, _)) = menu.clicked.and_then(|index| order.get(index)) {
            *value = option;
            self.open = false;
        } else if menu.dismissed {
            self.open = false;
        }
    }
}
