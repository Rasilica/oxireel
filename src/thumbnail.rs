//! Single display-oriented still from an AVC MP4.
mod pixels;
use image::{
    ImageFormat, RgbImage,
    imageops::{FilterType, resize},
};
use std::{
    io::{self, Error, ErrorKind, Read, Seek, Write},
    path::Path,
};

pub fn format(path: &Path) -> io::Result<ImageFormat> {
    match ImageFormat::from_path(path) {
        Ok(f @ (ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Gif)) => {
            Ok(f)
        }
        _ => Err(Error::new(
            ErrorKind::InvalidInput,
            "expected PNG, JPEG, WebP or GIF",
        )),
    }
}

/// Select the picture visible at ms from the first presentation timestamp.
pub fn extract(
    mut input: impl Read + Seek,
    mut output: impl Write + Seek,
    ms: u64,
    width: Option<u32>,
    format: ImageFormat,
) -> io::Result<()> {
    if matches!(width, Some(0 | 4097..)) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "expected width 1..4096",
        ));
    }
    let (track, rotation, first) = crate::mp4::demux::timeline::picture(&mut input, ms)?;
    let mut selected = None;
    let result = crate::decode::decode_from(input, track, first, |w, h, frame| {
        selected = Some(pixels::rgb(w, h, &frame, rotation)?);
        // Stop decoding immediately. Only a populated result signals successful cancellation.
        Err(Error::new(ErrorKind::Interrupted, "picture selected"))
    });
    let Some((w, h, data)) = selected else {
        result?;
        return Err(Error::other("missing picture"));
    };
    let image = RgbImage::from_raw(w, h, data).ok_or_else(|| Error::other("invalid RGB frame"))?;
    let image = if let Some(x) = width.filter(|&x| x != w) {
        let y = ((u64::from(x) * u64::from(h) + u64::from(w) / 2) / u64::from(w)).max(1);
        if y > 4096 || y * u64::from(x) > 8_294_400 {
            return Err(Error::new(ErrorKind::InvalidInput, "thumbnail too large"));
        }
        resize(&image, x, y as u32, FilterType::Triangle)
    } else {
        image
    };
    image.write_to(&mut output, format).map_err(Error::other)
}

#[test]
fn exact_frame_boundary() {
    use std::io::Cursor;
    let mut frames = vec![128; 2 * 32 * 32 * 3 / 2];
    frames[..1024].fill(16);
    frames[1536..2560].fill(235);
    let mut video = Cursor::new(Vec::new());
    crate::encode::encode(&frames[..], &mut video, 32, 32, 25).unwrap();
    for (ms, expected) in [(0, 0), (39, 0), (40, 255), (79, 255)] {
        let mut out = Cursor::new(Vec::new());
        extract(
            Cursor::new(video.get_ref()),
            &mut out,
            ms,
            None,
            ImageFormat::Png,
        )
        .unwrap();
        let pixels = image::load_from_memory(out.get_ref()).unwrap().into_rgb8();
        assert!(
            pixels.as_raw().iter().all(|v| v.abs_diff(expected) <= 3),
            "time {ms}"
        );
    }
    for ms in [80, u64::MAX] {
        assert!(
            extract(
                Cursor::new(video.get_ref()),
                Cursor::new(Vec::new()),
                ms,
                None,
                ImageFormat::Png
            )
            .is_err()
        );
    }
}
