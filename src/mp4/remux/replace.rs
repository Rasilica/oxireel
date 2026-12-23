//! Replace AAC while retaining the original video track and sample timing.

use super::{Atom, Parser, children, copy_range, invalid, patch_table, unique};
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;

fn box_start(data: &[u8], atom: Atom) -> io::Result<usize> {
    let start = usize::try_from(atom.start).map_err(|_| invalid("box offset overflow"))?;
    if start >= 8 && data.get(start - 4..start) == Some(atom.name.as_slice()) {
        Ok(start - 8)
    } else if start >= 16 && data.get(start - 12..start - 8) == Some(atom.name.as_slice()) {
        Ok(start - 16)
    } else {
        Err(invalid("invalid box header"))
    }
}

fn word<R: Read + Seek>(p: &mut Parser<R>, a: Atom, off: u64) -> io::Result<u32> {
    Ok(u32::from_be_bytes(p.field::<4>(a, off)?))
}

// Chunk boundaries preserve stsc and stsz; gaps may contain discarded audio.
fn chunks<R: Read + Seek>(
    p: &mut Parser<R>,
    stbl: &[Atom],
    mdat: Atom,
) -> io::Result<(Atom, Vec<(u64, u64)>)> {
    let sc = unique(stbl, b"stsc")?;
    let sz = unique(stbl, b"stsz")?;
    let offsets: Vec<_> = stbl
        .iter()
        .copied()
        .filter(|a| &a.name == b"stco" || &a.name == b"co64")
        .collect();
    if offsets.len() != 1 {
        return Err(invalid("invalid chunk offsets"));
    }
    let co = offsets[0];
    let width = if &co.name == b"stco" { 4 } else { 8 };
    let count = word(p, co, 4)?;
    let runs = word(p, sc, 4)?;
    let fixed = word(p, sz, 4)?;
    let samples = word(p, sz, 8)?;
    if count == 0
        || count > 1_000_000
        || runs == 0
        || runs > count
        || samples == 0
        || samples > 1_000_000
        || p.field::<4>(co, 0)? != [0; 4]
        || p.field::<4>(sc, 0)? != [0; 4]
        || p.field::<4>(sz, 0)? != [0; 4]
        || co.end - co.start != 8 + u64::from(count) * width
        || sc.end - sc.start != 8 + u64::from(runs) * 12
        || sz.end - sz.start
            != 12
                + if fixed == 0 {
                    u64::from(samples) * 4
                } else {
                    0
                }
    {
        return Err(invalid("invalid sample tables"));
    }
    let mut mapping = Vec::with_capacity(runs as usize);
    for i in 0..runs {
        let off = 8 + u64::from(i) * 12;
        let first = word(p, sc, off)?;
        let per = word(p, sc, off + 4)?;
        let desc = word(p, sc, off + 8)?;
        if first == 0
            || first > count
            || per == 0
            || desc != 1
            || (i == 0 && first != 1)
            || mapping.last().is_some_and(|&(prev, _)| first <= prev)
        {
            return Err(invalid("invalid sample to chunk table"));
        }
        mapping.push((first, per));
    }
    let mut result = Vec::with_capacity(count as usize);
    let (mut run, mut index) = (0usize, 0u32);
    for n in 1..=count {
        if run + 1 < mapping.len() && mapping[run + 1].0 == n {
            run += 1;
        }
        let per = mapping[run].1;
        if per > samples - index {
            return Err(invalid("sample count mismatch"));
        }
        let off = 8 + u64::from(n - 1) * width;
        let start = if width == 4 {
            u64::from(word(p, co, off)?)
        } else {
            u64::from_be_bytes(p.field::<8>(co, off)?)
        };
        let mut len = 0u64;
        for _ in 0..per {
            let size = if fixed == 0 {
                word(p, sz, 12 + u64::from(index) * 4)?
            } else {
                fixed
            };
            if size == 0 {
                return Err(invalid("empty video sample"));
            }
            len = len
                .checked_add(u64::from(size))
                .ok_or_else(|| invalid("chunk size overflow"))?;
            index += 1;
        }
        if start < mdat.start
            || start
                .checked_add(len)
                .filter(|&end| end <= mdat.end)
                .is_none()
        {
            return Err(invalid("video chunk outside media data"));
        }
        result.push((start, len));
    }
    if index != samples {
        return Err(invalid("sample count mismatch"));
    }
    Ok((co, result))
}

fn relocate_chunks(
    data: &mut [u8],
    atom: Atom,
    chunks: &[(u64, u64)],
    mut next: u64,
) -> io::Result<()> {
    let width = if &atom.name == b"stco" { 4 } else { 8 };
    for (i, &(start, len)) in chunks.iter().enumerate() {
        let entry =
            usize::try_from(atom.start).map_err(|_| invalid("offset overflow"))? + 8 + i * width;
        let target = data
            .get_mut(entry..entry + width)
            .ok_or_else(|| invalid("invalid chunk table"))?;
        // Reuse the remuxer's checked stco/co64 relocation for each compacted chunk.
        let mut one = vec![0, 0, 0, 0, 0, 0, 0, 1];
        one.extend_from_slice(target);
        let single = Atom {
            name: atom.name,
            start: 0,
            end: one.len() as u64,
        };
        patch_table(
            &mut one,
            single,
            start,
            start
                .checked_add(len)
                .ok_or_else(|| invalid("chunk overflow"))?,
            next,
        )?;
        target.copy_from_slice(&one[8..]);
        next = next
            .checked_add(len)
            .ok_or_else(|| invalid("output offset overflow"))?;
    }
    Ok(())
}

fn set_u32(data: &mut [u8], offset: u64, value: u32) -> io::Result<()> {
    let pos = usize::try_from(offset).map_err(|_| invalid("offset overflow"))?;
    data.get_mut(pos..pos + 4)
        .ok_or_else(|| invalid("truncated header"))?
        .copy_from_slice(&value.to_be_bytes());
    Ok(())
}

/// Copy the video chunks and replace any existing audio track with validated AAC.
pub(crate) fn replace_audio(
    video: &Path,
    output: &Path,
    packets: &mut (impl Read + Seek),
    audio: &crate::mp4::Audio,
) -> io::Result<()> {
    let input = File::open(video)?;
    let mut p = Parser { input, boxes: 0 };
    let end = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, end)?;
    let ftyp = unique(&top, b"ftyp")?;
    let moov = unique(&top, b"moov")?;
    let mdat = unique(&top, b"mdat")?;
    let start_of = |wanted: Atom| -> io::Result<u64> {
        let mut start = 0;
        for a in &top {
            if a.start == wanted.start {
                return Ok(start);
            }
            start = a.end;
        }
        Err(invalid("missing top level box"))
    };
    let ftyp_start = start_of(ftyp)?;
    let ftyp_size = ftyp.end - ftyp_start;
    if p.read_at::<4>(ftyp_start, ftyp.end)? == [0; 4] {
        return Err(invalid("zero-sized file type"));
    }
    let moov_start = start_of(moov)?;
    let moov_size = moov.end - moov_start;
    super::check_moov_size(moov_size)?;
    let mut data = vec![0; moov_size as usize];
    p.input.seek(SeekFrom::Start(moov_start))?;
    p.input.read_exact(&mut data)?;
    let mut m = Parser {
        input: Cursor::new(data.as_slice()),
        boxes: 0,
    };
    let root = unique(&m.children(0, moov_size)?, b"moov")?;
    let movie = children(&mut m, root)?;
    let mvhd = unique(&movie, b"mvhd")?;
    let version = m.field::<1>(mvhd, 0)?[0];
    let scale = match version {
        0 if mvhd.end - mvhd.start >= 100 => word(&mut m, mvhd, 12)?,
        1 if mvhd.end - mvhd.start >= 112 => word(&mut m, mvhd, 20)?,
        _ => return Err(invalid("invalid movie header")),
    };
    let mut found = None;
    for track in movie.iter().filter(|a| &a.name == b"trak") {
        let track_boxes = children(&mut m, *track)?;
        let mdia = unique(&track_boxes, b"mdia")?;
        let media = children(&mut m, mdia)?;
        let handler = m.field::<4>(unique(&media, b"hdlr")?, 8)?;
        if &handler != b"vide" {
            continue;
        }
        if found.is_some() {
            return Err(invalid("multiple video tracks"));
        }
        let tkhd = unique(&track_boxes, b"tkhd")?;
        let (id_offset, ticks) = match m.field::<1>(tkhd, 0)?[0] {
            0 => (12, u64::from(word(&mut m, tkhd, 20)?)),
            1 => (20, u64::from_be_bytes(m.field::<8>(tkhd, 28)?)),
            _ => return Err(invalid("invalid track header")),
        };
        let minf = unique(&media, b"minf")?;
        let stbl = unique(&children(&mut m, minf)?, b"stbl")?;
        let boxes = children(&mut m, stbl)?;
        let (table, ranges) = chunks(&mut m, &boxes, mdat)?;
        found = Some((*track, tkhd, id_offset, ticks, table, ranges));
    }
    let (track, tkhd, id_offset, ticks, table, ranges) =
        found.ok_or_else(|| invalid("missing video track"))?;
    let ticks = u32::try_from(ticks).map_err(|_| invalid("video duration too large"))?;
    if ticks == 0 {
        return Err(invalid("empty video duration"));
    }
    let duration = crate::mp4::mux::audio::validate(audio, ticks, scale)?;
    let start = ftyp_size
        .checked_add(16)
        .ok_or_else(|| invalid("output offset overflow"))?;
    let audio_offset = ranges
        .iter()
        .try_fold(start, |n, &(_, len)| n.checked_add(len))
        .ok_or_else(|| invalid("output offset overflow"))?;
    let audio_size = audio
        .samples
        .iter()
        .try_fold(0u64, |n, &(_, len)| n.checked_add(u64::from(len)))
        .ok_or_else(|| invalid("audio size overflow"))?;
    let mdat_size = audio_offset
        .checked_add(audio_size)
        .and_then(|n| n.checked_sub(ftyp_size))
        .ok_or_else(|| invalid("media size overflow"))?;
    let mvhd_start = box_start(&data, mvhd)?;
    let track_start = box_start(&data, track)?;

    relocate_chunks(&mut data, table, &ranges, start)?;
    set_u32(&mut data, tkhd.start + id_offset, 1)?;
    set_u32(&mut data, mvhd.end - 4, 3)?;
    let audio_track = crate::mp4::mux::audio::track(audio, audio_offset, duration, ticks);
    let movie_size = 8usize
        .checked_add(mvhd.end as usize - mvhd_start)
        .and_then(|n| n.checked_add(track.end as usize - track_start))
        .and_then(|n| n.checked_add(audio_track.len()))
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| invalid("movie size overflow"))?;
    // Rewrap retained boxes so a zero-sized input box cannot consume following siblings.
    let mut movie_data = Vec::with_capacity(movie_size as usize);
    movie_data.extend_from_slice(&movie_size.to_be_bytes());
    movie_data.extend_from_slice(b"moov");
    for (at, atom) in [(mvhd_start, mvhd), (track_start, track)] {
        let mut part = data[at..atom.end as usize].to_vec();
        if part[..4] == [0; 4] {
            let len = u32::try_from(part.len()).map_err(|_| invalid("box size overflow"))?;
            part[..4].copy_from_slice(&len.to_be_bytes());
        }
        movie_data.extend_from_slice(&part);
    }
    movie_data.extend_from_slice(&audio_track);
    let mut out = File::create_new(output)?;
    copy_range(&mut p.input, &mut out, ftyp_start, ftyp_size)?;
    out.write_all(&1u32.to_be_bytes())?;
    out.write_all(b"mdat")?;
    out.write_all(&mdat_size.to_be_bytes())?;
    for (pos, len) in ranges {
        copy_range(&mut p.input, &mut out, pos, len)?;
    }
    for &(pos, len) in &audio.samples {
        packets.seek(SeekFrom::Start(pos))?;
        if io::copy(&mut (&mut *packets).take(u64::from(len)), &mut out)? != u64::from(len) {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated audio sample",
            ));
        }
    }
    out.write_all(&movie_data)?;
    out.flush()
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_interleaved_chunks_without_copying_gaps() {
        let chunks = vec![(100, 3), (110, 2), (120, 4)];
        let mut table = vec![0, 0, 0, 0, 0, 0, 0, 3];
        for offset in [100u32, 110, 120] {
            table.extend(offset.to_be_bytes());
        }
        let atom = Atom {
            name: *b"stco",
            start: 0,
            end: table.len() as u64,
        };
        relocate_chunks(&mut table, atom, &chunks, 40).unwrap();
        assert_eq!(&table[8..], &[0, 0, 0, 40, 0, 0, 0, 43, 0, 0, 0, 45]);
    }

    #[test]
    fn rejects_chunk_offset_overflow() {
        let mut table = vec![0, 0, 0, 0, 0, 0, 0, 2];
        table.extend(1u32.to_be_bytes());
        table.extend(2u32.to_be_bytes());
        let atom = Atom {
            name: *b"stco",
            start: 0,
            end: table.len() as u64,
        };
        assert!(relocate_chunks(&mut table, atom, &[(1, 2), (2, 1)], u64::from(u32::MAX)).is_err());
    }

    #[test]
    fn relocates_co64_offsets_above_four_gibibytes() {
        let mut table = vec![0, 0, 0, 0, 0, 0, 0, 2];
        table.extend(100u64.to_be_bytes());
        table.extend(200u64.to_be_bytes());
        let atom = Atom {
            name: *b"co64",
            start: 0,
            end: table.len() as u64,
        };
        let first = u64::from(u32::MAX) + 5;
        relocate_chunks(&mut table, atom, &[(100, 3), (200, 2)], first).unwrap();
        assert_eq!(u64::from_be_bytes(table[8..16].try_into().unwrap()), first);
        assert_eq!(
            u64::from_be_bytes(table[16..24].try_into().unwrap()),
            first + 3
        );
    }

    #[test]
    fn replaces_audio_and_preserves_video_samples() {
        use crate::mp4::{Audio, mux::Muxer};
        let mut entry = 36u32.to_be_bytes().to_vec();
        entry.extend_from_slice(b"mp4a");
        entry.extend_from_slice(&[0; 28]);
        entry[14..16].copy_from_slice(&1u16.to_be_bytes());
        let audio = Audio {
            entry,
            asc: vec![],
            samples: vec![(0, 8)],
            runs: vec![(1, 80)],
            scale: 1000,
            priming: 0,
        };
        let mut source = Cursor::new(Vec::new());
        let mut mux = Muxer::new(&mut source, 320, 240, 25u32).unwrap();
        mux.push(&[
            0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0xaa, 0, 0, 1, 0x68, 0xbb, 0, 0, 1, 0x65, 0xcc,
        ])
        .unwrap();
        mux.push(&[0, 0, 1, 0x41, 0xdd]).unwrap();
        mux.finish_audio(&mut Cursor::new(b"OLD_AAC!"), &audio)
            .unwrap();
        let original = source.into_inner();
        let dir = std::env::temp_dir().join(format!(
            "oxireel-replace-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&dir).unwrap();
        let input = dir.join("input.mp4");
        let output = dir.join("output.mp4");
        std::fs::write(&input, &original).unwrap();
        replace_audio(&input, &output, &mut Cursor::new(b"NEW_AAC!"), &audio).unwrap();
        let result = std::fs::read(&output).unwrap();
        assert!(!result.windows(8).any(|bytes| bytes == b"OLD_AAC!"));
        for index in 0..2 {
            let mut old = Vec::new();
            let mut new = Vec::new();
            crate::mp4::demux::extract(Cursor::new(&original), &mut old, 0, index).unwrap();
            crate::mp4::demux::extract(Cursor::new(&result), &mut new, 0, index).unwrap();
            assert_eq!(old, new);
        }
        let mut new_audio = Vec::new();
        crate::mp4::demux::extract(Cursor::new(&result), &mut new_audio, 1, 0).unwrap();
        assert_eq!(new_audio, b"NEW_AAC!");
        assert_eq!(
            crate::mp4::probe(Cursor::new(&result))
                .unwrap()
                .tracks
                .len(),
            2
        );
        std::fs::remove_dir_all(dir).unwrap();
    }
}
