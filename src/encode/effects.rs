//! Crop, clockwise rotation and brightness/contrast/saturation of tightly packed YUV420p frames.
use std::io::{self, Error, ErrorKind};

const MAX_BRIGHTNESS: i32 = 255;
const MAX_PERCENT: u32 = 300;

#[derive(Clone, Copy)]
struct Rect {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
}

/// Validated effect pipeline for one input geometry with a reusable output buffer.
pub(super) struct Effects {
    src: (usize, usize),
    crop: Rect,
    rotate: u32,
    dst: (usize, usize),
    luma_lut: [u8; 256],
    chroma_lut: [u8; 256],
    identity: bool,
    buf: Vec<u8>,
}

fn invalid(msg: &str) -> Error {
    Error::new(ErrorKind::InvalidInput, msg)
}

/// out = round((v - 128) * percent / 100 + 128 + offset), clamped to a byte.
fn lut(percent: u32, offset: i32) -> [u8; 256] {
    std::array::from_fn(|v| {
        let scaled = (v as f64 - 128.0) * f64::from(percent) / 100.0 + 128.0 + f64::from(offset);
        scaled.round().clamp(0.0, 255.0) as u8
    })
}

/// Copies `rect` of one plane (row stride `stride`) into `dst`, rotated clockwise and mapped by `lut`.
fn plane(src: &[u8], stride: usize, rect: Rect, rotate: u32, lut: &[u8; 256], dst: &mut [u8]) {
    let Rect { x, y, w, h } = rect;
    let base = y * stride + x;
    let dw = if rotate.is_multiple_of(180) { w } else { h };
    let mut fill = |at: &dyn Fn(usize, usize) -> usize| {
        for (dy, row) in dst.chunks_exact_mut(dw).enumerate() {
            for (dx, d) in row.iter_mut().enumerate() {
                *d = lut[usize::from(src[at(dx, dy)])];
            }
        }
    };
    match rotate {
        90 => fill(&|dx, dy| base + (h - 1 - dx) * stride + dy),
        180 => fill(&|dx, dy| base + (h - 1 - dy) * stride + (w - 1 - dx)),
        270 => fill(&|dx, dy| base + dx * stride + (w - 1 - dy)),
        _ => fill(&|dx, dy| base + dy * stride + dx),
    }
}

impl Effects {
    /// `src` must be even and non-zero; `crop` is `[x, y, w, h]` in source pixels.
    pub(super) fn new(
        src: (usize, usize),
        crop: Option<[u32; 4]>,
        rotate: u32,
        brightness: i32,
        contrast: u32,
        saturation: u32,
    ) -> io::Result<Self> {
        let (sw, sh) = src;
        if sw == 0 || sh == 0 || sw % 2 != 0 || sh % 2 != 0 {
            return Err(invalid("source dimensions must be even and non-zero"));
        }
        if !matches!(rotate, 0 | 90 | 180 | 270) {
            return Err(invalid("rotate must be 0, 90, 180 or 270"));
        }
        if !(-MAX_BRIGHTNESS..=MAX_BRIGHTNESS).contains(&brightness) {
            return Err(invalid("brightness must be within -255..=255"));
        }
        if contrast > MAX_PERCENT || saturation > MAX_PERCENT {
            return Err(invalid("contrast and saturation must be within 0..=300"));
        }
        let crop = match crop {
            None => Rect {
                x: 0,
                y: 0,
                w: sw,
                h: sh,
            },
            Some(c) => {
                let [x, y, w, h] = c.map(|v| v as usize);
                let is_even = c.iter().all(|v| v % 2 == 0);
                let is_inside =
                    w > 0 && h > 0 && w <= sw.saturating_sub(x) && h <= sh.saturating_sub(y);
                if !is_even || !is_inside {
                    return Err(invalid("crop must be even, non-empty and inside the frame"));
                }
                Rect { x, y, w, h }
            }
        };
        let dst = if rotate.is_multiple_of(180) {
            (crop.w, crop.h)
        } else {
            (crop.h, crop.w)
        };
        let identity = crop.w == sw
            && crop.h == sh
            && rotate == 0
            && brightness == 0
            && contrast == 100
            && saturation == 100;
        Ok(Self {
            src,
            crop,
            rotate,
            dst,
            luma_lut: lut(contrast, brightness),
            chroma_lut: lut(saturation, 0),
            identity,
            buf: if identity {
                Vec::new()
            } else {
                vec![0; dst.0 * dst.1 * 3 / 2]
            },
        })
    }

    /// Output dimensions after crop and rotation.
    pub(super) fn dimensions(&self) -> (usize, usize) {
        self.dst
    }

    /// Returns `frame` untouched for an identity pipeline; otherwise the processed
    /// frame, valid until the next call.
    pub(super) fn apply<'a>(&'a mut self, frame: &'a [u8]) -> io::Result<&'a [u8]> {
        let (sw, sh) = self.src;
        if frame.len() != sw * sh * 3 / 2 {
            return Err(Error::new(ErrorKind::InvalidData, "unexpected frame size"));
        }
        if self.identity {
            return Ok(frame);
        }
        let (s_luma, d_luma) = (sw * sh, self.dst.0 * self.dst.1);
        let (dst_y, dst_c) = self.buf.split_at_mut(d_luma);
        plane(
            &frame[..s_luma],
            sw,
            self.crop,
            self.rotate,
            &self.luma_lut,
            dst_y,
        );
        let half = Rect {
            x: self.crop.x / 2,
            y: self.crop.y / 2,
            w: self.crop.w / 2,
            h: self.crop.h / 2,
        };
        let s_chroma = s_luma / 4;
        for (i, out) in dst_c.chunks_exact_mut(d_luma / 4).enumerate() {
            let src = &frame[s_luma + i * s_chroma..][..s_chroma];
            plane(src, sw / 2, half, self.rotate, &self.chroma_lut, out);
        }
        Ok(&self.buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 4x2 frame: Y = 1..=8, U = [10, 20], V = [30, 40].
    fn frame_4x2() -> Vec<u8> {
        vec![1, 2, 3, 4, 5, 6, 7, 8, 10, 20, 30, 40]
    }

    fn run(rotate: u32) -> (Vec<u8>, (usize, usize)) {
        let mut fx = Effects::new((4, 2), None, rotate, 0, 100, 100).unwrap();
        let frame = frame_4x2();
        let dims = fx.dimensions();
        (fx.apply(&frame).unwrap().to_vec(), dims)
    }

    #[test]
    fn identity_returns_input_without_copy() {
        let mut fx = Effects::new((4, 2), None, 0, 0, 100, 100).unwrap();
        let frame = frame_4x2();
        let out = fx.apply(&frame).unwrap();
        assert!(std::ptr::eq(out.as_ptr(), frame.as_ptr()));
        assert_eq!(out, &frame[..]);
    }

    #[test]
    fn full_frame_crop_is_identity() {
        let mut fx = Effects::new((4, 2), Some([0, 0, 4, 2]), 0, 0, 100, 100).unwrap();
        let frame = frame_4x2();
        assert!(std::ptr::eq(
            fx.apply(&frame).unwrap().as_ptr(),
            frame.as_ptr()
        ));
    }

    #[test]
    fn rotates_90_clockwise() {
        let (out, dims) = run(90);
        assert_eq!(dims, (2, 4));
        assert_eq!(out, [5, 1, 6, 2, 7, 3, 8, 4, 10, 20, 30, 40]);
    }

    #[test]
    fn rotates_180() {
        let (out, dims) = run(180);
        assert_eq!(dims, (4, 2));
        assert_eq!(out, [8, 7, 6, 5, 4, 3, 2, 1, 20, 10, 40, 30]);
    }

    #[test]
    fn rotates_270_clockwise() {
        let (out, dims) = run(270);
        assert_eq!(dims, (2, 4));
        assert_eq!(out, [4, 8, 3, 7, 2, 6, 1, 5, 20, 10, 40, 30]);
    }

    #[test]
    fn rotate_0_with_effects_copies_into_buffer() {
        let mut fx = Effects::new((4, 2), None, 0, 1, 100, 100).unwrap();
        let frame = frame_4x2();
        let out = fx.apply(&frame).unwrap();
        assert_eq!(out, [2, 3, 4, 5, 6, 7, 8, 9, 10, 20, 30, 40]);
    }

    #[test]
    fn crops_all_planes() {
        let frame: Vec<u8> = (0..16).chain(100..104).chain(200..204).collect();
        let mut fx = Effects::new((4, 4), Some([2, 0, 2, 2]), 0, 0, 100, 100).unwrap();
        assert_eq!(fx.dimensions(), (2, 2));
        assert_eq!(fx.apply(&frame).unwrap(), [2, 3, 6, 7, 101, 201]);
    }

    #[test]
    fn crop_is_applied_before_rotation() {
        let frame: Vec<u8> = (0..16).chain(100..104).chain(200..204).collect();
        let mut fx = Effects::new((4, 4), Some([0, 2, 4, 2]), 90, 0, 100, 100).unwrap();
        assert_eq!(fx.dimensions(), (2, 4));
        let out = fx.apply(&frame).unwrap();
        assert_eq!(out, [12, 8, 13, 9, 14, 10, 15, 11, 102, 103, 202, 203]);
    }

    #[test]
    fn reuses_output_buffer_between_frames() {
        let mut fx = Effects::new((4, 2), None, 90, 0, 100, 100).unwrap();
        let frame = frame_4x2();
        let first = fx.apply(&frame).unwrap().as_ptr() as usize;
        let second = fx.apply(&frame).unwrap().as_ptr() as usize;
        assert_eq!(first, second);
    }

    #[test]
    fn contrast_and_brightness_map_luma_only_with_clamping() {
        let frame = [0, 128, 138, 200, 100, 150];
        let mut fx = Effects::new((2, 2), None, 0, 0, 200, 100).unwrap();
        assert_eq!(fx.apply(&frame).unwrap(), [0, 128, 148, 255, 100, 150]);
        let mut fx = Effects::new((2, 2), None, 0, -255, 100, 100).unwrap();
        assert_eq!(fx.apply(&frame).unwrap(), [0, 0, 0, 0, 100, 150]);
    }

    #[test]
    fn saturation_scales_chroma_only() {
        let frame = [9, 9, 9, 9, 100, 200];
        let mut fx = Effects::new((2, 2), None, 0, 0, 100, 0).unwrap();
        assert_eq!(fx.apply(&frame).unwrap(), [9, 9, 9, 9, 128, 128]);
        let mut fx = Effects::new((2, 2), None, 0, 0, 100, 150).unwrap();
        assert_eq!(fx.apply(&frame).unwrap(), [9, 9, 9, 9, 86, 236]);
    }

    #[test]
    fn rejects_invalid_crop() {
        let bad: [[u32; 4]; 6] = [
            [1, 0, 2, 2],
            [0, 0, 3, 2],
            [0, 0, 0, 2],
            [2, 0, 4, 2],
            [0, 2, 2, 2],
            [0, 0, 4, 4],
        ];
        for crop in bad {
            let err = Effects::new((4, 2), Some(crop), 0, 0, 100, 100).err();
            assert_eq!(
                err.map(|e| e.kind()),
                Some(ErrorKind::InvalidInput),
                "{crop:?}"
            );
        }
        assert!(Effects::new((4, 2), Some([2, 0, 2, 2]), 0, 0, 100, 100).is_ok());
    }

    #[test]
    fn rejects_out_of_range_parameters() {
        let cases = [
            Effects::new((4, 2), None, 45, 0, 100, 100),
            Effects::new((4, 2), None, 360, 0, 100, 100),
            Effects::new((4, 2), None, 0, 256, 100, 100),
            Effects::new((4, 2), None, 0, -256, 100, 100),
            Effects::new((4, 2), None, 0, 0, 301, 100),
            Effects::new((4, 2), None, 0, 0, 100, 301),
            Effects::new((3, 2), None, 0, 0, 100, 100),
            Effects::new((0, 2), None, 0, 0, 100, 100),
        ];
        for case in cases {
            assert_eq!(case.err().map(|e| e.kind()), Some(ErrorKind::InvalidInput));
        }
    }

    #[test]
    fn rejects_wrong_frame_size() {
        let mut fx = Effects::new((4, 2), None, 0, 0, 100, 100).unwrap();
        let err = fx.apply(&[0; 11]).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidData);
    }
}
