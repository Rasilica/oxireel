//! Matroska and WebM: metadata, packets, decoding and conversion to a constant-rate MP4.
use super::{ConvertOptions, Rate, Session};
use crate::{
    matroska::{Packet, Track, read},
    mp4::demux,
};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Cursor, Read, Seek, SeekFrom, Write},
    path::Path,
};

#[cfg(feature = "webm")]
mod av1;
#[cfg(feature = "webm")]
mod vp9;
pub(crate) fn bad(s: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s)
}
/// Whether the input starts like Matroska or WebM. Rewinds it.
pub fn is_matroska(r: &mut (impl Read + Seek)) -> io::Result<bool> {
    let mut head = Vec::with_capacity(4);
    r.by_ref().take(4).read_to_end(&mut head)?;
    r.rewind()?;
    Ok(head == [0x1a, 0x45, 0xdf, 0xa3])
}
pub(crate) fn packet(r: &mut (impl Read + Seek), p: &Packet) -> io::Result<Vec<u8>> {
    if !(1..=16 << 20).contains(&p.size) {
        return Err(bad("invalid packet size"));
    }
    r.seek(SeekFrom::Start(p.offset))?;
    let mut data = vec![0; p.size as usize];
    r.read_exact(&mut data)?;
    Ok(data)
}

pub fn probe(mut r: impl Read + Seek) -> io::Result<String> {
    let index = read(&mut r)?;
    let mut entries = vec![];
    for t in index.tracks {
        let kind = match t.codec.as_bytes().first() {
            Some(b'V') => "video",
            Some(b'A') => "audio",
            Some(b'S') => "subtitle",
            _ => "other",
        };
        if !t
            .codec
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b'\\'))
        {
            return Err(bad("invalid codec ID"));
        }
        entries.push(format!(
            r#"{{"kind":"{kind}","codec":"{}","number":{},"width":{},"height":{},"packets":{}}}"#,
            t.codec,
            t.number,
            t.width,
            t.height,
            t.packets.len()
        ));
    }
    Ok(format!(
        r#"{{"format":"{}","tracks":[{}]}}"#,
        index.format,
        entries.join(",")
    ))
}

pub fn extract(
    mut r: impl Read + Seek,
    mut out: impl Write,
    track: u32,
    sample: u32,
) -> io::Result<()> {
    if !is_matroska(&mut r)? {
        return crate::mp4::extract(r, out, track, sample);
    }
    let index = read(&mut r)?;
    let p = index
        .tracks
        .get(track as usize)
        .and_then(|t| t.packets.get(sample as usize))
        .ok_or_else(|| bad("missing track or sample"))?;
    out.write_all(&packet(&mut r, p)?)
}

pub fn decode(mut r: impl Read + Seek, mut out: impl Write, track: u32) -> io::Result<()> {
    if !is_matroska(&mut r)? {
        return crate::decode::decode(r, out, track);
    }
    let index = read(&mut r)?;
    let video = index
        .tracks
        .get(track as usize)
        .ok_or_else(|| bad("missing track"))?;
    frames(&mut r, video, |data| out.write_all(data))
}

fn frames(
    r: &mut (impl Read + Seek),
    t: &Track,
    mut emit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    super::validate_dimensions(t.width, t.height)?;
    if t.packets.is_empty() {
        return Err(bad("empty video"));
    }
    match t.codec.as_str() {
        #[cfg(feature = "webm")]
        "V_AV1" | "V_VP9" => {
            if t.packets.windows(2).any(|p| p[0].pts_ns >= p[1].pts_ns) {
                return Err(bad("non-increasing video timestamps"));
            }
            if t.codec == "V_AV1" {
                av1::decode(r, t, emit)
            } else {
                vp9::decode(r, t, emit)
            }
        }
        "V_VP8" => {
            if t.packets
                .windows(2)
                .any(|pair| pair[0].pts_ns >= pair[1].pts_ns)
            {
                return Err(bad("non-increasing VP8 timestamps"));
            }
            let mut dec = vp8_decoder::Decoder::new();
            dec.set_max_pixels(8294400);
            for p in &t.packets {
                let data = packet(r, p)?;
                let pic = dec
                    .decode(&data)
                    .map_err(|_| bad("bad VP8 packet"))?
                    .ok_or_else(|| bad("invisible VP8 frame unsupported"))?;
                if (pic.width, pic.height) != (t.width, t.height) {
                    return Err(bad("VP8 size mismatch"));
                }
                emit(&pic.to_i420())?;
            }
            Ok(())
        }
        "V_MPEG4/ISO/AVC" => {
            let (width, prefix) = demux::avc_config(&t.private)?;
            let mut order: Vec<_> = (0..t.packets.len()).collect();
            order.sort_unstable_by_key(|&i| t.packets[i].pts_ns);
            let mut rank = vec![0; order.len()];
            for (n, i) in order.into_iter().enumerate() {
                rank[i] = n as u32;
            }
            crate::decode::decode_units(
                |visit| {
                    let mut data = prefix;
                    for (p, i) in t.packets.iter().zip(rank) {
                        demux::append_nals(&packet(r, p)?, width, &mut data)?;
                        visit(&data, i)?;
                        data.clear();
                    }
                    Ok(())
                },
                |w, h, f| {
                    if (w, h) != (t.width as usize, t.height as usize) {
                        return Err(bad("AVC size mismatch"));
                    }
                    emit(&f)
                },
            )
        }
        _ => Err(bad("unsupported video codec for this build")),
    }
}

/// How far frames may slip from the nominal rate, too little to notice against the audio.
pub(crate) const MAX_DRIFT_NS: i128 = 20_000_000;
/// How much one interval may differ, as both of its ends are rounded.
const MAX_JITTER_NS: i128 = 2_000_000;

/// Output rate, time of the first picture, and output frame index at which each picture stops
/// being shown. The last picture of a video without a constant rate is held until `audio` ends.
fn timing(t: &Track, audio: Option<&Track>) -> io::Result<(Rate, i64, Vec<u32>)> {
    let mut pts: Vec<_> = t.packets.iter().map(|p| p.pts_ns).collect();
    pts.sort_unstable();
    let first = *pts.first().ok_or_else(|| bad("empty track"))?;
    let (rate, ends) = match constant_rate(&pts, t.default_ns) {
        Some(rate) => (rate, (1..=pts.len() as u32).collect()),
        None => {
            let last = audio.and_then(|a| {
                let sound = a.packets.last()?.pts_ns;
                Some(sound.saturating_sub_unsigned(a.delay_ns))
            });
            demux::timeline::resample(&pts, last.unwrap_or(first))?
        }
    };
    Ok((rate, first, ends))
}

/// Rate at which every picture of the sorted `pts` lasts one frame.
fn constant_rate(pts: &[i64], default_ns: u64) -> Option<Rate> {
    let first = *pts.first()?;
    let step = if default_ns != 0 {
        default_ns
    } else {
        first
            .abs_diff(*pts.last()?)
            .checked_div(pts.len() as u64 - 1)?
    };
    let fps = (1..=120)
        .map(Rate::from)
        .chain([24000, 30000, 60000].map(|num| Rate { num, den: 1001 }))
        .min_by_key(|r| step.abs_diff(1_000_000_000 * u64::from(r.den) / u64::from(r.num)))?;
    let duration = 1_000_000_000 * u64::from(fps.den);
    let drift: Vec<_> = pts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let nominal = i as u64 * duration / u64::from(fps.num);
            i128::from(p.abs_diff(first)) - i128::from(nominal)
        })
        .collect();
    if step.abs_diff(duration / u64::from(fps.num)) > 1_000_000
        || drift.iter().any(|d| d.abs() > MAX_DRIFT_NS)
        || drift
            .windows(2)
            .any(|d| (d[1] - d[0]).abs() > MAX_JITTER_NS)
    {
        return None;
    }
    Some(fps)
}

/// Convert a Matroska or WebM file to a constant-rate AVC MP4 with AAC, like `convert` does for
/// MP4 and MOV. `options` must leave `fps`, `audio` and `flip` unset. Never overwrites `out`.
pub fn convert(
    input: &Path,
    out: &Path,
    options: ConvertOptions,
    mut progress: impl FnMut(u32, u32) -> io::Result<()>,
) -> io::Result<()> {
    if options.fps.is_some() || options.audio.is_some() || options.flip {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "fps, audio and hflip are not supported for MKV and WebM, convert to MP4 first",
        ));
    }
    let mute = options.mute;
    let mut r = BufReader::new(File::open(input)?);
    let index = read(&mut r)?;
    let mut videos = index.tracks.iter().filter(|t| t.codec.starts_with("V_"));
    let video = videos.next().ok_or_else(|| bad("missing video"))?;
    let mut audios = index.tracks.iter().filter(|t| t.codec.starts_with("A_"));
    let audio = if mute { None } else { audios.next() };
    if videos.next().is_some() || (!mute && audios.next().is_some()) {
        return Err(bad("expected one video and optional audio"));
    }
    let (fps, start, ends) = timing(video, audio)?;
    let total = ends.last().copied().unwrap_or(0);
    let n = u64::from(total);
    let ticks = |scale: u32| {
        (n * u64::from(fps.den) * u64::from(scale) + u64::from(fps.num) / 2) / u64::from(fps.num)
    };
    crate::publish::publish(out, |partial| {
        // Encoding the video takes minutes, so audio that cannot be used is reported first.
        let sound = match audio {
            None => None,
            Some(a) => Some(match aac(a, start, ticks) {
                Ok(track) => (track, None),
                Err(_) => {
                    let (track, packets) =
                        crate::audio::import::encode(&mut r, a, start, ticks(48_000))?;
                    (track, Some(packets))
                }
            }),
        };
        let mut writer = BufWriter::new(File::create_new(partial)?);
        let mut session =
            Session::configured(&mut writer, video.width, video.height, fps, options)?;
        progress(0, total)?;
        let mut ends = ends.into_iter();
        let mut written = 0;
        frames(&mut r, video, |f| {
            let end = ends.next().ok_or_else(|| bad("extra decoded frame"))?;
            while written < end {
                session.push_frame(f, options.gray)?;
                written += 1;
                progress(written, total)?;
            }
            Ok(())
        })?;
        let mux = session.finish()?;
        match sound {
            None => mux.finish()?,
            Some((track, None)) => mux.finish_audio(&mut r, &track)?,
            Some((track, Some(packets))) => mux.finish_audio(&mut Cursor::new(packets), &track)?,
        }
        writer.flush()
    })
}

/// Describes AAC packets that can be copied, because they already start and end with the video.
fn aac(a: &Track, start: i64, ticks: impl Fn(u32) -> u64) -> io::Result<crate::mp4::Audio> {
    if a.codec != "A_AAC" {
        return Err(bad("expected AAC"));
    }
    let (scale, channels) = crate::audio::aac::own_config(&a.private)?;
    let first = a.packets.first().ok_or_else(|| bad("empty AAC"))?.pts_ns;
    let delay = i128::from(start) - i128::from(first);
    if !(-1_000_000..=100_000_000).contains(&delay) {
        return Err(bad("unsupported audio offset"));
    }
    let skip =
        if (delay * i128::from(scale) - 1_024_000_000_000).abs() <= 1_000_000 * i128::from(scale) {
            1024
        } else {
            (delay.max(0) * i128::from(scale) / 1_000_000_000) as u32
        };
    let total = ticks(scale) + u64::from(skip);
    let count = total.div_ceil(1024) as usize;
    if count == 0 || a.packets.len() < count || a.packets.len() > count + 1 {
        return Err(bad("AAC length mismatch"));
    }
    let mut entry = crate::audio::codec::sample_entry(&a.private, 0);
    entry[24..26].copy_from_slice(&(channels as u16).to_be_bytes());
    entry[32..36].copy_from_slice(&(scale << 16).to_be_bytes());
    let mut runs = vec![];
    if count > 1 {
        runs.push((count as u32 - 1, 1024))
    }
    runs.push((1, ((total - 1) % 1024 + 1) as u32));
    let mut samples = vec![];
    for (i, p) in a.packets[..count].iter().enumerate() {
        let expected = i as u64 * 1024 * 1_000_000_000 / u64::from(scale);
        if p.pts_ns < first
            || p.pts_ns.abs_diff(first).abs_diff(expected) > 1_000_000
            || !(1..=1 << 20).contains(&p.size)
        {
            return Err(bad("invalid AAC packet or timing"));
        }
        samples.push((p.offset, p.size))
    }
    Ok(crate::mp4::Audio {
        entry,
        asc: a.private.clone(),
        samples,
        runs,
        scale,
        priming: skip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Constant rate of frames shown at `times`, in milliseconds.
    fn rate_of(times: impl Iterator<Item = f64>) -> Option<(u32, u32)> {
        // Matroska usually stores whole milliseconds.
        let pts: Vec<_> = times.map(|ms| ms.round() as i64 * 1_000_000).collect();
        constant_rate(&pts, 0).map(|fps| (fps.num, fps.den))
    }

    #[test]
    fn constant_rate_may_drift_slowly_from_the_nominal_one() {
        // Half an hour at 23.97605 fps ends 3 ms early, 68 minutes at 29.97 fps 4 ms late.
        let film = (0..43_609).map(|i| f64::from(i) * 877_000. / 21027.);
        assert_eq!(rate_of(film).unwrap(), (24000, 1001));
        let tv = (0..122_000).map(|i| f64::from(i) * 100_000. / 2997.);
        assert_eq!(rate_of(tv).unwrap(), (30000, 1001));
    }

    #[test]
    fn rates_that_would_desync_or_vary_are_not_constant() {
        // 24.0048 fps drifts 240 ms in 20 minutes.
        assert!(rate_of((0..28_800).map(|i| f64::from(i) * 625_000. / 15003.)).is_none());
        // One frame of 1000 is missing, or shown 5 ms late.
        let at = |i: u32| f64::from(i) * 1000. / 60.;
        assert!(rate_of((0..1000).filter(|i| *i != 500).map(at)).is_none());
        assert!(rate_of((0..1000).map(|i| at(i) + f64::from(u8::from(i == 500)) * 5.)).is_none());
        assert!(rate_of([0.].into_iter()).is_none());
    }
}
