//! Reusable, centered planar YUV420p resampling.
use std::io::{self, Error, ErrorKind};

#[derive(Clone, Copy)]
struct Tap {
    indices: [usize; 4],
    weights: [f64; 4],
}

fn taps(src: usize, dst: usize, cubic: bool, flip: bool) -> Vec<Tap> {
    (0..dst)
        .map(|out| {
            let out = if flip { dst - 1 - out } else { out };
            let position = (out as f64 + 0.5) * src as f64 / dst as f64 - 0.5;
            let base = position.floor() as isize;
            let t = position - base as f64;
            let clamp = |index: isize| index.clamp(0, src as isize - 1) as usize;
            if cubic {
                let t2 = t * t;
                let t3 = t2 * t;
                Tap {
                    indices: [
                        clamp(base - 1),
                        clamp(base),
                        clamp(base + 1),
                        clamp(base + 2),
                    ],
                    weights: [
                        -0.5 * t + t2 - 0.5 * t3,
                        1.0 - 2.5 * t2 + 1.5 * t3,
                        0.5 * t + 2.0 * t2 - 1.5 * t3,
                        -0.5 * t2 + 0.5 * t3,
                    ],
                }
            } else {
                Tap {
                    indices: [clamp(base), clamp(base + 1), 0, 0],
                    weights: [1.0 - t, t, 0.0, 0.0],
                }
            }
        })
        .collect()
}

struct Plane {
    src_width: usize,
    dst_width: usize,
    horizontal: Vec<Tap>,
    vertical: Vec<Tap>,
    count: usize,
}

impl Plane {
    fn new(src: (usize, usize), dst: (usize, usize), flip: bool, cubic: bool) -> Self {
        Self {
            src_width: src.0,
            dst_width: dst.0,
            horizontal: taps(src.0, dst.0, cubic, flip),
            vertical: taps(src.1, dst.1, cubic, false),
            count: if cubic { 4 } else { 2 },
        }
    }

    fn rows(&self, input: &[u8], output: &mut [u8], first_row: usize) {
        for (row, pixels) in output.chunks_mut(self.dst_width).enumerate() {
            let y = &self.vertical[first_row + row];
            for (pixel, x) in pixels.iter_mut().zip(&self.horizontal) {
                let mut value = 0.0;
                for j in 0..self.count {
                    let mut horizontal = 0.0;
                    for i in 0..self.count {
                        horizontal += input[y.indices[j] * self.src_width + x.indices[i]] as f64
                            * x.weights[i];
                    }
                    value += horizontal * y.weights[j];
                }
                *pixel = value.round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    fn apply(&self, input: &[u8], output: &mut [u8], threads: usize) -> io::Result<()> {
        // Spawning workers costs more than the work on small planes.
        if threads == 1 || output.len() < 65_536 {
            self.rows(input, output, 0);
            return Ok(());
        }
        let rows_per_chunk = self.vertical.len().div_ceil(threads);
        let chunk_len = rows_per_chunk * self.dst_width;
        let (first, rest) = output.split_at_mut(chunk_len);
        std::thread::scope(|scope| {
            for (i, chunk) in rest.chunks_mut(chunk_len).enumerate() {
                std::thread::Builder::new().spawn_scoped(scope, move || {
                    self.rows(input, chunk, (i + 1) * rows_per_chunk)
                })?;
            }
            self.rows(input, first, 0);
            Ok(())
        })
    }
}

/// Dimensions must be positive and even, and fit in memory. Threads must be 1..=8.
pub(super) struct Resampler {
    src_len: usize,
    src_y_len: usize,
    dst_y_len: usize,
    luma: Plane,
    chroma: Plane,
    output: Vec<u8>,
    threads: usize,
}

impl Resampler {
    pub(super) fn new(
        src: (usize, usize),
        dst: (usize, usize),
        flip: bool,
        cubic: bool,
        threads: usize,
    ) -> Self {
        let src_y_len = src.0 * src.1;
        let dst_y_len = dst.0 * dst.1;
        Self {
            src_len: src_y_len + src_y_len / 2,
            src_y_len,
            dst_y_len,
            luma: Plane::new(src, dst, flip, cubic),
            chroma: Plane::new((src.0 / 2, src.1 / 2), (dst.0 / 2, dst.1 / 2), flip, cubic),
            output: vec![0; dst_y_len + dst_y_len / 2],
            threads,
        }
    }

    pub(super) fn apply<'a>(&'a mut self, frame: &[u8]) -> io::Result<&'a [u8]> {
        if frame.len() != self.src_len {
            return Err(Error::new(ErrorKind::InvalidData, "unexpected frame size"));
        }
        let (y, chroma) = frame.split_at(self.src_y_len);
        let (u, v) = chroma.split_at(self.src_y_len / 4);
        let (out_y, chroma) = self.output.split_at_mut(self.dst_y_len);
        let (out_u, out_v) = chroma.split_at_mut(self.dst_y_len / 4);
        self.luma.apply(y, out_y, self.threads)?;
        self.chroma.apply(u, out_u, self.threads)?;
        self.chroma.apply(v, out_v, self.threads)?;
        Ok(&self.output)
    }
}

#[cfg(test)]
mod tests {
    use super::Resampler;
    use std::io::ErrorKind;

    #[test]
    fn centered_bilinear_and_flip_apply_to_each_plane() {
        // Y is 2x2; U and V are each 1x1.
        let input = [0, 100, 0, 100, 30, 220];
        let mut normal = Resampler::new((2, 2), (4, 2), false, false, 1);
        assert_eq!(
            normal.apply(&input).unwrap(),
            [0, 25, 75, 100, 0, 25, 75, 100, 30, 30, 220, 220]
        );
        let mut flipped = Resampler::new((2, 2), (4, 2), true, false, 1);
        assert_eq!(
            flipped.apply(&input).unwrap(),
            [100, 75, 25, 0, 100, 75, 25, 0, 30, 30, 220, 220]
        );
    }

    #[test]
    fn resamples_and_flips_chroma_with_independent_plane_geometry() {
        let mut input = vec![90; 16];
        input.extend([0, 100, 200, 240]);
        input.extend([240, 200, 100, 0]);
        let mut resize = Resampler::new((4, 4), (8, 4), true, false, 1);
        let output = resize.apply(&input).unwrap();
        assert!(output[..32].iter().all(|&value| value == 90));
        assert_eq!(&output[32..40], &[100, 75, 25, 0, 240, 230, 210, 200]);
        assert_eq!(&output[40..48], &[200, 210, 230, 240, 0, 25, 75, 100]);
    }

    #[test]
    fn centered_downscale_averages_both_axes() {
        let input = [
            0, 20, 40, 60, 40, 60, 80, 100, 80, 100, 120, 140, 120, 140, 160, 180, 0, 40, 80, 120,
            40, 80, 120, 160,
        ];
        let mut resize = Resampler::new((4, 4), (2, 2), false, false, 1);
        assert_eq!(resize.apply(&input).unwrap(), [30, 70, 110, 150, 60, 100]);
    }

    #[test]
    fn catmull_rom_clamps_edges_and_overshoot() {
        let input = [0, 100, 0, 100, 30, 220];
        let mut resize = Resampler::new((2, 2), (4, 2), false, true, 1);
        assert_eq!(
            resize.apply(&input).unwrap(),
            // At x=1.25 the replicated edge gives 100 * (1 + 9/128).
            [0, 20, 80, 107, 0, 20, 80, 107, 30, 30, 220, 220]
        );
        let mut resize = Resampler::new((4, 2), (8, 2), false, true, 1);
        let output = resize
            .apply(&[0, 0, 255, 255, 0, 0, 255, 255, 80, 80, 170, 170])
            .unwrap();
        assert_eq!(&output[..8], &[0, 0, 0, 52, 203, 255, 255, 255]);
    }

    #[test]
    fn rejects_wrong_frame_length_and_reuses_buffer() {
        let mut resize = Resampler::new((2, 2), (4, 2), false, false, 1);
        for len in [0, 5, 7] {
            assert_eq!(
                resize.apply(&vec![0; len]).unwrap_err().kind(),
                ErrorKind::InvalidData
            );
        }
        assert_eq!(
            resize.apply(&[10, 10, 10, 10, 20, 30]).unwrap(),
            &[10, 10, 10, 10, 10, 10, 10, 10, 20, 20, 30, 30]
        );
        assert_eq!(
            resize.apply(&[40, 40, 40, 40, 50, 60]).unwrap(),
            &[40, 40, 40, 40, 40, 40, 40, 40, 50, 50, 60, 60]
        );
    }

    #[test]
    fn threads_match_serial_for_large_frames() {
        let src = (320, 240);
        let dst = (512, 512);
        let input: Vec<u8> = (0..src.0 * src.1 * 3 / 2)
            .map(|i| ((i * 37 + i / 11) % 256) as u8)
            .collect();
        for cubic in [false, true] {
            for flip in [false, true] {
                let expected = Resampler::new(src, dst, flip, cubic, 1)
                    .apply(&input)
                    .unwrap()
                    .to_vec();
                for threads in [2, 3, 8] {
                    assert_eq!(
                        Resampler::new(src, dst, flip, cubic, threads)
                            .apply(&input)
                            .unwrap(),
                        expected
                    );
                }
            }
        }
    }
}
