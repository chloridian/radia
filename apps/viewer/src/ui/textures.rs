use std::{collections::HashMap, mem, sync::Arc};

use egui::{ColorImage, ImageData, TextureId, TextureOptions, TexturesDelta, epaint::ImageDelta};
use thiserror::Error;

const BUDGET_BYTES: usize = 64 * 1024 * 1024;
const BYTES_PER_PIXEL: usize = 4;

#[derive(Default)]
pub struct TextureChanges {
    set: Vec<(TextureId, ImageDelta)>,
    free: Vec<TextureId>,
}

#[derive(Clone, Debug, Error, PartialEq, Eq)]
pub enum TextureError {
    #[error("egui textures would need more than {} MiB", BUDGET_BYTES >> 20)]
    OverBudget,
    #[error("an egui texture change doesn't fit its texture")]
    OutOfBounds,
    #[error("an egui texture change is for a texture that doesn't exist")]
    Missing,
}

struct Stored {
    image: Arc<ColorImage>,
    options: TextureOptions,
}

#[derive(Default)]
pub struct TextureCopies {
    copies: HashMap<TextureId, Stored>,
    bytes: usize,
}

impl TextureChanges {
    pub fn take(delta: &mut TexturesDelta) -> Self {
        let set = mem::take(&mut delta.set)
            .into_iter()
            .flat_map(|(id, deltas)| deltas.into_iter().map(move |delta| (id, delta)))
            .collect();
        Self { set, free: mem::take(&mut delta.free).into_iter().collect() }
    }

    pub fn set(&self) -> &[(TextureId, ImageDelta)] {
        &self.set
    }

    pub fn free(&self) -> &[TextureId] {
        &self.free
    }
}

impl TextureCopies {
    pub fn record(&mut self, changes: &TextureChanges) -> Result<(), TextureError> {
        self.validate(changes)?;
        for (id, delta) in &changes.set {
            self.apply(*id, delta);
        }
        Ok(())
    }

    pub fn free(&mut self, ids: &[TextureId]) {
        for id in ids {
            if let Some(copy) = self.copies.remove(id) {
                self.bytes -= image_bytes(&copy.image);
            }
        }
    }

    pub fn deltas(&self) -> impl Iterator<Item = (TextureId, ImageDelta)> + '_ {
        self.copies.iter().map(|(id, copy)| {
            (*id, ImageDelta::full(ImageData::Color(Arc::clone(&copy.image)), copy.options))
        })
    }

    pub fn sizes(&self) -> impl Iterator<Item = (TextureId, u64)> + '_ {
        self.copies.iter().map(|(id, copy)| (*id, image_bytes(&copy.image) as u64))
    }

    fn validate(&self, changes: &TextureChanges) -> Result<(), TextureError> {
        let mut bytes = self.bytes;
        let mut staged: HashMap<TextureId, ([usize; 2], usize)> = HashMap::new();
        for (id, delta) in &changes.set {
            let ImageData::Color(image) = &delta.image;
            let Some([x, y]) = delta.pos else {
                let old = staged
                    .get(id)
                    .map(|&(_, size)| size)
                    .or_else(|| self.copies.get(id).map(|copy| image_bytes(&copy.image)))
                    .unwrap_or(0);
                let added = image_bytes(image);
                let next = bytes
                    .checked_sub(old)
                    .and_then(|base| base.checked_add(added))
                    .ok_or(TextureError::OverBudget)?;
                if next > BUDGET_BYTES {
                    return Err(TextureError::OverBudget);
                }
                bytes = next;
                staged.insert(*id, (image.resolution(), added));
                continue;
            };
            let [target_width, target_height] = staged
                .get(id)
                .map(|&(resolution, _)| resolution)
                .or_else(|| self.copies.get(id).map(|copy| copy.image.resolution()))
                .ok_or(TextureError::Missing)?;
            let [width, height] = image.resolution();
            if !fits(x, width, target_width) || !fits(y, height, target_height) {
                return Err(TextureError::OutOfBounds);
            }
        }
        Ok(())
    }

    fn apply(&mut self, id: TextureId, delta: &ImageDelta) {
        let ImageData::Color(image) = &delta.image;
        let Some([x, y]) = delta.pos else {
            let old = self.copies.get(&id).map_or(0, |copy| image_bytes(&copy.image));
            self.bytes = self.bytes - old + image_bytes(image);
            self.copies.insert(id, Stored { image: Arc::clone(image), options: delta.options });
            return;
        };
        let Some(copy) = self.copies.get_mut(&id) else {
            return;
        };
        let [width, height] = image.resolution();
        let [target_width, _] = copy.image.resolution();
        copy.options = delta.options;
        let target = Arc::make_mut(&mut copy.image);
        for row in 0..height {
            let source = &image.pixels()[row * width..][..width];
            let start = (y + row) * target_width + x;
            target.pixels_mut()[start..][..width].copy_from_slice(source);
        }
    }
}

pub fn delta_bytes(delta: &ImageDelta) -> u64 {
    let ImageData::Color(image) = &delta.image;
    image_bytes(image) as u64
}

fn fits(start: usize, extent: usize, limit: usize) -> bool {
    start.checked_add(extent).is_some_and(|end| end <= limit)
}

fn image_bytes(image: &ColorImage) -> usize {
    image.pixels().len() * BYTES_PER_PIXEL
}

#[cfg(test)]
mod tests {
    use egui::Color32;

    use super::*;

    fn image(width: usize, height: usize, color: Color32) -> ImageData {
        ImageData::Color(Arc::new(ColorImage::filled([width, height], color)))
    }

    fn changes(set: Vec<(TextureId, ImageDelta)>, free: Vec<TextureId>) -> TextureChanges {
        TextureChanges { set, free }
    }

    fn pixels(copies: &TextureCopies) -> HashMap<TextureId, Vec<Color32>> {
        copies
            .deltas()
            .map(|(id, delta)| match delta.image {
                ImageData::Color(image) => (id, image.pixels().to_vec()),
            })
            .collect()
    }

    #[test]
    fn partial_changes_and_removals_update_the_copy() {
        let font = TextureId::Managed(0);
        let other = TextureId::Managed(1);
        let options = TextureOptions::LINEAR;
        let mut copies = TextureCopies::default();
        copies
            .record(&changes(
                vec![
                    (font, ImageDelta::full(image(3, 2, Color32::BLACK), options)),
                    (other, ImageDelta::full(image(1, 1, Color32::RED), options)),
                ],
                vec![],
            ))
            .unwrap();
        let partial = ImageDelta::partial([1, 1], image(2, 1, Color32::WHITE), options);
        let update = changes(vec![(font, partial)], vec![other]);
        copies.record(&update).unwrap();
        assert!(pixels(&copies).contains_key(&other));
        copies.free(update.free());

        let (b, w) = (Color32::BLACK, Color32::WHITE);
        assert_eq!(pixels(&copies), HashMap::from([(font, vec![b, b, b, b, w, w])]));
        assert_eq!(copies.bytes, 6 * BYTES_PER_PIXEL);
    }

    #[test]
    fn invalid_changes_are_rejected_atomically() {
        let font = TextureId::Managed(0);
        let extra = TextureId::Managed(1);
        let options = TextureOptions::LINEAR;
        let side = 4097;
        let cases = [
            (
                vec![
                    (extra, ImageDelta::full(image(2, 2, Color32::WHITE), options)),
                    (font, ImageDelta::partial([0, 0], image(1, 1, Color32::RED), options)),
                ],
                TextureError::Missing,
            ),
            (
                vec![
                    (extra, ImageDelta::full(image(2, 2, Color32::WHITE), options)),
                    (font, ImageDelta::partial([3, 0], image(2, 1, Color32::RED), options)),
                ],
                TextureError::OutOfBounds,
            ),
            (
                vec![
                    (extra, ImageDelta::full(image(2, 2, Color32::WHITE), options)),
                    (font, ImageDelta::full(image(side, side, Color32::RED), options)),
                ],
                TextureError::OverBudget,
            ),
        ];
        for (index, (deltas, error)) in cases.into_iter().enumerate() {
            let mut copies = TextureCopies::default();
            if index > 0 {
                let full = ImageDelta::full(image(4, 4, Color32::BLACK), options);
                copies.record(&changes(vec![(font, full)], vec![])).unwrap();
            }
            let before = pixels(&copies);
            let before_bytes = copies.bytes;
            assert_eq!(copies.record(&changes(deltas, vec![])), Err(error));
            assert_eq!(pixels(&copies), before);
            assert_eq!(copies.bytes, before_bytes);
        }
    }
}
