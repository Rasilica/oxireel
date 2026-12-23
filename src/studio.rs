//! Timed layers in display coordinates.
use image::{ImageFormat, ImageReader, RgbaImage, imageops};
use std::{
    fs::File,
    io::{self, BufReader, Error, ErrorKind},
    ops::Range,
    path::Path,
};
fn bad() -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "invalid layer parameters or bounds",
    )
}
pub trait Layer {
    fn draw(&mut self, ms: u64, w: u32, h: u32) -> io::Result<Option<(&RgbaImage, u32, u32)>>;
}
pub struct Logo {
    image: RgbaImage,
    x: u32,
    y: u32,
    time: Range<u64>,
}
impl Logo {
    pub fn new(
        path: &Path,
        (x, y): (u32, u32),
        width: u32,
        opacity: u32,
        time: Range<u64>,
    ) -> io::Result<Self> {
        if !(1..=4096).contains(&width) || opacity > 100 || time.is_empty() {
            return Err(bad());
        }
        let file = File::open(path)?;
        if file.metadata()?.len() > 64 << 20 {
            return Err(bad());
        }
        let mut reader = ImageReader::with_format(BufReader::new(file), ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(4096);
        limits.max_image_height = Some(4096);
        limits.max_alloc = Some(128 << 20);
        reader.limits(limits);
        let mut image = reader.decode().map_err(Error::other)?.into_rgba8();
        let height = ((image.height() * width + image.width() / 2) / image.width()).max(1);
        if height > 4096 {
            return Err(bad());
        }
        // Resize premultiplied colors to avoid transparent-edge halos.
        for p in image.pixels_mut() {
            let a = (u32::from(p[3]) * opacity + 50) / 100;
            p[3] = a as u8;
            for c in &mut p.0[..3] {
                *c = ((u32::from(*c) * a + 127) / 255) as u8
            }
        }
        let mut image = imageops::resize(&image, width, height, imageops::FilterType::Triangle);
        for p in image.pixels_mut() {
            let a = u32::from(p[3]).max(1);
            for c in &mut p.0[..3] {
                *c = ((u32::from(*c) * 255 + a / 2) / a).min(255) as u8
            }
        }
        Ok(Self { image, x, y, time })
    }
}
impl Layer for Logo {
    fn draw(&mut self, ms: u64, w: u32, h: u32) -> io::Result<Option<(&RgbaImage, u32, u32)>> {
        if self.x.saturating_add(self.image.width()) > w
            || self.y.saturating_add(self.image.height()) > h
        {
            return Err(bad());
        }
        Ok(self
            .time
            .contains(&ms)
            .then_some((&self.image, self.x, self.y)))
    }
}

pub fn burn(input: &Path, output: &Path, layer: impl Layer + 'static) -> io::Result<()> {
    Project::default()
        .with_layer(layer)
        .export(input, output, |_, _| Ok(()))
}

/// Compose layers in insertion order, with a single decode/encode pass.
/// Grayscale applies to the final composite. Layers use display coordinates.
#[derive(Default)]
pub struct Project {
    layers: Vec<Box<dyn Layer>>,
    options: crate::encode::ConvertOptions,
}
impl Project {
    pub fn new(options: crate::encode::ConvertOptions) -> Self {
        Self {
            options,
            ..Default::default()
        }
    }
    #[must_use]
    pub fn with_layer(mut self, layer: impl Layer + 'static) -> Self {
        self.layers.push(Box::new(layer));
        self
    }
    /// Returning an error from progress cancels export without publishing a partial file.
    pub fn export(
        &mut self,
        input: &Path,
        output: &Path,
        progress: impl FnMut(u32, u32) -> io::Result<()>,
    ) -> io::Result<()> {
        crate::publish::publish(output, |temp| {
            crate::encode::render(
                BufReader::new(File::open(input)?),
                File::create_new(temp)?,
                self.options,
                progress,
                |ms, w, h, frame| {
                    for layer in &mut self.layers {
                        if let Some((img, x, y)) = layer.draw(ms, w, h)? {
                            if x.saturating_add(img.width()) > w
                                || y.saturating_add(img.height()) > h
                            {
                                return Err(bad());
                            }
                            blend(frame, w, h, img, x, y);
                        }
                    }
                    Ok(())
                },
            )
        })
    }
}
fn mix(dst: u8, sum: i32, a: i32, n: i32) -> u8 {
    ((i32::from(dst) * (n - a) + sum + n / 2) / n) as u8
}
fn blend(frame: &mut [u8], w: u32, h: u32, img: &RgbaImage, x: u32, y: u32) {
    let len = (w * h) as usize;
    for j in (y & !1..y + img.height()).step_by(2) {
        for i in (x & !1..x + img.width()).step_by(2) {
            let (mut u, mut v, mut alpha) = (0, 0, 0);
            for dy in 0..2 {
                for dx in 0..2 {
                    let Some(pixel) =
                        img.get_pixel_checked((i + dx).wrapping_sub(x), (j + dy).wrapping_sub(y))
                    else {
                        continue;
                    };
                    let [r, g, b, a] = pixel.0.map(i32::from);
                    let l = 16 + ((66 * r + 129 * g + 25 * b + 128) >> 8);
                    let pos = ((j + dy) * w + i + dx) as usize;
                    frame[pos] = mix(frame[pos], a * l, a, 255);
                    alpha += a;
                    u += a * (128 + ((-38 * r - 74 * g + 112 * b + 128) >> 8));
                    v += a * (128 + ((112 * r - 94 * g - 18 * b + 128) >> 8));
                }
            }
            let c = len + (j / 2 * (w / 2) + i / 2) as usize;
            frame[c] = mix(frame[c], u, alpha, 1020);
            frame[c + len / 4] = mix(frame[c + len / 4], v, alpha, 1020);
        }
    }
}
