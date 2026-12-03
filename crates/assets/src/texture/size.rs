use super::{BLOCK, MAX_SIDE};

pub(crate) fn level0_size(width: u32, height: u32) -> (u32, u32) {
    let max_side = width.max(height);
    let (scaled_w, scaled_h) = if max_side > MAX_SIDE {
        let scale = f64::from(MAX_SIDE) / f64::from(max_side);
        let w = (f64::from(width) * scale).round().max(1.0) as u32;
        let h = (f64::from(height) * scale).round().max(1.0) as u32;
        (w, h)
    } else {
        (width, height)
    };
    (round_up_block(scaled_w), round_up_block(scaled_h))
}

pub(super) fn valid_level0_side(side: u32) -> bool {
    side > 0 && side <= MAX_SIDE && side.is_multiple_of(BLOCK)
}

pub(super) fn mip_sizes(width: u32, height: u32) -> Vec<(u32, u32)> {
    let (mut w, mut h) = level0_size(width, height);
    let mut levels = Vec::new();
    loop {
        levels.push((w, h));
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    levels
}

fn round_up_block(n: u32) -> u32 {
    n.div_ceil(BLOCK) * BLOCK
}

#[cfg(test)]
mod tests {
    use super::mip_sizes;

    #[test]
    fn level_sizes_follow_size_rule() {
        let cases = [
            ((4096, 4096), (2048, 2048), 12),
            ((4096, 1024), (2048, 512), 12),
            ((1000, 600), (1000, 600), 10),
            ((3, 5), (4, 8), 4),
            ((1, 1), (4, 4), 3),
        ];
        for ((src_w, src_h), expected_l0, expected_count) in cases {
            let levels = mip_sizes(src_w, src_h);
            assert_eq!(levels[0], expected_l0);
            assert_eq!(levels.len(), expected_count);
            assert_eq!(levels.last().copied(), Some((1, 1)));
        }
    }
}
