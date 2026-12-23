//! Sample extraction from non-fragmented MP4 files.

use super::{Atom, MAX_ENTRIES, MAX_TRACKS, Parser, invalid, unique};
mod avc;
pub(crate) use avc::{AvcIndex, avc_index};
pub(crate) mod hevc;
pub(crate) mod native;
pub(crate) mod stream;
pub(crate) mod timeline;
mod timing;
use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom, Write};

// Bounds both memory and the amount of table work performed per extraction.
const MAX_SAMPLES: u32 = 1_000_000;

fn word<R: Read + Seek>(p: &mut Parser<R>, a: Atom, off: u64) -> io::Result<u32> {
    Ok(u32::from_be_bytes(p.field::<4>(a, off)?))
}

fn table<R: Read + Seek>(
    p: &mut Parser<R>,
    a: Atom,
    header: u64,
    count: u32,
    width: u64,
) -> io::Result<()> {
    if p.field::<4>(a, 0)? != [0; 4]
        || count > MAX_SAMPLES
        || header.checked_add(u64::from(count) * width) != Some(a.end - a.start)
    {
        return Err(invalid("invalid sample table"));
    }
    Ok(())
}

fn descriptions<R: Read + Seek>(
    p: &mut Parser<R>,
    minf: &[Atom],
    stbl: &[Atom],
) -> io::Result<u32> {
    let dinf = unique(minf, b"dinf")?;
    let refs = unique(&p.children(dinf.start, dinf.end)?, b"dref")?;
    let ref_count = word(p, refs, 4)?;
    if p.field::<4>(refs, 0)? != [0; 4] || ref_count == 0 || ref_count as usize > MAX_ENTRIES {
        return Err(invalid("invalid data references"));
    }
    let entries = p.children(refs.start + 8, refs.end)?;
    if entries.len() != ref_count as usize {
        return Err(invalid("data reference count mismatch"));
    }
    for entry in entries {
        // AVFoundation writes QuickTime's `alis` with the same self-contained flag.
        if !matches!(&entry.name, b"url " | b"alis")
            || entry.end - entry.start != 4
            || p.field::<4>(entry, 0)? != [0, 0, 0, 1]
        {
            return Err(invalid("external data reference"));
        }
    }
    let sd = unique(stbl, b"stsd")?;
    let count = word(p, sd, 4)?;
    if p.field::<4>(sd, 0)? != [0; 4] || count == 0 || count as usize > MAX_ENTRIES {
        return Err(invalid("invalid sample descriptions"));
    }
    let entries = p.children(sd.start + 8, sd.end)?;
    if entries.len() != count as usize {
        return Err(invalid("sample description count mismatch"));
    }
    for entry in entries {
        let reference = u16::from_be_bytes(p.field::<2>(entry, 6)?) as u32;
        if reference == 0 || reference > ref_count {
            return Err(invalid("invalid sample data reference"));
        }
        if &entry.name == b"encv" || &entry.name == b"enca" {
            return Err(invalid("encrypted samples unsupported"));
        }
    }
    Ok(count)
}

/// Writes the exact bytes of a single sample. Track and sample indices are zero-based;
/// tracks are ordered as `trak` boxes and samples are ordered by decode position.
/// Rejects fragmented or externally referenced media and tables exceeding one million entries.
pub fn extract(
    input: impl Read + Seek,
    mut output: impl Write,
    track: u32,
    sample: u32,
) -> io::Result<()> {
    let mut p = Parser { input, boxes: 0 };
    let (mdat, boxes, descriptions, _) = track_tables(&mut p, track)?;
    let layout = layout(&mut p, &boxes, descriptions)?;
    let (pos, size) = locate(&mut p, mdat, layout, sample)?;
    p.input.seek(SeekFrom::Start(pos))?;
    if io::copy(&mut p.input.take(u64::from(size)), &mut output)? != u64::from(size) {
        return Err(Error::new(ErrorKind::UnexpectedEof, "short sample"));
    }
    Ok(())
}

fn track_tables<R: Read + Seek>(
    p: &mut Parser<R>,
    track: u32,
) -> io::Result<(Atom, Vec<Atom>, u32, [u8; 4])> {
    let end = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, end)?;
    let ftyp = unique(&top, b"ftyp")?;
    if ftyp.end - ftyp.start < 8 || (ftyp.end - ftyp.start) % 4 != 0 {
        return Err(invalid("invalid file type"));
    }
    if top.iter().any(|a| &a.name == b"moof") {
        return Err(invalid("fragmented MP4 unsupported"));
    }
    let mdat = unique(&top, b"mdat")?;
    let moov = unique(&top, b"moov")?;
    let movie = p.children(moov.start, moov.end)?;
    if movie.iter().any(|a| &a.name == b"mvex") {
        return Err(invalid("fragmented MP4 unsupported"));
    }
    let tracks: Vec<_> = movie
        .iter()
        .filter(|a| &a.name == b"trak")
        .copied()
        .collect();
    if tracks.len() > MAX_TRACKS {
        return Err(invalid("too many tracks"));
    }
    let track = *tracks
        .get(track as usize)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "track index out of range"))?;
    let mdia = unique(&p.children(track.start, track.end)?, b"mdia")?;
    let media = p.children(mdia.start, mdia.end)?;
    let handler = p.field::<4>(unique(&media, b"hdlr")?, 8)?;
    if &handler != b"soun" && &handler != b"vide" {
        return Err(invalid("unsupported track type"));
    }
    let minf = unique(&media, b"minf")?;
    let media_info = p.children(minf.start, minf.end)?;
    let stbl = unique(&media_info, b"stbl")?;
    let boxes = p.children(stbl.start, stbl.end)?;
    let descriptions = descriptions(p, &media_info, &boxes)?;
    Ok((mdat, boxes, descriptions, handler))
}

struct Layout {
    co: Atom,
    sz: Atom,
    width: u64,
    chunks: u32,
    samples: u32,
    constant: u32,
    mapping: Vec<(u32, u32)>,
}

fn layout<R: Read + Seek>(
    p: &mut Parser<R>,
    boxes: &[Atom],
    descriptions: u32,
) -> io::Result<Layout> {
    let sc = unique(boxes, b"stsc")?;
    let sz = unique(boxes, b"stsz")?;
    let offsets: Vec<_> = boxes
        .iter()
        .filter(|a| &a.name == b"stco" || &a.name == b"co64")
        .copied()
        .collect();
    if offsets.len() != 1 {
        return Err(invalid("invalid chunk offset tables"));
    }
    let co = offsets[0];
    let width = if &co.name == b"stco" { 4 } else { 8 };
    let chunks = word(p, co, 4)?;
    table(p, co, 8, chunks, width)?;
    let runs = word(p, sc, 4)?;
    table(p, sc, 8, runs, 12)?;
    let constant = word(p, sz, 4)?;
    let samples = word(p, sz, 8)?;
    if samples > MAX_SAMPLES {
        return Err(invalid("too many samples"));
    }
    table(p, sz, 12, if constant == 0 { samples } else { 0 }, 4)?;
    if chunks == 0 || runs == 0 || runs > chunks || samples == 0 {
        return Err(invalid("empty sample table"));
    }
    let mut mapping = Vec::with_capacity(runs as usize);
    for i in 0..runs {
        let base = 8 + u64::from(i) * 12;
        let first = word(p, sc, base)?;
        let count = word(p, sc, base + 4)?;
        let desc = word(p, sc, base + 8)?;
        if first == 0
            || first > chunks
            || count == 0
            || desc == 0
            || desc > descriptions
            || (i == 0 && first != 1)
            || mapping.last().is_some_and(|&(prev, _)| first <= prev)
        {
            return Err(invalid("invalid sample to chunk table"));
        }
        mapping.push((first, count));
    }
    Ok(Layout {
        co,
        sz,
        width,
        chunks,
        samples,
        constant,
        mapping,
    })
}

fn locate<R: Read + Seek>(
    p: &mut Parser<R>,
    mdat: Atom,
    layout: Layout,
    sample: u32,
) -> io::Result<(u64, u32)> {
    let mut selected = None;
    walk(p, mdat, layout, |index, pos, size| {
        if index == sample {
            selected = Some((pos, size));
        }
        Ok(())
    })?;
    selected.ok_or_else(|| Error::new(ErrorKind::InvalidInput, "sample index out of range"))
}

fn walk<R: Read + Seek>(
    p: &mut Parser<R>,
    mdat: Atom,
    layout: Layout,
    mut visit: impl FnMut(u32, u64, u32) -> io::Result<()>,
) -> io::Result<()> {
    let Layout {
        co,
        sz,
        width,
        chunks,
        samples,
        constant,
        mapping,
    } = layout;
    let mut run = 0usize;
    let mut index = 0u32;
    for chunk in 1..=chunks {
        while run + 1 < mapping.len() && mapping[run + 1].0 <= chunk {
            run += 1;
        }
        let count = mapping[run].1;
        if count > samples - index {
            return Err(invalid("sample count mismatch"));
        }
        let off = 8 + u64::from(chunk - 1) * width;
        let mut pos = if width == 4 {
            u64::from(word(p, co, off)?)
        } else {
            u64::from_be_bytes(p.field::<8>(co, off)?)
        };
        if pos < mdat.start || pos > mdat.end {
            return Err(invalid("chunk outside media data"));
        }
        for _ in 0..count {
            let size = if constant == 0 {
                word(p, sz, 12 + u64::from(index) * 4)?
            } else {
                constant
            };
            let next = pos
                .checked_add(u64::from(size))
                .filter(|&n| n <= mdat.end)
                .ok_or_else(|| invalid("chunk exceeds media data"))?;
            visit(index, pos, size)?;
            pos = next;
            index += 1;
        }
    }
    if index != samples {
        return Err(invalid("sample count mismatch"));
    }
    Ok(())
}

const MAX_SAMPLE_BYTES: usize = 16 * 1024 * 1024;

/// Visits AVC samples in decode order, with their zero-based presentation rank.
pub(crate) fn avc_samples(
    input: impl Read + Seek,
    track: u32,
    mut visit: impl FnMut(&[u8], u32) -> io::Result<()>,
) -> io::Result<()> {
    avc_owned(input, track, |data, rank, _, _| visit(&data, rank))
}

pub(crate) fn avc_owned(
    input: impl Read + Seek,
    track: u32,
    mut visit: impl FnMut(Vec<u8>, u32, &[u8], (u16, u16)) -> io::Result<()>,
) -> io::Result<()> {
    let mut input = input;
    let index = avc_index(&mut input, track)?;
    for (i, &rank) in index.ranks.iter().enumerate() {
        visit(
            index.read(&mut input, i, i == 0)?,
            rank,
            &index.prefix,
            index.dimensions,
        )?;
    }
    Ok(())
}

/// Finds the last sample at or before display rank `first` that `key` accepts as needing no
/// earlier sample, or sample 0.
fn restart(
    ranks: &[u32],
    first: usize,
    mut key: impl FnMut(usize) -> io::Result<bool>,
) -> io::Result<usize> {
    // Every sample before a restart must also be displayed before it.
    let mut next = 0;
    let mut candidates = Vec::new();
    for (i, &rank) in ranks.iter().enumerate() {
        if rank >= next {
            next = rank + 1;
            if rank as usize <= first {
                candidates.push(i);
            }
        }
    }
    for i in candidates.into_iter().rev() {
        if i == 0 || key(i)? {
            return Ok(i);
        }
    }
    Ok(0)
}

/// Applies `slice` to the NAL header bytes of a sample until one of them is a slice, and
/// returns whether that slice belongs to a keyframe.
fn is_key(
    input: &mut (impl Read + Seek),
    (mut pos, size): (u64, u32),
    width: usize,
    slice: impl Fn(u8) -> Option<bool>,
) -> io::Result<bool> {
    let end = pos + u64::from(size); // checked by walk()
    // Long runs of metadata are legal but too expensive to probe.
    for _ in 0..32 {
        if pos == end {
            return Ok(false);
        }
        if end - pos <= width as u64 {
            return Err(invalid("truncated NAL header"));
        }
        input.seek(SeekFrom::Start(pos))?;
        let mut buf = [0u8; 5];
        input.read_exact(&mut buf[4 - width..])?;
        let len = u64::from(u32::from_be_bytes(buf[..4].try_into().unwrap()));
        pos += width as u64;
        if len == 0 || len > end - pos {
            return Err(invalid("invalid NAL length"));
        }
        if let Some(key) = slice(buf[4]) {
            return Ok(key);
        }
        pos += len;
    }
    Ok(false)
}

fn sample_nal(sample: &[u8], width: usize) -> io::Result<&[u8]> {
    let header = sample
        .get(..width)
        .ok_or_else(|| invalid("truncated NAL length"))?;
    let len = header
        .iter()
        .fold(0usize, |n, &b| (n << 8) | usize::from(b));
    let nal = sample[width..]
        .get(..len)
        .ok_or_else(|| invalid("invalid NAL length"))?;
    if invalid_nal(nal) || matches!(nal[0] & 0x1f, 0 | 7 | 8 | 13 | 24..=31) {
        return Err(invalid("invalid or in-band parameter set NAL"));
    }
    Ok(nal)
}

pub(crate) fn append_nals(
    mut sample: &[u8],
    nal_width: usize,
    annex: &mut Vec<u8>,
) -> io::Result<()> {
    while !sample.is_empty() {
        let nal = sample_nal(sample, nal_width)?;
        annex.extend_from_slice(&[0, 0, 0, 1]);
        annex.extend_from_slice(nal);
        sample = &sample[nal_width + nal.len()..];
    }
    Ok(())
}

// An embedded start code would become an extra NAL after Annex-B conversion.
fn invalid_nal(nal: &[u8]) -> bool {
    nal.is_empty() || nal[0] & 0x80 != 0 || nal.windows(3).any(|w| w == [0, 0, 1])
}

pub(crate) fn avc_config(data: &[u8]) -> io::Result<(usize, Vec<u8>)> {
    if data.len() < 7 || data[0] != 1 || data[4] & 0xfc != 0xfc || data[5] & 0xe0 != 0xe0 {
        return Err(invalid("invalid AVC configuration"));
    }
    let width = usize::from((data[4] & 3) + 1);
    if width == 3 {
        return Err(invalid("invalid AVC NAL length width"));
    }
    let mut cursor = 6;
    let mut prefix = Vec::new();
    let sps_count = data[5] & 31;
    if sps_count == 0 {
        return Err(invalid("missing AVC SPS"));
    }
    parameter_sets(data, &mut cursor, sps_count, 7, &mut prefix)?;
    let pps_count = *data
        .get(cursor)
        .ok_or_else(|| invalid("missing AVC PPS count"))?;
    cursor += 1;
    if pps_count == 0 {
        return Err(invalid("missing AVC PPS"));
    }
    parameter_sets(data, &mut cursor, pps_count, 8, &mut prefix)?;
    if cursor != data.len() {
        if !matches!(
            data[1],
            44 | 83 | 86 | 100 | 110 | 118 | 122 | 128 | 134 | 135 | 138 | 139 | 144 | 244
        ) || data.len() - cursor < 4
            || data[cursor] & 0xfc != 0xfc
            || data[cursor + 1] & 0xf8 != 0xf8
            || data[cursor + 2] & 0xf8 != 0xf8
        {
            return Err(invalid("invalid AVC configuration extension"));
        }
        let count = data[cursor + 3];
        cursor += 4;
        let mut extension = Vec::new();
        parameter_sets(data, &mut cursor, count, 13, &mut extension)?;
        prefix.extend(extension);
    }
    if cursor != data.len() {
        return Err(invalid("trailing AVC configuration data"));
    }
    Ok((width, prefix))
}

fn parameter_sets(
    data: &[u8],
    cursor: &mut usize,
    count: u8,
    kind: u8,
    out: &mut Vec<u8>,
) -> io::Result<()> {
    for _ in 0..count {
        let length = data
            .get(*cursor..*cursor + 2)
            .ok_or_else(|| invalid("truncated AVC parameter length"))?;
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        *cursor += 2;
        let end = cursor
            .checked_add(length)
            .filter(|&n| n <= data.len())
            .ok_or_else(|| invalid("truncated AVC parameter set"))?;
        let nal = &data[*cursor..end];
        if invalid_nal(nal) || nal[0] & 0x1f != kind {
            return Err(invalid("invalid AVC parameter set"));
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nal);
        *cursor = end;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend(name);
        v.extend(body);
        v
    }
    fn table(name: &[u8; 4], values: &[u32]) -> Vec<u8> {
        let mut data = vec![0; 4];
        for value in values {
            data.extend(value.to_be_bytes());
        }
        atom(name, &data)
    }
    fn file() -> Vec<u8> {
        let mut file = atom(b"ftyp", b"isom\0\0\0\0");
        let start = file.len() as u32 + 8;
        file.extend(atom(b"mdat", b"abbcccdddd"));
        let mut entry = vec![0; 28];
        entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        let mut sd = vec![0; 4];
        sd.extend(1u32.to_be_bytes());
        sd.extend(atom(b"mp4a", &entry));
        let mut stbl = atom(b"stsd", &sd);
        stbl.extend(table(b"stsc", &[2, 1, 2, 1, 2, 1, 1]));
        stbl.extend(table(b"stco", &[3, start, start + 3, start + 6]));
        stbl.extend(table(b"stsz", &[0, 4, 1, 2, 3, 4]));
        let mut refs = vec![0; 4];
        refs.extend(1u32.to_be_bytes());
        refs.extend(atom(b"url ", &[0, 0, 0, 1]));
        let mut minf = atom(b"dinf", &atom(b"dref", &refs));
        minf.extend(atom(b"stbl", &stbl));
        let mut handler = vec![0; 12];
        handler[8..12].copy_from_slice(b"soun");
        let mut mdia = atom(b"hdlr", &handler);
        mdia.extend(atom(b"minf", &minf));
        file.extend(atom(b"moov", &atom(b"trak", &atom(b"mdia", &mdia))));
        file
    }
    fn run(file: &[u8], track: u32, sample: u32) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        extract(Cursor::new(file), &mut out, track, sample)?;
        Ok(out)
    }
    fn set(file: &mut [u8], name: &[u8; 4], offset: usize, value: u32) {
        let p = file.windows(4).position(|w| w == name).unwrap() + 4 + offset;
        file[p..p + 4].copy_from_slice(&value.to_be_bytes());
    }
    #[test]
    fn extracts_variable_chunks_in_decode_order() {
        let file = file();
        for (n, expected) in [b"a".as_slice(), b"bb", b"ccc", b"dddd"].iter().enumerate() {
            assert_eq!(run(&file, 0, n as u32).unwrap(), *expected);
        }
        assert!(run(&file, 1, 0).is_err());
        assert!(run(&file, 0, 4).is_err());
    }
    #[test]
    fn accepts_co64_and_fixed_sample_sizes() {
        let mut f = file();
        let pos = f.windows(4).position(|w| w == b"stsz").unwrap();
        // Use equal-size samples while preserving all chunk boundaries.
        let body = pos + 4;
        f[body + 4..body + 8].copy_from_slice(&1u32.to_be_bytes());
        f.drain(body + 12..body + 28);
        for name in [b"stsz", b"stbl", b"minf", b"mdia", b"trak", b"moov"] {
            let at = f.windows(4).position(|w| w == name).unwrap() - 4;
            let size = u32::from_be_bytes(f[at..at + 4].try_into().unwrap()) - 16;
            f[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
        assert_eq!(run(&f, 0, 1).unwrap(), b"b");
        let at = f.windows(4).position(|w| w == b"stco").unwrap() - 4;
        let mut offsets = Vec::new();
        for i in 0..3 {
            let p = at + 16 + i * 4;
            offsets.extend(
                u64::from(u32::from_be_bytes(f[p..p + 4].try_into().unwrap())).to_be_bytes(),
            );
        }
        f[at + 4..at + 8].copy_from_slice(b"co64");
        f.splice(at + 16..at + 28, offsets);
        for name in [b"co64", b"stbl", b"minf", b"mdia", b"trak", b"moov"] {
            let at = f.windows(4).position(|w| w == name).unwrap() - 4;
            let size = u32::from_be_bytes(f[at..at + 4].try_into().unwrap()) + 12;
            f[at..at + 4].copy_from_slice(&size.to_be_bytes());
        }
        assert_eq!(run(&f, 0, 3).unwrap(), b"d");
    }
    #[test]
    fn rejects_malformed_tables_and_chunk_ends() {
        for (name, offset, value) in [
            (b"stsc", 8, 2),
            (b"stsc", 12, 0),
            (b"stsc", 20, 1),
            (b"stsc", 16, 2),
            (b"stsz", 8, 3),
            (b"stco", 8, 0),
            (b"stco", 16, 33),
            (b"stsz", 24, 20),
        ] {
            let mut bad = file();
            set(&mut bad, name, offset, value);
            assert!(run(&bad, 0, 0).is_err(), "{name:?} {offset}");
        }
        let mut bad = file();
        set(&mut bad, b"url ", 0, 0);
        assert!(run(&bad, 0, 0).is_err());
        let mut bad = file();
        bad.extend(atom(b"moof", &[]));
        assert!(run(&bad, 0, 0).is_err());
    }
}

#[cfg(test)]
mod avc_tests {
    use super::*;
    use std::io::Cursor;

    fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        v.extend(name);
        v.extend(body);
        v
    }
    fn table(name: &[u8; 4], values: &[u32]) -> Vec<u8> {
        let mut body = vec![0; 4];
        for v in values {
            body.extend(v.to_be_bytes());
        }
        atom(name, &body)
    }
    fn file() -> Vec<u8> {
        let mut f = atom(b"ftyp", b"isom\0\0\0\0");
        let start = f.len() as u32 + 8;
        f.extend(atom(
            b"mdat",
            &[0, 2, 0x65, 1, 0, 2, 0x41, 2, 0, 2, 0x41, 3],
        ));
        let mut entry = vec![0; 78];
        entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        entry[24..26].copy_from_slice(&640u16.to_be_bytes());
        entry[26..28].copy_from_slice(&360u16.to_be_bytes());
        entry.extend(atom(
            b"avcC",
            &[1, 66, 0, 30, 0xfd, 0xe1, 0, 2, 0x67, 1, 1, 0, 2, 0x68, 2],
        ));
        let mut sd = vec![0; 4];
        sd.extend(1u32.to_be_bytes());
        sd.extend(atom(b"avc1", &entry));
        let mut stbl = atom(b"stsd", &sd);
        stbl.extend(table(b"stsc", &[1, 1, 3, 1]));
        stbl.extend(table(b"stco", &[1, start]));
        stbl.extend(table(b"stsz", &[4, 3]));
        stbl.extend(table(b"stts", &[1, 3, 10]));
        stbl.extend(table(b"ctts", &[3, 1, 0, 1, 20, 1, 0]));
        let mut refs = vec![0; 4];
        refs.extend(1u32.to_be_bytes());
        refs.extend(atom(b"url ", &[0, 0, 0, 1]));
        let mut minf = atom(b"dinf", &atom(b"dref", &refs));
        minf.extend(atom(b"stbl", &stbl));
        let mut handler = vec![0; 12];
        handler[8..12].copy_from_slice(b"vide");
        let mut mdia = atom(b"hdlr", &handler);
        mdia.extend(atom(b"minf", &minf));
        f.extend(atom(b"moov", &atom(b"trak", &atom(b"mdia", &mdia))));
        f
    }
    fn collect(f: &[u8]) -> io::Result<Vec<(Vec<u8>, u32)>> {
        let mut out = Vec::new();
        avc_samples(Cursor::new(f), 0, |data, rank| {
            out.push((data.to_vec(), rank));
            Ok(())
        })?;
        Ok(out)
    }
    #[test]
    fn restarts_only_where_every_earlier_sample_is_displayed_earlier() {
        let start = |ranks: &[u32], first, keys: &[usize]| {
            restart(ranks, first, |i| Ok(keys.contains(&i))).unwrap()
        };
        let closed = [0, 2, 1, 3, 5, 4, 6];
        for (first, expected) in [(0, 0), (2, 0), (3, 3), (5, 3), (6, 6)] {
            assert_eq!(start(&closed, first, &[0, 3, 6]), expected, "{first}");
        }
        assert_eq!(start(&closed, 6, &[0]), 0);
        // Ranks 4 and 5 are leading pictures of the keyframe at sample 4.
        let open = [0, 3, 1, 2, 6, 4, 5, 7];
        for (first, expected) in [(5, 0), (6, 4), (7, 4)] {
            assert_eq!(start(&open, first, &[0, 4]), expected, "{first}");
        }
        // Sample 1 is displayed after the claimed keyframe at sample 2.
        assert_eq!(start(&[0, 3, 1, 2], 2, &[0, 2]), 0);
        assert_eq!(start(&[], 0, &[]), 0);
        assert!(restart(&closed, 6, |_| Err(invalid("probe"))).is_err());
    }
    #[test]
    fn building_index_never_reads_media_payload() {
        struct MetadataOnly(Cursor<Vec<u8>>);
        impl Read for MetadataOnly {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                let start = self.0.position();
                let count = self.0.read(buf)?;
                assert!(start >= 36 || start + count as u64 <= 24);
                Ok(count)
            }
        }
        impl Seek for MetadataOnly {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.0.seek(pos)
            }
        }
        let index = avc_index(&mut MetadataOnly(Cursor::new(file())), 0).unwrap();
        assert_eq!(index.locations, [(24, 4), (28, 4), (32, 4)]);
    }

    #[test]
    fn lazy_index_probes_headers_and_restarts_at_random_offsets() {
        let mut input = Cursor::new(file());
        let index = avc_index(&mut input, 0).unwrap();
        assert_eq!(index.ranks, [0, 2, 1]);
        assert!(index.is_idr(&mut input, 0).unwrap());
        assert_eq!(input.position(), 27); // mdat begins at 24, length + header only
        assert!(!index.is_idr(&mut input, 2).unwrap());
        let restarted = index.read(&mut input, 2, true).unwrap();
        assert_eq!(&restarted[..12], index.prefix);
        assert_eq!(&restarted[12..], [0, 0, 0, 1, 0x41, 3]);
        assert_eq!(
            index.read(&mut input, 0, true).unwrap(),
            collect(&file()).unwrap()[0].0
        );
        assert!(index.read(&mut input, 3, false).is_err());
        assert!(index.is_idr(&mut input, 3).is_err());
        input.get_mut()[25] = 255;
        assert!(index.is_idr(&mut input, 0).is_err());
        assert!(index.read(&mut input, 0, false).is_err());
    }

    #[test]
    fn probe_skips_non_vcl_and_stops_at_first_slice() {
        let mut index = avc_index(&mut Cursor::new(file()), 0).unwrap();
        index.locations[0] = (0, 9);
        let mut data = Cursor::new([0, 1, 6, 0, 1, 0x41, 0, 1, 0x65]);
        assert!(!index.is_idr(&mut data, 0).unwrap());
        data.get_mut()[5] = 0x65;
        assert!(index.is_idr(&mut data, 0).unwrap());
        index.locations[0] = (0, 2);
        assert!(index.is_idr(&mut data, 0).is_err());
        let mut metadata = Cursor::new([0, 1, 6].repeat(33));
        index.locations[0] = (0, 99);
        assert!(!index.is_idr(&mut metadata, 0).unwrap());
        assert_eq!(metadata.position(), 96);
    }

    #[test]
    fn owned_samples_include_restart_prefix_and_dimensions() {
        let mut samples = Vec::new();
        avc_owned(Cursor::new(file()), 0, |data, rank, prefix, dimensions| {
            samples.push((data, rank, prefix.to_vec(), dimensions));
            Ok(())
        })
        .unwrap();
        let prefix = vec![0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2];
        assert_eq!(samples.len(), 3);
        for (index, (data, rank, actual_prefix, dimensions)) in samples.iter().enumerate() {
            assert_eq!(actual_prefix, &prefix);
            assert_eq!(*dimensions, (640, 360));
            assert_eq!(*rank, [0, 2, 1][index]);
            let mut expected = if index == 0 {
                prefix.clone()
            } else {
                Vec::new()
            };
            expected.extend_from_slice(&[
                0,
                0,
                0,
                1,
                if index == 0 { 0x65 } else { 0x41 },
                index as u8 + 1,
            ]);
            assert_eq!(data, &expected);
        }
    }
    #[test]
    fn emits_annex_b_and_display_ranks() {
        let v = collect(&file()).unwrap();
        assert_eq!(
            v[0],
            (
                vec![
                    0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 2, 0, 0, 0, 1, 0x65, 1
                ],
                0
            )
        );
        assert_eq!(v[1], (vec![0, 0, 0, 1, 0x41, 2], 2));
        assert_eq!(v[2].1, 1);
    }
    #[test]
    fn rejects_malformed_configuration_and_timing() {
        let f = file();
        let config = f.windows(4).position(|v| v == b"avcC").unwrap() + 4;
        for (offset, value) in [(0, 0), (4, 0xfe), (5, 0xe0), (6, 0xff), (8, 0x68)] {
            let mut bad = f.clone();
            bad[config + offset] = value;
            assert!(collect(&bad).is_err(), "configuration byte {offset}");
        }
        let mut bad = f.clone();
        let stts = bad.windows(4).position(|v| v == b"stts").unwrap() + 4;
        bad[stts + 8..stts + 12].copy_from_slice(&2u32.to_be_bytes());
        assert!(collect(&bad).is_err());
        let mut bad = f;
        let stsz = bad.windows(4).position(|v| v == b"stsz").unwrap() + 4;
        bad[stsz + 4..stsz + 8].copy_from_slice(&(MAX_SAMPLE_BYTES as u32 + 1).to_be_bytes());
        assert!(collect(&bad).is_err());
    }
    #[test]
    fn rejects_embedded_annex_b_start_code() {
        let config = [
            1, 66, 0, 30, 0xfd, 0xe1, 0, 6, 0x67, 1, 0, 0, 1, 0x68, 1, 0, 2, 0x68, 2,
        ];
        assert!(avc_config(&config).is_err());
    }
    #[test]
    fn propagates_visitor_failure() {
        let result = avc_samples(Cursor::new(file()), 0, |_, _| {
            Err(io::Error::other("visitor"))
        });
        assert_eq!(result.unwrap_err().to_string(), "visitor");
    }
    #[test]
    fn rejects_bad_nals_and_nonvideo() {
        let f = file();
        for (offset, value) in [(25, 9), (26, 0x67)] {
            let mut bad = f.clone();
            bad[offset] = value;
            assert!(collect(&bad).is_err());
        }
        let mut bad = f;
        let at = bad.windows(4).position(|v| v == b"vide").unwrap();
        bad[at..at + 4].copy_from_slice(b"soun");
        assert!(collect(&bad).is_err());
    }
}
