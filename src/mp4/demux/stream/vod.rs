//! Single rendition VOD using the same fragment writer as stream.
use super::*;
use std::{
    fs::{self, File},
    io::{BufReader, BufWriter},
    path::Path,
};
type Source = Parser<BufReader<File>>;
struct Segment {
    start: u64,
    duration: u64,
    range: std::ops::Range<usize>,
}
struct Media {
    track: Track,
    atom: Atom,
    segments: Vec<Segment>,
    codec: String,
    kind: &'static str,
}

fn split(track: &Track, video: Option<&Media>, priming: u32) -> io::Result<Vec<Segment>> {
    let scale = u64::from(track.scale);
    let mut result = Vec::new();
    let mut start = 0;
    let mut time = 0u64;
    let mut first = 0;
    if !track.samples.first().is_some_and(|s| s.sync) {
        return Err(invalid("missing initial keyframe"));
    }
    for (i, s) in track.samples.iter().enumerate() {
        let cut = if let Some(v) = video {
            v.segments.get(result.len() + 1).is_some_and(|next| {
                u128::from(time.saturating_sub(u64::from(priming))) * u128::from(v.track.scale)
                    >= u128::from(next.start) * u128::from(scale)
            })
        } else {
            s.sync && time - start >= scale * 2
        };
        if cut {
            if result.len() >= 50000 {
                return Err(invalid("too many segments"));
            }
            result.push(Segment {
                start,
                duration: time - start,
                range: first..i,
            });
            first = i;
            start = time;
        }
        time += u64::from(s.duration);
    }
    result.push(Segment {
        start,
        duration: time - start,
        range: first..track.samples.len(),
    });
    if let Some(v) = video {
        let end = v.segments.last().ok_or_else(|| invalid("empty video"))?;
        let delta = (u128::from(time.saturating_sub(u64::from(priming)))
            * u128::from(v.track.scale))
        .abs_diff(u128::from(end.start + end.duration) * u128::from(scale));
        if result.len() != v.segments.len()
            || delta * 10 > u128::from(scale) * u128::from(v.track.scale)
        {
            return Err(invalid("audio and video durations differ"));
        }
    }
    Ok(result)
}

fn write_part(
    p: &mut Source,
    out: &mut impl Write,
    media: &Media,
    i: usize,
    seq: u32,
) -> io::Result<()> {
    let seg = &media.segments[i];
    let samples = &media.track.samples[seg.range.clone()];
    let payload: u64 = samples.iter().map(|s| u64::from(s.size)).sum();
    let size = u32::try_from(payload + 8).map_err(|_| invalid("segment too large"))?;
    out.write_all(&fragment(media.track.id, seq, seg.start, samples)?)?;
    out.write_all(&size.to_be_bytes())?;
    out.write_all(b"mdat")?;
    for sample in samples {
        p.input.seek(SeekFrom::Start(sample.pos))?;
        let len = u64::from(sample.size);
        if io::copy(&mut (&mut p.input).take(len), out)? != len {
            return Err(invalid("short sample"));
        }
    }
    Ok(())
}

fn hls(p: &mut Source, dir: &Path, moov: Atom, media: &[Media]) -> io::Result<()> {
    let ids = media.iter().map(|m| m.track.id);
    let mut init = boxed(b"ftyp", b"iso6\0\0\0\0iso6mp41")?;
    init.extend(movie(p, moov, ids, None, true)?);
    fs::write(dir.join("init.mp4"), init)?;
    let video = &media[0];
    let scale = u64::from(video.track.scale);
    let max = video
        .segments
        .iter()
        .map(|s| s.duration.div_ceil(scale))
        .max()
        .unwrap_or(1);
    let mut playlist = format!(
        "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:{max}\n#EXT-X-PLAYLIST-TYPE:VOD\n#EXT-X-MAP:URI=\"init.mp4\"\n"
    );
    let mut seq = 1;
    for (i, seg) in video.segments.iter().enumerate() {
        let name = format!("segment-{}.m4s", i + 1);
        let mut out = BufWriter::new(File::create_new(dir.join(&name))?);
        for m in media {
            write_part(p, &mut out, m, i, seq)?;
            seq += 1;
        }
        out.flush()?;
        playlist.push_str(&format!(
            "#EXTINF:{:.8},\n{name}\n",
            seg.duration as f64 / scale as f64
        ));
    }
    playlist.push_str("#EXT-X-ENDLIST\n");
    fs::write(dir.join("index.m3u8"), playlist)
}

fn dash(
    p: &mut Source,
    dir: &Path,
    moov: Atom,
    media: &[Media],
    dimensions: (u32, u32),
) -> io::Result<()> {
    let duration = media[0].segments.iter().map(|s| s.duration).sum::<u64>() as f64
        / f64::from(media[0].track.scale);
    let mut xml = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" profiles="urn:mpeg:dash:profile:isoff-live:2011" minBufferTime="PT2S" mediaPresentationDuration="PT{duration:.8}S"><Period start="PT0S">"#
    );
    for m in media {
        let kind = m.kind;
        let scale = m.track.scale;
        let mut init = boxed(b"ftyp", b"iso6\0\0\0\0iso6mp41dash")?;
        init.extend(movie(p, moov, [m.track.id], Some(m.atom), true)?);
        fs::write(dir.join(format!("{kind}-init.mp4")), init)?;
        let mut timeline = String::new();
        let mut peak = 0;
        for (i, s) in m.segments.iter().enumerate() {
            let file = dir.join(format!("{kind}-{}.m4s", i + 1));
            let mut out = BufWriter::new(File::create_new(&file)?);
            write_part(p, &mut out, m, i, i as u32 + 1)?;
            out.flush()?;
            peak = peak.max(
                (u128::from(out.get_ref().metadata()?.len()) * 8 * u128::from(scale))
                    .div_ceil(u128::from(s.duration)),
            );
            timeline.push_str(&format!(r#"<S t="{}" d="{}"/>"#, s.start, s.duration));
        }
        let attrs = if kind == "video" {
            format!(r#"width="{}" height="{}""#, dimensions.0, dimensions.1)
        } else {
            format!(r#"audioSamplingRate="{scale}""#)
        };
        xml.push_str(&format!(r#"<AdaptationSet contentType="{kind}" mimeType="{kind}/mp4"><Representation id="{kind}" codecs="{}" bandwidth="{peak}" {attrs}><SegmentTemplate timescale="{scale}" initialization="{kind}-init.mp4" media="{kind}-$Number$.m4s" startNumber="1"><SegmentTimeline>{timeline}</SegmentTimeline></SegmentTemplate></Representation></AdaptationSet>"#,m.codec));
    }
    xml.push_str("</Period></MPD>\n");
    fs::write(dir.join("index.mpd"), xml)
}

fn avc(p: &mut Source, index: u32) -> io::Result<String> {
    let (_, boxes, _, _) = track_tables(p, index)?;
    let sd = unique(&boxes, b"stsd")?;
    let entry = unique(&p.children(sd.start + 8, sd.end)?, b"avc1")?;
    let config = unique(&p.children(entry.start + 78, entry.end)?, b"avcC")?;
    let [ver, a, b, c] = p.field::<4>(config, 0)?;
    if ver != 1 {
        return Err(invalid("invalid AVC config"));
    }
    Ok(format!("avc1.{a:02x}{b:02x}{c:02x}"))
}

/// Package one CFR AVC track and optional AAC-LC into a new VOD directory.
pub fn package(input: &Path, output: &Path, dash_output: bool) -> io::Result<()> {
    if !fs::metadata(input)?.is_file() {
        return Err(invalid("expected regular file"));
    }
    let mut input = BufReader::new(File::open(input)?);
    let (index, _, _, audio) = native::inspect(&mut input)?;
    let info = crate::mp4::probe(&mut input)?;
    let video = info
        .tracks
        .iter()
        .find(|t| t.kind == "video")
        .ok_or_else(|| invalid("missing video"))?;
    let dimensions = video
        .width
        .zip(video.height)
        .ok_or_else(|| invalid("missing dimensions"))?;
    let mut p = Parser { input, boxes: 0 };
    let end = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, end)?;
    let moov = unique(&top, b"moov")?;
    if moov.end - moov.start > MAX_METADATA || top.iter().any(|a| &a.name == b"moof") {
        return Err(invalid("expected regular MP4"));
    }
    let atoms: Vec<_> = p
        .children(moov.start, moov.end)?
        .into_iter()
        .filter(|a| &a.name == b"trak")
        .collect();
    let atom = atoms[index as usize];
    let track = read_track(&mut p, index, atom)?;
    let segments = split(&track, None, 0)?;
    let mut media = vec![Media {
        track,
        atom,
        segments,
        codec: avc(&mut p, index)?,
        kind: "video",
    }];
    if let Some(a) = audio {
        let atom = atoms[1 - index as usize];
        let track = read_track(&mut p, 1 - index, atom)?;
        if track.id == media[0].track.id {
            return Err(invalid("duplicate track id"));
        }
        let segments = split(&track, Some(&media[0]), a.priming)?;
        media.push(Media {
            track,
            atom,
            segments,
            codec: "mp4a.40.2".into(),
            kind: "audio",
        });
    }
    crate::package::in_new_directory(output, |dir| {
        if dash_output {
            dash(&mut p, dir, moov, &media, dimensions)
        } else {
            hls(&mut p, dir, moov, &media)
        }
    })
}
