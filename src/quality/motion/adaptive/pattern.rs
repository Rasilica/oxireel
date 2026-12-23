#[derive(Clone, Copy, Default)]
pub(super) struct MotionHint {
    pub(super) discount: i32,
    pub(super) pattern: Pattern,
}

impl MotionHint {
    pub(super) fn measure(first: &[u8], next: &[u8], width: usize, preset: super::Preset) -> Self {
        // Preserve the key QP schedule for all presets. Only lean needs block matching.
        let samples = first.iter().zip(next).step_by(17);
        let count = samples.len() as u64;
        let sad: u64 = samples.map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        let discount = if sad <= 2 * count {
            6
        } else if sad >= 16 * count {
            2
        } else {
            4
        };
        Self {
            discount,
            pattern: if preset == super::Preset::Lean {
                Pattern::measure(first, next, width)
            } else {
                Pattern::Still
            },
        }
    }
}

/// Sparse classification of the first two packed luma frames in a GOP.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Pattern {
    #[default]
    Still,
    Local,
    Pan,
    Busy,
}

const SHIFTS: [(isize, isize); 16] = [
    (1, 0),
    (-1, 0),
    (2, 0),
    (-2, 0),
    (4, 0),
    (-4, 0),
    (8, 0),
    (-8, 0),
    (0, 1),
    (0, -1),
    (0, 2),
    (0, -2),
    (0, 4),
    (0, -4),
    (0, 8),
    (0, -8),
];

impl Pattern {
    pub(super) fn measure(first: &[u8], next: &[u8], width: usize) -> Self {
        // Eight pixels of padding allow all candidate shifts without edge checks.
        if width < 20 || first.len() != next.len() || !first.len().is_multiple_of(width) {
            return Self::Still;
        }
        let height = first.len() / width;
        if height < 20 {
            return Self::Still;
        }
        let columns = (width - 19).min(32);
        let rows = (height - 19).min(16);
        let mut votes = [0usize; SHIFTS.len()];
        let mut active = 0usize;
        let mut total_sad = 0usize;
        for row in 0..rows {
            let y = 8 + (height - 19) * row / rows;
            for col in 0..columns {
                let x = 8 + (width - 19) * col / columns;
                let zero = sad(first, next, width, x, y, 0, 0);
                total_sad += zero;
                if zero < 128 {
                    continue;
                }
                active += 1;
                for (i, &(dx, dy)) in SHIFTS.iter().enumerate() {
                    let shifted = sad(first, next, width, x, y, dx, dy);
                    if shifted * 5 <= zero * 3 {
                        votes[i] += 1;
                    }
                }
            }
        }
        let blocks = columns * rows;
        if total_sad < blocks * 16 * 4 || active == 0 {
            Self::Still
        } else if active * 100 < blocks * 35 {
            Self::Local
        } else if votes.iter().any(|&count| count * 100 >= active * 65) {
            Self::Pan
        } else {
            Self::Busy
        }
    }
}

fn sad(first: &[u8], next: &[u8], width: usize, x: usize, y: usize, dx: isize, dy: isize) -> usize {
    let shifted_x = x.checked_add_signed(dx).unwrap();
    let shifted_y = y.checked_add_signed(dy).unwrap();
    let mut sum = 0;
    for row in 0..4 {
        let a = (y + row) * width + x;
        let b = (shifted_y + row) * width + shifted_x;
        for col in 0..4 {
            sum += first[a + col].abs_diff(next[b + col]) as usize;
        }
    }
    sum
}

#[cfg(test)]
mod tests {
    use super::Pattern;

    const W: usize = 128;
    const H: usize = 96;

    fn texture() -> Vec<u8> {
        (0..W * H)
            .map(|i| {
                let x = (i % W) as u32;
                let y = (i / W) as u32;
                ((x.wrapping_mul(73) ^ y.wrapping_mul(151) ^ x.wrapping_mul(y).wrapping_mul(19))
                    & 255) as u8
            })
            .collect()
    }

    #[test]
    fn stationary_and_insignificant() {
        let first = texture();
        assert_eq!(Pattern::measure(&first, &first, W), Pattern::Still);
        let next: Vec<_> = first.iter().map(|v| v.saturating_add(1)).collect();
        assert_eq!(Pattern::measure(&first, &next, W), Pattern::Still);
    }

    #[test]
    fn local_box_differs_from_equal_mad_widespread_change() {
        let first = vec![100; W * H];
        let mut local = first.clone();
        for y in 32..64 {
            for x in 48..80 {
                local[y * W + x] = 196;
            }
        }
        let broad = vec![108; W * H];
        assert_eq!(Pattern::measure(&first, &local, W), Pattern::Local);
        assert_eq!(Pattern::measure(&first, &broad, W), Pattern::Busy);
    }

    #[test]
    fn horizontal_and_vertical_pans_both_directions() {
        let first = texture();
        for (dx, dy) in [(4isize, 0isize), (-4, 0), (0, 4), (0, -4)] {
            let mut next = vec![0; W * H];
            for y in 0..H {
                for x in 0..W {
                    let sx = x as isize - dx;
                    let sy = y as isize - dy;
                    if sx >= 0 && sx < W as isize && sy >= 0 && sy < H as isize {
                        next[y * W + x] = first[sy as usize * W + sx as usize];
                    }
                }
            }
            assert_eq!(Pattern::measure(&first, &next, W), Pattern::Pan);
        }
    }

    #[test]
    fn decorrelated_is_busy() {
        let first = texture();
        let next: Vec<_> = (0..W * H)
            .map(|i| {
                let n = (i as u32)
                    .wrapping_mul(1_664_525)
                    .wrapping_add(1_013_904_223);
                (n >> 16) as u8
            })
            .collect();
        assert_eq!(Pattern::measure(&first, &next, W), Pattern::Busy);
    }

    #[test]
    fn narrow_grid_does_not_repeat_the_first_column() {
        let first = [100; 21 * 20];
        let mut next = first;
        for y in 8..12 {
            next[y * 21 + 12] = 196;
        }
        // Only the second legal origin includes column 12.
        assert_ne!(Pattern::measure(&first, &next, 21), Pattern::Still);
    }

    #[test]
    fn tiny_and_malformed_are_safe() {
        assert_eq!(Pattern::measure(&[], &[], 0), Pattern::Still);
        assert_eq!(Pattern::measure(&[1], &[2], 1), Pattern::Still);
        assert_eq!(Pattern::measure(&[1; 9], &[2; 8], 3), Pattern::Still);
        assert_eq!(Pattern::measure(&[1; 9], &[2; 9], 4), Pattern::Still);
        assert_eq!(Pattern::measure(&[1], &[2], usize::MAX), Pattern::Still);
    }
}
