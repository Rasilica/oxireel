//! Native SRT rasterizer: white text on a dark box, cached per cue and frame size.

use ab_glyph::{Font, FontVec, GlyphId, ScaleFont, point};
use image::{Rgba, RgbaImage};
use std::io;

const MAX_SRT_BYTES: usize = 8 << 20;
const MAX_FONT_PX: u32 = 512;
const BG_ALPHA: f32 = 160.0;

struct Cue {
    start: u64,
    end: u64,
    lines: Vec<String>,
}

struct Cached {
    cue: usize,
    w: u32,
    h: u32,
    x: u32,
    y: u32,
    img: RgbaImage,
}

pub struct Subtitles {
    font: FontVec,
    size: u32,
    cues: Vec<Cue>,
    cache: Option<Cached>,
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn digits(t: &str) -> Option<u64> {
    if t.is_empty() || !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    t.parse().ok()
}

/// `HH:MM:SS,mmm` (or `.mmm`) to milliseconds.
fn parse_time(s: &str) -> io::Result<u64> {
    let err = || bad(format!("invalid SRT time: {s:?}"));
    let (hms, ms) = s.split_once([',', '.']).ok_or_else(err)?;
    let parts: Vec<&str> = hms.split(':').collect();
    if parts.len() != 3 || ms.len() != 3 {
        return Err(err());
    }
    let (Some(h), Some(m), Some(sec), Some(ms)) = (
        digits(parts[0]),
        digits(parts[1]),
        digits(parts[2]),
        digits(ms),
    ) else {
        return Err(err());
    };
    if m >= 60 || sec >= 60 || h > 99 {
        return Err(err());
    }
    Ok(((h * 60 + m) * 60 + sec) * 1000 + ms)
}

fn parse_block(block: &[&str]) -> io::Result<Cue> {
    let mut rest = block;
    if !rest[0].contains("-->") {
        if digits(rest[0].trim()).is_none() {
            return Err(bad(format!("invalid SRT index: {:?}", rest[0])));
        }
        rest = &rest[1..];
    }
    let (a, b) = rest
        .first()
        .and_then(|t| t.split_once("-->"))
        .ok_or_else(|| bad("SRT cue has no timing line"))?;
    let start = parse_time(a.trim())?;
    // Anything after the end time (position hints) is ignored.
    let end = parse_time(b.split_whitespace().next().unwrap_or(""))?;
    if end <= start {
        return Err(bad("SRT cue end must be after start"));
    }
    let lines: Vec<String> = rest[1..]
        .iter()
        .map(|l| l.trim_end().replace('\t', " "))
        .collect();
    if lines.is_empty() {
        return Err(bad("SRT cue has no text"));
    }
    Ok(Cue { start, end, lines })
}

/// Parses to cues sorted by start; overlapping cues are rejected.
fn parse(srt: &str) -> io::Result<Vec<Cue>> {
    if srt.len() > MAX_SRT_BYTES {
        return Err(bad("SRT input too large"));
    }
    let srt = srt.strip_prefix('\u{feff}').unwrap_or(srt);
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();
    for line in srt.lines().chain(std::iter::once("")) {
        if !line.trim().is_empty() {
            block.push(line);
        } else if !block.is_empty() {
            cues.push(parse_block(&block)?);
            block.clear();
        }
    }
    cues.sort_by_key(|c| c.start);
    if cues.windows(2).any(|w| w[1].start < w[0].end) {
        return Err(bad("SRT cues overlap"));
    }
    Ok(cues)
}

impl Subtitles {
    /// `font` is TTF/OTF/TTC bytes (collection index 0); `size` is the font height in px.
    pub fn new(srt: &str, font: Vec<u8>, size: u32) -> io::Result<Self> {
        if size == 0 || size > MAX_FONT_PX {
            return Err(bad(format!("font size must be 1..={MAX_FONT_PX}")));
        }
        let font = FontVec::try_from_vec_and_index(font, 0)
            .map_err(|e| bad(format!("invalid font: {e}")))?;
        let cues = parse(srt)?;
        for c in cues.iter().flat_map(|c| &c.lines).flat_map(|l| l.chars()) {
            if !c.is_whitespace() && font.glyph_id(c) == GlyphId(0) {
                return Err(bad(format!("font has no glyph for {c:?}")));
            }
        }
        Ok(Self {
            font,
            size,
            cues,
            cache: None,
        })
    }

    /// Bitmap for the cue active at `ms` (`[start, end)`) plus its top-left x, y, bottom-centered in a `w`x`h` frame.
    pub fn at(&mut self, ms: u64, w: u32, h: u32) -> io::Result<Option<(&RgbaImage, u32, u32)>> {
        let after = self.cues.partition_point(|c| c.start <= ms);
        let Some(cue) = after.checked_sub(1).filter(|&i| ms < self.cues[i].end) else {
            return Ok(None);
        };
        if !matches!(&self.cache, Some(c) if c.cue == cue && c.w == w && c.h == h) {
            self.cache = Some(self.render(cue, w, h)?);
        }
        Ok(self.cache.as_ref().map(|c| (&c.img, c.x, c.y)))
    }

    fn render(&self, cue: usize, w: u32, h: u32) -> io::Result<Cached> {
        let px = self.size as f32;
        let scaled = self.font.as_scaled(px);
        let line_h = (scaled.ascent() - scaled.descent() + scaled.line_gap()).ceil();
        let (pad_x, pad_y) = ((self.size / 2) as f32, (self.size / 4) as f32);

        let mut lines = Vec::new();
        let mut max_w = 0f32;
        for text in &self.cues[cue].lines {
            let (mut x, mut prev) = (0f32, None);
            let mut glyphs = Vec::new();
            for c in text.chars() {
                let id = scaled.glyph_id(c);
                x += prev.map_or(0.0, |p| scaled.kern(p, id));
                glyphs.push((id, x));
                x += scaled.h_advance(id);
                prev = Some(id);
            }
            max_w = max_w.max(x);
            lines.push((glyphs, x));
        }
        let bw = max_w.ceil() + 2.0 * pad_x;
        let bh = line_h * lines.len() as f32 + 2.0 * pad_y;
        if !(1.0..=4096.0).contains(&bw)
            || !(1.0..=4096.0).contains(&bh)
            || bw > w as f32
            || bh > h as f32
        {
            return Err(bad(format!(
                "subtitle {bw}x{bh} does not fit {w}x{h} frame"
            )));
        }
        let (bw, bh) = (bw as u32, bh as u32);

        let mut img = RgbaImage::from_pixel(bw, bh, Rgba([0, 0, 0, BG_ALPHA as u8]));
        for (row, (glyphs, width)) in lines.iter().enumerate() {
            let left = pad_x + ((bw as f32 - 2.0 * pad_x) - width) / 2.0;
            let baseline = pad_y + line_h * row as f32 + scaled.ascent();
            for &(id, gx) in glyphs {
                let glyph = id.with_scale_and_position(px, point(left + gx, baseline));
                let Some(outline) = self.font.outline_glyph(glyph) else {
                    continue;
                };
                let min = outline.px_bounds().min;
                outline.draw(|x, y, cover| {
                    let (ix, iy) = (min.x as i64 + x as i64, min.y as i64 + y as i64);
                    if ix < 0 || iy < 0 || ix >= bw as i64 || iy >= bh as i64 {
                        return;
                    }
                    let p = img.get_pixel_mut(ix as u32, iy as u32);
                    let v = cover.clamp(0.0, 1.0);
                    let lerp = |from: f32, to: f32| (from + (to - from) * v).round() as u8;
                    // Overlapping glyph edges keep the brighter coverage.
                    let (c, a) = (lerp(0.0, 255.0), lerp(BG_ALPHA, 255.0));
                    *p = Rgba([p[0].max(c), p[1].max(c), p[2].max(c), p[3].max(a)]);
                });
            }
        }
        let margin = (self.size / 2).min(h - bh);
        Ok(Cached {
            cue,
            w,
            h,
            x: (w - bw) / 2,
            y: h - bh - margin,
            img,
        })
    }
}

impl crate::studio::Layer for Subtitles {
    fn draw(&mut self, ms: u64, w: u32, h: u32) -> io::Result<Option<(&RgbaImage, u32, u32)>> {
        self.at(ms, w, h)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: &str = "/System/Library/Fonts/AppleSDGothicNeo.ttc";

    // Rendering tests are skipped where the macOS system font is absent.
    fn font() -> Option<Vec<u8>> {
        std::fs::read(FONT).ok()
    }

    #[test]
    fn parses_bom_crlf_multiline_korean_sorted() {
        let srt = "\u{feff}2\r\n00:00:01,000 --> 00:00:02,000\r\n둘째\r\n\r\n1\r\n00:00:00,400 --> 00:00:00,800\r\n안녕\r\n하세요\r\n";
        let cues = parse(srt).unwrap();
        assert_eq!(cues.len(), 2);
        assert_eq!((cues[0].start, cues[0].end), (400, 800));
        assert_eq!(cues[0].lines, ["안녕", "하세요"]);
        assert_eq!(cues[1].start, 1000);
    }

    #[test]
    fn rejects_malformed() {
        for srt in [
            "1\n00:00:01,000 --> 00:00:01,000\nx\n",
            "1\n00:00:02,000 --> 00:00:01,000\nx\n",
            "1\n00:61:00,000 --> 00:62:00,000\nx\n",
            "1\n00:00:00,4 --> 00:00:00,8\nx\n",
            "1\n00:00:00,400 -> 00:00:00,800\nx\n",
            "x\n00:00:00,400 --> 00:00:00,800\nx\n",
            "1\n00:00:00,400 --> 00:00:00,800\n",
            "1\n00:00:00,000 --> 00:00:02,000\na\n\n2\n00:00:01,000 --> 00:00:03,000\nb\n",
        ] {
            assert!(parse(srt).is_err(), "{srt:?}");
        }
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn active_only_in_start_inclusive_end_exclusive() {
        let Some(f) = font() else { return };
        let mut s = Subtitles::new("1\n00:00:00,400 --> 00:00:00,800\n안녕\n", f, 32).unwrap();
        assert!(s.at(399, 640, 360).unwrap().is_none());
        assert!(s.at(400, 640, 360).unwrap().is_some());
        assert!(s.at(799, 640, 360).unwrap().is_some());
        assert!(s.at(800, 640, 360).unwrap().is_none());
    }

    #[test]
    fn bitmap_is_bottom_centered_with_white_text() {
        let Some(f) = font() else { return };
        let mut s =
            Subtitles::new("1\n00:00:00,000 --> 00:00:01,000\n안녕\n하세요\n", f, 32).unwrap();
        let (img, x, y) = s.at(0, 640, 360).unwrap().unwrap();
        let (bw, bh) = img.dimensions();
        assert!(x + bw <= 640 && y + bh <= 360);
        assert!((640 - 2 * x as i64 - bw as i64).abs() <= 1);
        assert!(y > 360 / 2 && 360 - (y + bh) < 360 / 4);
        assert!(img.pixels().any(|p| p[0] > 200 && p[3] == 255));
        assert!(img.pixels().any(|p| p[0] == 0 && p[3] > 0));
    }

    #[test]
    fn rejects_missing_glyph_bad_size_font_and_oversize_frame() {
        let Some(f) = font() else { return };
        let ok = "1\n00:00:00,000 --> 00:00:01,000\n안녕\n";
        assert!(
            Subtitles::new(
                "1\n00:00:00,000 --> 00:00:01,000\n\u{10FFFF}\n",
                f.clone(),
                32
            )
            .is_err()
        );
        assert!(Subtitles::new(ok, f.clone(), 0).is_err());
        assert!(Subtitles::new(ok, f.clone(), MAX_FONT_PX + 1).is_err());
        assert!(Subtitles::new(ok, b"not a font".to_vec(), 32).is_err());
        let mut s = Subtitles::new(ok, f, 32).unwrap();
        assert!(s.at(0, 20, 20).is_err());
    }
}
