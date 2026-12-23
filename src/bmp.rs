//! Reading, transforming, and writing uncompressed 24-bit BMP images.
use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom, Write};

const MAX_PIXELS: u64 = 16_777_216;

/// A BMP image stored as RGB pixels in top-to-bottom, left-to-right order.
#[derive(Clone, Debug)]
pub struct Image {
    width: u32,
    height: u32,
    pixels: Vec<[u8; 3]>,
}

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, message)
}

fn dimensions(width: u32, height: u32) -> Option<usize> {
    let pixels = u64::from(width) * u64::from(height);
    if width == 0 || height == 0 || pixels > MAX_PIXELS {
        return None;
    }
    usize::try_from(pixels).ok()
}

fn u16_at(header: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([header[offset], header[offset + 1]])
}

fn u32_at(header: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(header[offset..offset + 4].try_into().unwrap())
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn invert_simd(bytes: &mut [u8]) {
    use std::arch::x86_64::{
        __m128i, _mm_loadu_si128, _mm_set1_epi8, _mm_storeu_si128, _mm_xor_si128,
    };
    let (chunks, tail) = bytes.as_chunks_mut::<16>();
    for chunk in chunks {
        // SAFETY: each chunk has 16 writable bytes; unaligned loads and stores are used.
        unsafe {
            let ptr = chunk.as_mut_ptr().cast::<__m128i>();
            let value = _mm_loadu_si128(ptr);
            _mm_storeu_si128(ptr, _mm_xor_si128(value, _mm_set1_epi8(-1)));
        }
    }
    for byte in tail {
        *byte = !*byte;
    }
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
unsafe fn invert_simd(bytes: &mut [u8]) {
    use std::arch::aarch64::{vld1q_u8, vmvnq_u8, vst1q_u8};
    let (chunks, tail) = bytes.as_chunks_mut::<16>();
    for chunk in chunks {
        // SAFETY: each chunk has 16 writable bytes and NEON supports unaligned access.
        unsafe {
            let ptr = chunk.as_mut_ptr();
            vst1q_u8(ptr, vmvnq_u8(vld1q_u8(ptr)));
        }
    }
    for byte in tail {
        *byte = !*byte;
    }
}

pub(crate) fn invert_bytes(bytes: &mut [u8]) {
    #[cfg(target_arch = "x86_64")]
    {
        // SAFETY: SSE2 is guaranteed on x86_64, and the function handles all slice lengths.
        unsafe { invert_simd(bytes) };
    }
    #[cfg(target_arch = "aarch64")]
    {
        if std::arch::is_aarch64_feature_detected!("neon") {
            // SAFETY: NEON was detected and the function handles all slice lengths.
            unsafe { invert_simd(bytes) };
        } else {
            for byte in bytes {
                *byte = !*byte;
            }
        }
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    for byte in bytes {
        *byte = !*byte;
    }
}

impl Image {
    /// Reads a 24-bit, uncompressed BITMAPINFOHEADER BMP from the start of input.
    pub fn read(mut input: impl Read + Seek) -> io::Result<Self> {
        let length = input.seek(SeekFrom::End(0))?;
        input.seek(SeekFrom::Start(0))?;
        let mut header = [0u8; 54];
        input.read_exact(&mut header)?;
        if &header[..2] != b"BM" || u32_at(&header, 6) != 0 || u32_at(&header, 14) != 40 {
            return Err(invalid("expected BMP with BITMAPINFOHEADER"));
        }
        if u16_at(&header, 26) != 1 || u16_at(&header, 28) != 24 || u32_at(&header, 30) != 0 {
            return Err(invalid("expected uncompressed 24-bit BMP"));
        }
        let signed_width = i32::from_le_bytes(header[18..22].try_into().unwrap());
        let signed_height = i32::from_le_bytes(header[22..26].try_into().unwrap());
        if signed_width <= 0 || signed_height == i32::MIN {
            return Err(invalid("invalid BMP dimensions"));
        }
        let width = signed_width as u32;
        let height = signed_height.unsigned_abs();
        let count = dimensions(width, height).ok_or_else(|| invalid("invalid BMP dimensions"))?;
        let row_size = (u64::from(width) * 3 + 3) & !3;
        let image_size = row_size * u64::from(height);
        let offset = u64::from(u32_at(&header, 10));
        let file_size = u64::from(u32_at(&header, 2));
        let declared_image_size = u64::from(u32_at(&header, 34));
        if offset < 54
            || offset + image_size > file_size
            || file_size > length
            || (declared_image_size != 0 && declared_image_size != image_size)
        {
            return Err(invalid("invalid or truncated BMP size"));
        }
        input.seek(SeekFrom::Start(offset))?;
        let mut pixels = vec![[0; 3]; count];
        let mut row = vec![0; row_size as usize];
        for file_y in 0..height {
            input.read_exact(&mut row)?;
            let y = if signed_height < 0 {
                file_y
            } else {
                height - 1 - file_y
            };
            let start = y as usize * width as usize;
            for x in 0..width as usize {
                let bgr = &row[x * 3..x * 3 + 3];
                pixels[start + x] = [bgr[2], bgr[1], bgr[0]];
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Resizes with nearest-neighbor sampling, rounding source coordinates down.
    pub fn resize(&self, width: u32, height: u32) -> io::Result<Self> {
        let count = dimensions(width, height)
            .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "invalid image dimensions"))?;
        let mut pixels = Vec::with_capacity(count);
        for y in 0..height {
            let source_y = (u64::from(y) * u64::from(self.height) / u64::from(height)) as usize;
            for x in 0..width {
                let source_x = (u64::from(x) * u64::from(self.width) / u64::from(width)) as usize;
                pixels.push(self.pixels[source_y * self.width as usize + source_x]);
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Converts each pixel to rounded integer luminance.
    pub fn grayscale(&self) -> Self {
        let pixels = self
            .pixels
            .iter()
            .map(|&[r, g, b]| {
                let gray = ((299 * u32::from(r) + 587 * u32::from(g) + 114 * u32::from(b) + 500)
                    / 1000) as u8;
                [gray; 3]
            })
            .collect();
        Self {
            width: self.width,
            height: self.height,
            pixels,
        }
    }

    /// Inverts all RGB channels without changing the source image.
    pub fn invert(&self) -> Self {
        let mut image = self.clone();
        invert_bytes(image.pixels.as_mut_slice().as_flattened_mut());
        image
    }

    /// Inverts all RGB channels using the GPU.
    pub fn invert_gpu(&self) -> io::Result<Self> {
        let mut image = self.clone();
        crate::gpu::invert(image.pixels.as_mut_slice().as_flattened_mut())?;
        Ok(image)
    }

    /// Writes a canonical bottom-up 24-bit BMP with zero row padding.
    pub fn write(&self, mut output: impl Write) -> io::Result<()> {
        let row_size = (u64::from(self.width) * 3 + 3) & !3;
        let image_size = (row_size * u64::from(self.height)) as u32;
        let mut header = [0u8; 54];
        header[..2].copy_from_slice(b"BM");
        header[2..6].copy_from_slice(&(54 + image_size).to_le_bytes());
        header[10..14].copy_from_slice(&54u32.to_le_bytes());
        header[14..18].copy_from_slice(&40u32.to_le_bytes());
        header[18..22].copy_from_slice(&self.width.to_le_bytes());
        header[22..26].copy_from_slice(&self.height.to_le_bytes());
        header[26..28].copy_from_slice(&1u16.to_le_bytes());
        header[28..30].copy_from_slice(&24u16.to_le_bytes());
        header[34..38].copy_from_slice(&image_size.to_le_bytes());
        output.write_all(&header)?;
        let padding = [0u8; 3];
        let padding_len = row_size as usize - self.width as usize * 3;
        for y in (0..self.height as usize).rev() {
            let start = y * self.width as usize;
            for &[r, g, b] in &self.pixels[start..start + self.width as usize] {
                output.write_all(&[b, g, r])?;
            }
            output.write_all(&padding[..padding_len])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn fixture(top_down: bool) -> Vec<u8> {
        let mut data = vec![0; 70];
        data[0..2].copy_from_slice(b"BM");
        data[2..6].copy_from_slice(&70u32.to_le_bytes());
        data[10..14].copy_from_slice(&54u32.to_le_bytes());
        data[14..18].copy_from_slice(&40u32.to_le_bytes());
        data[18..22].copy_from_slice(&2i32.to_le_bytes());
        let height = if top_down { -2i32 } else { 2i32 };
        data[22..26].copy_from_slice(&height.to_le_bytes());
        data[26..28].copy_from_slice(&1u16.to_le_bytes());
        data[28..30].copy_from_slice(&24u16.to_le_bytes());
        data[34..38].copy_from_slice(&16u32.to_le_bytes());
        let top = [0, 0, 255, 0, 255, 0, 0, 0];
        let bottom = [255, 0, 0, 255, 255, 255, 0, 0];
        data[54..62].copy_from_slice(if top_down { &top } else { &bottom });
        data[62..70].copy_from_slice(if top_down { &bottom } else { &top });
        data
    }

    #[test]
    fn reads_both_orientations_and_writes_canonical_bmp() {
        let expected = vec![[255, 0, 0], [0, 255, 0], [0, 0, 255], [255, 255, 255]];
        for top_down in [false, true] {
            let image = Image::read(Cursor::new(fixture(top_down))).unwrap();
            assert_eq!((image.width, image.height), (2, 2));
            assert_eq!(image.pixels, expected);
            let mut output = Vec::new();
            image.write(&mut output).unwrap();
            assert_eq!(output, fixture(false));
        }
    }

    #[test]
    fn grayscale_rounds_and_preserves_original() {
        let image = Image::read(Cursor::new(fixture(false))).unwrap();
        let gray = image.grayscale();
        assert_eq!(gray.pixels, vec![[76; 3], [150; 3], [29; 3], [255; 3]]);
        assert_eq!(image.pixels[0], [255, 0, 0]);
    }

    #[test]
    fn invert_matches_scalar_for_many_lengths_and_preserves_source() {
        for len in 0..=257 {
            let pixels: Vec<[u8; 3]> = (0..len)
                .map(|i| [(i * 37) as u8, (i * 97 + 1) as u8, (i * 13 + 255) as u8])
                .collect();
            let image = Image {
                width: len as u32,
                height: 1,
                pixels: pixels.clone(),
            };
            let expected: Vec<_> = pixels.iter().map(|&[r, g, b]| [!r, !g, !b]).collect();
            let inverted = image.invert();
            assert_eq!(inverted.pixels, expected, "length {len}");
            assert_eq!(
                (inverted.width, inverted.height),
                (image.width, image.height)
            );
            assert_eq!(image.pixels, pixels, "source changed at length {len}");
            assert_eq!(
                inverted.invert().pixels,
                pixels,
                "round trip at length {len}"
            );
        }
    }

    #[test]
    fn resize_uses_floor_nearest_neighbor() {
        let image = Image::read(Cursor::new(fixture(false))).unwrap();
        let resized = image.resize(3, 3).unwrap();
        assert_eq!(
            resized.pixels,
            vec![
                [255, 0, 0],
                [255, 0, 0],
                [0, 255, 0],
                [255, 0, 0],
                [255, 0, 0],
                [0, 255, 0],
                [0, 0, 255],
                [0, 0, 255],
                [255, 255, 255],
            ]
        );
        assert_eq!(image.resize(1, 1).unwrap().pixels, vec![[255, 0, 0]]);
        assert!(image.resize(0, 1).is_err());
        assert!(image.resize(16_777_217, 1).is_err());
        assert!(image.resize(u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn rejects_invalid_headers_and_truncation() {
        let original = fixture(false);
        for (offset, replacement) in [
            (0, vec![b'Z', b'Z']),
            (2, 69u32.to_le_bytes().to_vec()),
            (6, 1u32.to_le_bytes().to_vec()),
            (10, 53u32.to_le_bytes().to_vec()),
            (10, 100u32.to_le_bytes().to_vec()),
            (14, 41u32.to_le_bytes().to_vec()),
            (18, 0i32.to_le_bytes().to_vec()),
            (18, (-1i32).to_le_bytes().to_vec()),
            (18, i32::MAX.to_le_bytes().to_vec()),
            (22, 0i32.to_le_bytes().to_vec()),
            (22, i32::MIN.to_le_bytes().to_vec()),
            (26, 2u16.to_le_bytes().to_vec()),
            (28, 32u16.to_le_bytes().to_vec()),
            (30, 1u32.to_le_bytes().to_vec()),
            (34, 15u32.to_le_bytes().to_vec()),
        ] {
            let mut bytes = original.clone();
            bytes[offset..offset + replacement.len()].copy_from_slice(&replacement);
            assert!(Image::read(Cursor::new(bytes)).is_err(), "offset {offset}");
        }
        for length in [0, 13, 53, 69] {
            assert!(Image::read(Cursor::new(&original[..length])).is_err());
        }
    }

    #[test]
    fn accepts_zero_image_size_and_header_gap() {
        let mut bytes = fixture(false);
        bytes[34..38].copy_from_slice(&0u32.to_le_bytes());
        bytes.splice(54..54, [7, 8, 9]);
        bytes[2..6].copy_from_slice(&73u32.to_le_bytes());
        bytes[10..14].copy_from_slice(&57u32.to_le_bytes());
        let image = Image::read(Cursor::new(bytes)).unwrap();
        assert_eq!(image.pixels[0], [255, 0, 0]);
    }
}
