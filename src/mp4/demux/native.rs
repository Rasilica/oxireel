use super::*;
use crate::mp4::{Audio, Rate, clip};

const MAX_ENTRY: u64 = 16 * 1024 * 1024;

pub(crate) fn inspect(
    input: &mut (impl Read + Seek),
) -> io::Result<(u32, Rate, u32, Option<Audio>)> {
    let (video, audio) = scan(input)?;
    let (index, fps, frames) = video.ok_or_else(|| invalid("missing video track"))?;
    Ok((index, fps, frames, audio))
}
/// One audio stream limited to its edit, and the movie time before it starts as (ticks, scale).
pub(crate) fn audio_track(
    input: &mut (impl Read + Seek),
    index: u32,
) -> io::Result<(Audio, (u64, u32))> {
    let mut p = Parser { input, boxes: 0 };
    let end = p.input.seek(SeekFrom::End(0))?;
    let moov = unique(&p.children(0, end)?, b"moov")?;
    let movie = p.children(moov.start, moov.end)?;
    let (movie_scale, _) = media_header(&mut p, unique(&movie, b"mvhd")?)?;
    let mut ordinal = 0;
    for (track, atom) in movie.iter().filter(|a| &a.name == b"trak").enumerate() {
        let children = p.children(atom.start, atom.end)?;
        let mdia = unique(&children, b"mdia")?;
        let media = p.children(mdia.start, mdia.end)?;
        if &p.field::<4>(unique(&media, b"hdlr")?, 8)? != b"soun" {
            continue;
        }
        if ordinal != index {
            ordinal += 1;
            continue;
        }
        let (scale, _) = media_header(&mut p, unique(&media, b"mdhd")?)?;
        let (mdat, boxes, descriptions, _) = track_tables(&mut p, track as u32)?;
        let segment = segment(&mut p, &children)?.unwrap_or_default();
        let audio = read_audio(&mut p, mdat, &boxes, descriptions, scale, segment.start)?;
        let duration = total(&audio.runs)?;
        let whole = segment.duration == 0
            || check_edit(
                Some((segment.duration, segment.start)),
                i64::from(segment.start),
                duration.saturating_sub(u64::from(segment.start)),
                scale,
                movie_scale,
            )
            .is_ok();
        let end = u64::from(segment.start) + rescale(segment.duration, movie_scale, scale)?;
        let audio = if whole || end >= duration {
            audio
        } else {
            clip::window(audio, u64::from(segment.start), end)?
        };
        return Ok((audio, (segment.delay, movie_scale)));
    }
    Err(invalid("missing AAC track"))
}

/// Round `ticks` of one clock to the nearest tick of another.
pub(super) fn rescale(ticks: u64, from: u32, to: u32) -> io::Result<u64> {
    u64::try_from((u128::from(ticks) * u128::from(to) + u128::from(from) / 2) / u128::from(from))
        .map_err(|_| invalid("timestamp overflow"))
}

fn total(runs: &[(u32, u32)]) -> io::Result<u64> {
    runs.iter()
        .try_fold(0u64, |sum, &(n, d)| {
            sum.checked_add(u64::from(n) * u64::from(d))
        })
        .ok_or_else(|| invalid("duration overflow"))
}

fn read_audio<R: Read + Seek>(
    p: &mut Parser<R>,
    mdat: Atom,
    boxes: &[Atom],
    descriptions: u32,
    scale: u32,
    priming: u32,
) -> io::Result<Audio> {
    if descriptions != 1 {
        return Err(invalid("expected one sample description"));
    }
    if boxes.iter().any(|a| &a.name == b"ctts") {
        return Err(invalid("invalid audio track"));
    }
    let sd = unique(boxes, b"stsd")?;
    let entries = p.children(sd.start + 8, sd.end)?;
    let entry = *entries
        .iter()
        .find(|a| &a.name == b"mp4a")
        .ok_or_else(|| invalid("unsupported audio codec, expected AAC"))?;
    let (entry, asc) = audio_entry(p, entry, scale)?;
    let layout = layout(p, boxes, descriptions)?;
    let count = layout.samples;
    let runs = time_runs(p, unique(boxes, b"stts")?, count)?;
    if u64::from(priming) > total(&runs)? {
        return Err(invalid("invalid AAC priming"));
    }
    let mut samples = Vec::with_capacity(count as usize);
    walk(p, mdat, layout, |_, pos, size| {
        if size == 0 || u64::from(size) > MAX_ENTRY {
            return Err(invalid("invalid AAC sample size"));
        }
        samples.push((pos, size));
        Ok(())
    })?;
    Ok(Audio {
        entry,
        asc,
        samples,
        runs,
        scale,
        priming,
    })
}

/// Returns an MP4 sample entry and the AAC-LC configuration inside it.
fn audio_entry<R: Read + Seek>(
    p: &mut Parser<R>,
    entry: Atom,
    scale: u32,
) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let size = entry.end - entry.start;
    if size < 28 || size + 8 > MAX_ENTRY {
        return Err(invalid("invalid audio track"));
    }
    // QuickTime sound descriptions append fields before the child boxes.
    let extra = match p.field::<2>(entry, 8)? {
        [0, 0] => 0,
        [0, 1] => 16,
        [0, 2] => 36,
        _ => return Err(invalid("unsupported audio entry version")),
    };
    let mut children = p.extensions(entry.start + 28 + extra, entry.end)?;
    let wave = children.iter().find(|a| &a.name == b"wave").copied();
    if let Some(wave) = wave {
        children = p.extensions(wave.start, wave.end)?;
    }
    let esds = unique(&children, b"esds")?;
    if p.field::<4>(esds, 0)? != [0; 4] || esds.end - esds.start > MAX_ENTRY {
        return Err(invalid("invalid esds"));
    }
    let mut body = vec![0; (esds.end - esds.start) as usize];
    p.input.seek(SeekFrom::Start(esds.start))?;
    p.input.read_exact(&mut body)?;
    let asc = aac_lc(&body[4..])?.to_vec();
    if extra == 0 && wave.is_none() {
        let mut bytes = ((size + 8) as u32).to_be_bytes().to_vec();
        bytes.extend_from_slice(b"mp4a");
        bytes.resize(size as usize + 8, 0);
        p.input.seek(SeekFrom::Start(entry.start))?;
        p.input.read_exact(&mut bytes[8..])?;
        return Ok((bytes, asc));
    }
    let channels = u16::from((asc[1] >> 3) & 15);
    let mut bytes = ((36 + 8 + body.len()) as u32).to_be_bytes().to_vec();
    bytes.extend_from_slice(b"mp4a\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0");
    bytes.extend_from_slice(&channels.to_be_bytes());
    bytes.extend_from_slice(&[0, 16, 0, 0, 0, 0]);
    let rate = u16::try_from(scale).unwrap_or(0);
    bytes.extend_from_slice(&(u32::from(rate) << 16).to_be_bytes());
    bytes.extend_from_slice(&((8 + body.len()) as u32).to_be_bytes());
    bytes.extend_from_slice(b"esds");
    bytes.extend_from_slice(&body);
    Ok((bytes, asc))
}

type Tracks = (Option<(u32, Rate, u32)>, Option<Audio>);
fn scan(input: &mut (impl Read + Seek)) -> io::Result<Tracks> {
    let mut p = Parser { input, boxes: 0 };
    let end = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, end)?;
    let moov = unique(&top, b"moov")?;
    let movie = p.children(moov.start, moov.end)?;
    let (movie_scale, _) = media_header(&mut p, unique(&movie, b"mvhd")?)?;
    let tracks: Vec<_> = movie
        .iter()
        .filter(|a| &a.name == b"trak")
        .copied()
        .collect();
    if tracks.is_empty() || tracks.len() > 2 {
        return Err(invalid("expected one video and optional audio track"));
    }
    let mut video = None;
    let mut audio = None;
    for (index, track) in tracks.into_iter().enumerate() {
        let children = p.children(track.start, track.end)?;
        let mdia = unique(&children, b"mdia")?;
        let media = p.children(mdia.start, mdia.end)?;
        let (scale, declared_duration) = media_header(&mut p, unique(&media, b"mdhd")?)?;
        let (mdat, boxes, descriptions, handler) = track_tables(&mut p, index as u32)?;
        if descriptions != 1 {
            return Err(invalid("expected one sample description"));
        }
        let edit = edit(&mut p, &children)?;
        if &handler == b"vide" {
            let sd = unique(&boxes, b"stsd")?;
            let entry = unique(&p.children(sd.start + 8, sd.end)?, b"avc1")?;
            let layout = layout(&mut p, &boxes, descriptions)?;
            let count = layout.samples;
            let runs = time_runs(&mut p, unique(&boxes, b"stts")?, count)?;
            let duration = total(&runs)?;
            if declared_duration != duration {
                return Err(invalid("media duration mismatch"));
            }
            if video.is_some() || entry.end - entry.start < 78 {
                return Err(invalid("invalid video track"));
            }
            let delta = constant_delta(&runs)?;
            let fps = frame_rate(scale, delta)?;
            let earliest = presentation_start(&mut p, &boxes, count, delta)?;
            check_edit(edit, earliest, duration, scale, movie_scale)?;
            walk(&mut p, mdat, layout, |_, _, size| {
                if size == 0 || u64::from(size) > MAX_ENTRY {
                    Err(invalid("invalid video sample size"))
                } else {
                    Ok(())
                }
            })?;
            video = Some((index as u32, fps, count));
        } else {
            if audio.is_some() {
                return Err(invalid("invalid audio track"));
            }
            let priming = edit.map_or(0, |(_, media)| media);
            let track = read_audio(&mut p, mdat, &boxes, descriptions, scale, priming)?;
            let duration = total(&track.runs)?;
            if declared_duration != duration {
                return Err(invalid("media duration mismatch"));
            }
            check_edit(
                edit,
                i64::from(priming),
                duration - u64::from(priming),
                scale,
                movie_scale,
            )?;
            audio = Some(track);
        }
    }
    let (_, fps, frames) = video.ok_or_else(|| invalid("missing video track"))?;
    if let Some(a) = &audio
        && !audio_duration_matches(total(&a.runs)? - u64::from(a.priming), a.scale, frames, fps)
    {
        return Err(invalid("audio and video duration mismatch"));
    }
    Ok((video, audio))
}

pub(super) fn constant_delta(runs: &[(u32, u32)]) -> io::Result<u32> {
    let delta = runs.first().ok_or_else(|| invalid("empty timing table"))?.1;
    if runs.iter().any(|r| r.1 != delta) {
        return Err(invalid("variable frame rate"));
    }
    Ok(delta)
}

pub(super) fn frame_rate(scale: u32, delta: u32) -> io::Result<Rate> {
    if scale == 0 || delta == 0 {
        return Err(invalid("invalid frame rate"));
    }
    let (mut a, mut b) = (scale, delta);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let rate = Rate {
        num: scale / a,
        den: delta / a,
    };
    if rate.supported() {
        Ok(rate)
    } else {
        Err(invalid("unsupported frame rate"))
    }
}

fn audio_duration_matches(duration: u64, scale: u32, frames: u32, rate: Rate) -> bool {
    let diff = (u128::from(duration) * u128::from(rate.num))
        .abs_diff(u128::from(frames) * u128::from(rate.den) * u128::from(scale));
    let millisecond = u128::from(rate.num) * u128::from(scale);
    let frame = u128::from(rate.den) * u128::from(scale) * 1000;
    diff * 1000
        <= if rate.den == 1 {
            millisecond
        } else {
            millisecond.max(frame)
        }
}

pub(super) fn media_header<R: Read + Seek>(
    p: &mut Parser<R>,
    atom: Atom,
) -> io::Result<(u32, u64)> {
    let version = p.field::<4>(atom, 0)?;
    let (scale, duration) = match version {
        [0, 0, 0, 0] => (word(p, atom, 12)?, u64::from(word(p, atom, 16)?)),
        [1, 0, 0, 0] => (
            word(p, atom, 20)?,
            u64::from_be_bytes(p.field::<8>(atom, 24)?),
        ),
        _ => return Err(invalid("unsupported media header")),
    };
    if scale == 0 || duration == 0 || duration == u64::MAX || duration == u64::from(u32::MAX) {
        return Err(invalid("invalid media duration"));
    }
    Ok((scale, duration))
}

pub(super) fn time_runs<R: Read + Seek>(
    p: &mut Parser<R>,
    atom: Atom,
    samples: u32,
) -> io::Result<Vec<(u32, u32)>> {
    let n = word(p, atom, 4)?;
    table(p, atom, 8, n, 8)?;
    let mut runs = Vec::with_capacity(n as usize);
    let mut count = 0u32;
    for i in 0..n {
        let a = word(p, atom, 8 + u64::from(i) * 8)?;
        let b = word(p, atom, 12 + u64::from(i) * 8)?;
        if a == 0 || b == 0 {
            return Err(invalid("invalid time run"));
        }
        count = count
            .checked_add(a)
            .ok_or_else(|| invalid("sample count overflow"))?;
        runs.push((a, b));
    }
    if count != samples || runs.is_empty() {
        return Err(invalid("timing sample count mismatch"));
    }
    Ok(runs)
}

fn presentation_start<R: Read + Seek>(
    p: &mut Parser<R>,
    boxes: &[Atom],
    count: u32,
    delta: u32,
) -> io::Result<i64> {
    let ctts: Vec<_> = boxes
        .iter()
        .filter(|a| &a.name == b"ctts")
        .copied()
        .collect();
    if ctts.len() > 1 {
        return Err(invalid("duplicate composition table"));
    }
    let mut times: Vec<i64> = (0..count)
        .map(|i| i64::from(i) * i64::from(delta))
        .collect();
    if let Some(atom) = ctts.first() {
        let hdr = p.field::<4>(*atom, 0)?;
        if hdr[0] > 1 || hdr[1..] != [0, 0, 0] {
            return Err(invalid("unsupported composition version"));
        }
        let runs = word(p, *atom, 4)?;
        if runs > MAX_SAMPLES || 8 + u64::from(runs) * 8 != atom.end - atom.start {
            return Err(invalid("invalid composition table"));
        }
        let mut index = 0usize;
        for i in 0..runs {
            let n = word(p, *atom, 8 + u64::from(i) * 8)? as usize;
            let raw = word(p, *atom, 12 + u64::from(i) * 8)?;
            if n == 0 || n > times.len() - index {
                return Err(invalid("invalid composition run"));
            }
            let offset = if hdr[0] == 1 {
                i64::from(raw as i32)
            } else {
                i64::from(raw)
            };
            for t in &mut times[index..index + n] {
                *t += offset;
            }
            index += n;
        }
        if index != times.len() {
            return Err(invalid("composition count mismatch"));
        }
    }
    spacing(&times, delta)
}

fn spacing(times: &[i64], delta: u32) -> io::Result<i64> {
    let mut sorted = times.to_vec();
    sorted.sort_unstable();
    let first = *sorted.first().ok_or_else(|| invalid("empty video"))?;
    if sorted.windows(2).any(|w| w[1] - w[0] != i64::from(delta)) {
        return Err(invalid("irregular presentation spacing"));
    }
    Ok(first)
}

// A single edit can remove encoder delay, but cannot delay or trim the presentation.
pub(super) fn edit<R: Read + Seek>(
    p: &mut Parser<R>,
    children: &[Atom],
) -> io::Result<Option<(u64, u32)>> {
    match segment(p, children)? {
        Some(s) if s.delay != 0 || s.duration == 0 => Err(invalid("unsupported edit list")),
        found => Ok(found.map(|s| (s.duration, s.start))),
    }
}

/// `delay` movie ticks of nothing, then `duration` movie ticks of media from `start`.
/// A zero duration runs to the end of the media.
#[derive(Default)]
pub(super) struct Segment {
    pub delay: u64,
    pub duration: u64,
    pub start: u32,
}

pub(super) fn segment<R: Read + Seek>(
    p: &mut Parser<R>,
    children: &[Atom],
) -> io::Result<Option<Segment>> {
    let edts: Vec<_> = children
        .iter()
        .filter(|a| &a.name == b"edts")
        .copied()
        .collect();
    if edts.len() > 1 {
        return Err(invalid("duplicate edit list"));
    }
    let Some(edts) = edts.first() else {
        return Ok(None);
    };
    let list = unique(&p.children(edts.start, edts.end)?, b"elst")?;
    let hdr = p.field::<4>(list, 0)?;
    let count = word(p, list, 4)?;
    let width = match hdr {
        [0, 0, 0, 0] => 12,
        [1, 0, 0, 0] => 20,
        _ => return Err(invalid("unsupported edit list")),
    };
    if count as usize > MAX_ENTRIES || list.end - list.start != 8 + u64::from(count) * width {
        return Err(invalid("unsupported edit list"));
    }
    let mut delay = 0u64;
    for i in 0..count {
        let at = 8 + u64::from(i) * width;
        let (duration, media) = if width == 12 {
            (
                u64::from(word(p, list, at)?),
                i64::from(word(p, list, at + 4)? as i32),
            )
        } else {
            (
                u64::from_be_bytes(p.field::<8>(list, at)?),
                i64::from_be_bytes(p.field::<8>(list, at + 8)?),
            )
        };
        if media == -1 {
            delay = delay
                .checked_add(duration)
                .ok_or_else(|| invalid("invalid edit list"))?;
            continue;
        }
        if i + 1 != count {
            return Err(invalid("edit lists with several segments are unsupported"));
        }
        let rate = p.field::<4>(list, at + width - 4)?;
        let start = u32::try_from(media).map_err(|_| invalid("invalid edit list"))?;
        if rate != [0, 1, 0, 0] {
            return Err(invalid("invalid edit list"));
        }
        return Ok(Some(Segment {
            delay,
            duration,
            start,
        }));
    }
    Err(invalid("empty edit list"))
}

pub(super) fn check_edit(
    edit: Option<(u64, u32)>,
    start: i64,
    duration: u64,
    scale: u32,
    movie_scale: u32,
) -> io::Result<()> {
    let (length, media) = edit.unwrap_or((0, 0));
    if start != i64::from(media) {
        return Err(invalid("edit does not match presentation start"));
    }
    if edit.is_some() {
        let edit_end = u128::from(length) * u128::from(scale);
        let media_end = u128::from(duration) * u128::from(movie_scale);
        let diff = edit_end.abs_diff(media_end);
        let second = u128::from(scale) * u128::from(movie_scale);
        // Some writers truncate to whole movie ticks (e.g. 600 Hz).
        // Cap the allowance at 2 ms even if the movie clock is very coarse.
        let truncated =
            edit_end < media_end && diff < u128::from(scale) && diff * 1000 <= 2 * second;
        if diff * 1000 > second && !truncated {
            return Err(invalid("trimmed edit"));
        }
    }
    Ok(())
}

// Parse ISO 14496-1 descriptor lengths; inspect only the expected nesting.
fn descriptor(data: &[u8]) -> io::Result<(u8, &[u8], &[u8])> {
    let tag = *data.first().ok_or_else(|| invalid("missing descriptor"))?;
    let mut len = 0usize;
    for i in 1..=4 {
        let b = *data.get(i).ok_or_else(|| invalid("truncated descriptor"))?;
        len = (len << 7) | usize::from(b & 0x7f);
        if b & 0x80 == 0 {
            let start = i + 1;
            let end = start + len;
            if end > data.len() {
                return Err(invalid("truncated descriptor payload"));
            }
            return Ok((tag, &data[start..end], &data[end..]));
        }
    }
    Err(invalid("invalid descriptor length"))
}

fn aac_lc(data: &[u8]) -> io::Result<&[u8]> {
    let (tag, es, _) = descriptor(data)?;
    if tag != 3 || es.len() < 3 {
        return Err(invalid("invalid ES descriptor"));
    }
    let flags = es[2];
    let mut offset = 3;
    if flags & 0x80 != 0 {
        offset += 2;
    }
    if flags & 0x40 != 0 {
        let len = *es.get(offset).ok_or_else(|| invalid("invalid ES URL"))? as usize;
        offset += 1 + len;
    }
    if flags & 0x20 != 0 {
        offset += 2;
    }
    let (tag, decoder, _) = descriptor(
        es.get(offset..)
            .ok_or_else(|| invalid("invalid ES flags"))?,
    )?;
    if tag != 4 || decoder.len() < 13 || decoder[0] != 0x40 || decoder[1] >> 2 != 5 {
        return Err(invalid("unsupported audio codec"));
    }
    let (tag, config, _) = descriptor(&decoder[13..])?;
    if tag != 5
        || config.len() < 2
        || config[0] >> 3 != 2
        || (config[0] & 7 == 7 && config[1] & 0x80 != 0)
    {
        return Err(invalid("expected AAC-LC"));
    }
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::io::Cursor;

    #[test]
    fn reduces_supported_rates_and_rejects_others() {
        for (scale, delta, num, den) in [
            (48000, 2002, 24000, 1001),
            (30000, 1001, 30000, 1001),
            (120000, 2002, 60000, 1001),
            (1000, 40, 25, 1),
        ] {
            assert_eq!(
                frame_rate(scale, delta).unwrap(),
                crate::mp4::Rate { num, den }
            );
        }
        for (scale, delta) in [(25, 2), (121, 1), (0, 1), (30, 0)] {
            assert!(frame_rate(scale, delta).is_err());
        }
    }

    #[test]
    fn accepts_multiple_constant_runs_but_rejects_vfr() {
        assert_eq!(constant_delta(&[(1, 1001), (2, 1001)]).unwrap(), 1001);
        assert!(constant_delta(&[(1, 1001), (2, 1002)]).is_err());
        assert!(constant_delta(&[]).is_err());
    }

    #[test]
    fn audio_duration_tolerance_depends_on_rate() {
        let integer = crate::mp4::Rate { num: 25, den: 1 };
        let fractional = crate::mp4::Rate {
            num: 30000,
            den: 1001,
        };
        assert!(audio_duration_matches(40040, 1000, 1001, integer));
        assert!(!audio_duration_matches(40042, 1000, 1001, integer));
        assert!(audio_duration_matches(1034, 1000, 30, fractional));
        assert!(!audio_duration_matches(1035, 1000, 30, fractional));
    }

    fn atom(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = ((data.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(name);
        out.extend(data);
        out
    }

    fn words(values: &[u32]) -> Vec<u8> {
        values.iter().flat_map(|n| n.to_be_bytes()).collect()
    }

    fn video_file() -> Vec<u8> {
        let mut file = atom(b"ftyp", b"isom\0\0\0\0");
        let offset = file.len() as u32 + 8;
        file.extend(atom(b"mdat", &[1]));
        let mut entry = vec![0; 78];
        entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut sd = words(&[0, 1]);
        sd.extend(atom(b"avc1", &entry));
        let mut stbl = atom(b"stsd", &sd);
        stbl.extend(atom(b"stts", &words(&[0, 1, 1, 1])));
        stbl.extend(atom(b"stsc", &words(&[0, 1, 1, 1, 1])));
        stbl.extend(atom(b"stsz", &words(&[0, 1, 1])));
        stbl.extend(atom(b"stco", &words(&[0, 1, offset])));
        let mut refs = words(&[0, 1]);
        refs.extend(atom(b"url ", &[0, 0, 0, 1]));
        let mut minf = atom(b"dinf", &atom(b"dref", &refs));
        minf.extend(atom(b"stbl", &stbl));
        let mut handler = vec![0; 12];
        handler[8..12].copy_from_slice(b"vide");
        let header = words(&[0, 0, 0, 25, 1]);
        let mut mdia = atom(b"mdhd", &header);
        mdia.extend(atom(b"hdlr", &handler));
        mdia.extend(atom(b"minf", &minf));
        let mut moov = atom(b"mvhd", &header);
        moov.extend(atom(b"trak", &atom(b"mdia", &mdia)));
        file.extend(atom(b"moov", &moov));
        file
    }

    #[test]
    fn inspects_video_only_and_rejects_unsupported_fractional_rate() {
        let file = video_file();
        let (track, fps, frames, audio) = inspect(&mut Cursor::new(&file)).unwrap();
        assert_eq!((track, fps, frames), (0, Rate::from(25u32), 1));
        assert!(audio.is_none());
        let mut bad = file;
        let at = bad.windows(4).position(|w| w == b"mdhd").unwrap() + 16;
        bad[at..at + 4].copy_from_slice(&25u32.to_be_bytes());
        let mdhd_duration = at + 4;
        bad[mdhd_duration..mdhd_duration + 4].copy_from_slice(&2u32.to_be_bytes());
        let stts = bad.windows(4).position(|w| w == b"stts").unwrap() + 16;
        bad[stts..stts + 4].copy_from_slice(&2u32.to_be_bytes());
        assert!(inspect(&mut Cursor::new(bad)).is_err());
    }

    #[test]
    fn accepts_aac_lc_descriptor_and_rejects_other_object_types() {
        let lc = [
            3, 22, 0, 1, 0, 4, 17, 0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 2, 0x12, 0x10,
        ];
        assert_eq!(aac_lc(&lc).unwrap(), &[0x12, 0x10]);
        let mut bad = lc;
        bad[22] = 0x2a;
        assert!(aac_lc(&bad).is_err());
        assert!(aac_lc(&lc[..19]).is_err());
    }

    #[test]
    fn coarse_movie_clock_accepts_only_sub_tick_truncation() {
        let check = |length, start, duration, clock| {
            check_edit(Some((length, start)), 2002, duration, 30000, clock)
        };
        // 1,088 pictures at 30000/1001 fps, rounded down to 600 Hz.
        assert!(check(21781, 2002, 1089088, 600).is_ok());
        assert!(check(21780, 2002, 1089088, 600).is_err());
        assert!(check(21781, 2001, 1089088, 600).is_err());
        assert!(check(21781, 2002, 1089100, 600).is_err());
        assert!(check(21782, 2002, 1089051, 600).is_err());
        assert!(check(36, 2002, 1089088, 1).is_err());
    }

    #[test]
    fn edits_require_matching_start_and_full_duration() {
        assert!(check_edit(Some((2000, 1024)), 1024, 96000, 48000, 1000).is_ok());
        assert!(check_edit(Some((1990, 1024)), 1024, 96000, 48000, 1000).is_err());
        assert!(check_edit(Some((2000, 0)), 1024, 96000, 48000, 1000).is_err());
        assert!(check_edit(None, 0, 96000, 48000, 1000).is_ok());
    }

    #[test]
    fn presentation_spacing_handles_reordering_and_rejects_gaps() {
        assert_eq!(spacing(&[20, 50, 30, 40], 10).unwrap(), 20);
        assert!(spacing(&[20, 50, 30, 41], 10).is_err());
        assert!(spacing(&[0, 0], 10).is_err());
    }
}
