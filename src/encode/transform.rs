//! Nearest-neighbor resize and horizontal flip of tightly packed YUV420p frames.
use std::io::{self, Error, ErrorKind};

/// Precomputed column maps and a reusable output buffer for one geometry.
pub(super) struct Transform {
    src: (usize, usize),
    dst: (usize, usize),
    luma_cols: Vec<usize>,
    chroma_cols: Vec<usize>,
    buf: Vec<u8>,
}

/// Source column for each output column: floor(x * src / dst), with the
/// flip applied to the resized row, so it is folded into the output index.
fn columns(src: usize, dst: usize, flip: bool) -> Vec<usize> {
    (0..dst)
        .map(|x| (if flip { dst - 1 - x } else { x }) * src / dst)
        .collect()
}

fn resize_plane(
    src: &[u8],
    src_dim: (usize, usize),
    dst: &mut [u8],
    dst_dim: (usize, usize),
    cols: &[usize],
) {
    let (sw, _) = src_dim;
    let (dw, dh) = dst_dim;
    for (y, out) in dst.chunks_exact_mut(dw).enumerate() {
        let row = &src[(y * src_dim.1 / dh) * sw..][..sw];
        for (d, &sx) in out.iter_mut().zip(cols) {
            *d = row[sx];
        }
    }
}

impl Transform {
    /// Dimensions must be even and non-zero.
    pub(super) fn new(src: (usize, usize), dst: (usize, usize), flip: bool) -> Self {
        let identity = src == dst && !flip;
        Self {
            src,
            dst,
            luma_cols: if identity {
                Vec::new()
            } else {
                columns(src.0, dst.0, flip)
            },
            chroma_cols: if identity {
                Vec::new()
            } else {
                columns(src.0 / 2, dst.0 / 2, flip)
            },
            buf: if identity {
                Vec::new()
            } else {
                vec![0; dst.0 * dst.1 * 3 / 2]
            },
        }
    }

    /// Returns `frame` untouched for an identity transform; otherwise the
    /// transformed frame, valid until the next call.
    pub(super) fn apply<'a>(&'a mut self, frame: &'a [u8]) -> io::Result<&'a [u8]> {
        let (sw, sh) = self.src;
        if frame.len() != sw * sh * 3 / 2 {
            return Err(Error::new(ErrorKind::InvalidData, "unexpected frame size"));
        }
        if self.luma_cols.is_empty() {
            return Ok(frame);
        }
        let (dw, dh) = self.dst;
        let (s_luma, d_luma) = (sw * sh, dw * dh);
        let (s_chroma, d_chroma) = (s_luma / 4, d_luma / 4);
        let (dst_y, dst_c) = self.buf.split_at_mut(d_luma);
        resize_plane(&frame[..s_luma], (sw, sh), dst_y, (dw, dh), &self.luma_cols);
        for (plane, out) in dst_c.chunks_exact_mut(d_chroma).enumerate() {
            let start = s_luma + plane * s_chroma;
            let src = &frame[start..start + s_chroma];
            resize_plane(
                src,
                (sw / 2, sh / 2),
                out,
                (dw / 2, dh / 2),
                &self.chroma_cols,
            );
        }
        Ok(&self.buf)
    }
}

#[cfg(test)]
mod tests {
    use super::Transform;

    /// Frame with Y rows of `0..w` repeated, U = 100 + column, V = 200 + column.
    fn frame(w: usize, h: usize) -> Vec<u8> {
        let mut data = Vec::new();
        for _ in 0..h {
            data.extend((0..w).map(|x| x as u8));
        }
        for base in [100, 200] {
            for _ in 0..h / 2 {
                data.extend((0..w / 2).map(|x| base + x as u8));
            }
        }
        data
    }

    #[test]
    fn identity_returns_input_without_copy() {
        let input = frame(4, 2);
        let mut t = Transform::new((4, 2), (4, 2), false);
        let out = t.apply(&input).unwrap();
        assert!(std::ptr::eq(out, &input[..]));
    }

    #[test]
    fn rejects_wrong_frame_length() {
        let mut t = Transform::new((4, 2), (4, 2), false);
        assert!(t.apply(&[0; 11]).is_err());
    }

    #[test]
    fn flip_without_resize_mirrors_every_plane() {
        let input = frame(4, 2);
        let mut t = Transform::new((4, 2), (4, 2), true);
        let out = t.apply(&input).unwrap();
        assert_eq!(&out[..8], [3, 2, 1, 0, 3, 2, 1, 0]);
        assert_eq!(&out[8..10], [101, 100]);
        assert_eq!(&out[10..12], [201, 200]);
    }

    #[test]
    fn upscale_and_downscale_use_floor_mapping() {
        let mut up = Transform::new((4, 2), (6, 4), false);
        let out = up.apply(&frame(4, 2)).unwrap().to_vec();
        assert_eq!(out.len(), 6 * 4 * 3 / 2);
        assert_eq!(&out[..6], [0, 0, 1, 2, 2, 3]);
        assert_eq!(&out[18..24], [0, 0, 1, 2, 2, 3]);
        let mut down = Transform::new((6, 4), (2, 2), false);
        let input = frame(6, 4);
        let out = down.apply(&input).unwrap();
        assert_eq!(&out[..4], [0, 3, 0, 3]);
        assert_eq!(&out[4..5], [100]);
        assert_eq!(&out[5..6], [200]);
    }

    #[test]
    fn flip_applies_after_resize() {
        let mut t = Transform::new((4, 2), (6, 2), true);
        let input = frame(4, 2);
        let out = t.apply(&input).unwrap();
        // Resize gives [0,0,1,2,2,3]; flipping that gives [3,2,2,1,0,0].
        assert_eq!(&out[..6], [3, 2, 2, 1, 0, 0]);
        assert_eq!(&out[12..15], [101, 100, 100]);
    }

    #[test]
    fn buffer_is_reused_across_frames() {
        let mut t = Transform::new((4, 2), (2, 2), false);
        let a = t.apply(&frame(4, 2)).unwrap().as_ptr();
        let b = t.apply(&frame(4, 2)).unwrap().as_ptr();
        assert_eq!(a, b);
    }
}
