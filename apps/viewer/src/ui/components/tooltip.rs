use std::sync::Arc;

use egui::{
    Area, Color32, Context, Galley, Id, Order, Pos2, Rect, Shape, Stroke, Vec2, epaint::PathShape,
};

use crate::ui::theme::{self, Weight};

const PADDING: Vec2 = Vec2::new(12.0, 10.0);
const GAP: f32 = 8.0;
const DETAIL_GAP: f32 = 2.0;
const ARROW: Vec2 = Vec2::new(12.0, 6.0);
const SCREEN_MARGIN: f32 = 4.0;

pub struct Tooltip<'a> {
    pub title: &'a str,
    pub subtitle: Option<&'a str>,
    pub value: &'a str,
    pub details: &'a [(String, Color32)],
}

impl Tooltip<'_> {
    pub fn clearance(context: &Context) -> f32 {
        let (head, subtitle) = context.fonts_mut(|fonts| {
            let title = fonts.row_height(&theme::weighted(theme::SIZE_SM, Weight::SemiBold));
            let value = fonts.row_height(&theme::font(theme::SIZE_SM));
            let subtitle = fonts.row_height(&theme::font(theme::SIZE_XS));
            (title.max(value), subtitle)
        });
        ARROW.y + head + DETAIL_GAP + subtitle + PADDING.y * 2.0 + SCREEN_MARGIN
    }

    pub fn show(&self, context: &Context, id: Id, anchor: Rect, arrow: bool) {
        let screen = context.content_rect();
        Area::new(id).order(Order::Tooltip).interactable(false).fixed_pos(screen.min).show(
            context,
            |ui| {
                let painter = ui.painter();
                let layout =
                    |text: &str, font, color| painter.layout_no_wrap(text.to_owned(), font, color);
                let title = layout(
                    self.title,
                    theme::weighted(theme::SIZE_SM, Weight::SemiBold),
                    theme::TEXT_PRIMARY,
                );
                let value = layout(self.value, theme::font(theme::SIZE_SM), theme::TEXT_SECONDARY);
                let subtitle = self
                    .subtitle
                    .map(|text| layout(text, theme::font(theme::SIZE_XS), theme::TEXT_TERTIARY));
                let details: Vec<Arc<Galley>> = self
                    .details
                    .iter()
                    .map(|(text, color)| layout(text, theme::font(theme::SIZE_XS), *color))
                    .collect();
                let head = Vec2::new(
                    title.size().x + GAP + value.size().x,
                    title.size().y.max(value.size().y),
                );
                let subtitle_height = subtitle.as_ref().map_or(0.0, |g| DETAIL_GAP + g.size().y);
                let header_width = subtitle.as_ref().map_or(head.x, |g| head.x.max(g.size().x));
                let details_height = details.iter().map(|galley| galley.size().y).sum::<f32>()
                    + DETAIL_GAP * details.len().saturating_sub(1) as f32;
                let content = Vec2::new(
                    details.iter().map(|galley| galley.size().x).fold(header_width, f32::max),
                    head.y
                        + subtitle_height
                        + if details.is_empty() { 0.0 } else { GAP + details_height },
                );
                let size = content + PADDING * 2.0;
                let reach = theme::RADIUS_LG + ARROW.x / 2.0;
                let x = anchor.center().x;
                let left = (x - size.x / 2.0)
                    .min(screen.right() - SCREEN_MARGIN - size.x)
                    .max(screen.left() + SCREEN_MARGIN);
                let below = anchor.bottom() + ARROW.y;
                let above = anchor.top() - ARROW.y - size.y;
                let placement = if !arrow {
                    None
                } else if below + size.y <= screen.bottom() - SCREEN_MARGIN {
                    Some((below, below, -ARROW.y))
                } else if above >= screen.top() + SCREEN_MARGIN {
                    Some((above, above + size.y, ARROW.y))
                } else {
                    None
                };
                let (top, arrow) = match placement {
                    None => {
                        let top = below
                            .min(screen.bottom() - SCREEN_MARGIN - size.y)
                            .max(screen.top() + SCREEN_MARGIN);
                        (top, None)
                    }
                    Some((top, base, reach_y)) => {
                        let min_x = left + reach;
                        let max_x = left + size.x - reach;
                        let arrow = (min_x <= max_x)
                            .then(|| x.clamp(min_x, max_x))
                            .filter(|&arrow_x| anchor.x_range().contains(arrow_x))
                            .map(|arrow_x| {
                                let tip = Pos2::new(arrow_x, base);
                                let point = tip + Vec2::Y * reach_y;
                                let half = Vec2::X * ARROW.x / 2.0;
                                [point, tip + half, tip - half]
                            });
                        (top, arrow)
                    }
                };
                let rect = Rect::from_min_size(Pos2::new(left, top), size);
                painter.rect_filled(rect, theme::RADIUS_LG, theme::BG_RAISED);
                if let Some(arrow) = arrow {
                    painter.add(Shape::Path(PathShape::convex_polygon(
                        arrow.to_vec(),
                        theme::BG_RAISED,
                        Stroke::NONE,
                    )));
                }
                let mut cursor = rect.min + PADDING;
                let head_center = cursor.y + head.y / 2.0;
                let value_x = cursor.x + title.size().x + GAP;
                let title_y = head_center - title.size().y / 2.0;
                let value_y = head_center - value.size().y / 2.0;
                painter.galley(Pos2::new(cursor.x, title_y), title, theme::TEXT_PRIMARY);
                painter.galley(Pos2::new(value_x, value_y), value, theme::TEXT_SECONDARY);
                cursor.y += head.y;
                if let Some(subtitle) = subtitle {
                    cursor.y += DETAIL_GAP;
                    let height = subtitle.size().y;
                    painter.galley(cursor, subtitle, theme::TEXT_TERTIARY);
                    cursor.y += height;
                }
                if !details.is_empty() {
                    cursor.y += GAP;
                    for galley in details {
                        let height = galley.size().y;
                        painter.galley(cursor, galley, theme::TEXT_SECONDARY);
                        cursor.y += height + DETAIL_GAP;
                    }
                }
            },
        );
    }
}
