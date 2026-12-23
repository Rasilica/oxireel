//! Flattens a fragmented MP4 (moov with mvex, then moof/mdat pairs) into ftyp, moov, mdat.
//! Input edit lists are dropped, tfdt must be contiguous, the base data offset must be
//! explicit or default-base-is-moof, and only sample description 1 is supported.
use super::{Atom, Parser, invalid, unique};
use std::io::{self, Read, Seek, SeekFrom, Write};

const MAX_SAMPLES: usize = 1_000_000;
const MAX_PAYLOAD: u64 = 16 << 20;
const FTYP: [u8; 32] = *b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41";
const NON_SYNC: u32 = 0x1_0000;

#[derive(Clone, Copy)]
struct Sample {
    size: u32,
    duration: u32,
    cts: i32,
    sync: bool,
}

struct Track {
    id: u32,
    atom: Atom,
    /// trex defaults: sample description index, duration, size, flags.
    trex: [u32; 4],
    samples: Vec<Sample>,
    /// (offset inside the new mdat payload, samples in the chunk).
    chunks: Vec<(u64, u32)>,
    time: u64,
}

struct Run {
    src: u64,
    len: u64,
}

#[derive(Default)]
struct Layout {
    runs: Vec<Run>,
    count: usize,
    len: u64,
}

struct Cur<'a>(&'a [u8]);

impl Cur<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (head, tail) = self
            .0
            .split_first_chunk::<N>()
            .ok_or_else(|| invalid("truncated MP4 box"))?;
        self.0 = tail;
        Ok(*head)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_be_bytes(self.take()?))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_be_bytes(self.take()?))
    }

    fn opt(&mut self, present: bool) -> io::Result<Option<u32>> {
        present.then(|| self.u32()).transpose()
    }
}

fn payload<R: Read + Seek>(p: &mut Parser<R>, atom: Atom) -> io::Result<Vec<u8>> {
    let len = atom.end - atom.start;
    if len > MAX_PAYLOAD {
        return Err(invalid("MP4 box too large"));
    }
    p.input.seek(SeekFrom::Start(atom.start))?;
    let mut data = vec![0; len as usize];
    p.input.read_exact(&mut data)?;
    Ok(data)
}

fn boxed(name: &[u8; 4], body: &[u8]) -> io::Result<Vec<u8>> {
    let size = u32::try_from(body.len() + 8).map_err(|_| invalid("MP4 box too large"))?;
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(body);
    Ok(out)
}

fn copy<R: Read + Seek>(p: &mut Parser<R>, atom: Atom) -> io::Result<Vec<u8>> {
    let body = payload(p, atom)?;
    boxed(&atom.name, &body)
}

/// Rebuilds `parent` from its children; `None` drops a child.
fn rebuild<R: Read + Seek>(
    p: &mut Parser<R>,
    parent: Atom,
    mut f: impl FnMut(&mut Parser<R>, Atom) -> io::Result<Option<Vec<u8>>>,
) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    for kid in p.children(parent.start, parent.end)? {
        body.extend(f(p, kid)?.unwrap_or_default());
    }
    boxed(&parent.name, &body)
}

/// Timescale, duration offset and 64-bit flag of an mvhd/mdhd payload.
fn timing(d: &[u8]) -> io::Result<(u32, usize, bool)> {
    let (off, wide) = match d.first() {
        Some(0) => (12, false),
        Some(1) => (20, true),
        _ => return Err(invalid("unsupported header version")),
    };
    let scale = Cur(d.get(off..).unwrap_or_default()).u32()?;
    if scale == 0 {
        return Err(invalid("invalid timescale"));
    }
    Ok((scale, off + 4, wide))
}

fn set_duration(d: &mut [u8], off: usize, wide: bool, value: u64) -> io::Result<()> {
    let bytes = if wide {
        value.to_be_bytes().to_vec()
    } else {
        let v = u32::try_from(value).map_err(|_| invalid("duration overflow"))?;
        v.to_be_bytes().to_vec()
    };
    d.get_mut(off..off + bytes.len())
        .ok_or_else(|| invalid("truncated MP4 box"))?
        .copy_from_slice(&bytes);
    Ok(())
}

fn read_tracks<R: Read + Seek>(
    p: &mut Parser<R>,
    moov_kids: &[Atom],
    mvex: Atom,
) -> io::Result<Vec<Track>> {
    let mut trex = Vec::new();
    for a in p.children(mvex.start, mvex.end)? {
        if &a.name != b"trex" {
            continue;
        }
        let d = payload(p, a)?;
        let mut c = Cur(&d);
        c.u32()?;
        let id = c.u32()?;
        trex.push((id, [c.u32()?, c.u32()?, c.u32()?, c.u32()?]));
    }
    let mut tracks: Vec<Track> = Vec::new();
    for atom in moov_kids.iter().filter(|a| &a.name == b"trak") {
        let tkhd = unique(&p.children(atom.start, atom.end)?, b"tkhd")?;
        let d = payload(p, tkhd)?;
        let off = match d.first() {
            Some(0) => 12,
            Some(1) => 20,
            _ => return Err(invalid("unsupported track header version")),
        };
        let id = Cur(d.get(off..).unwrap_or_default()).u32()?;
        if id == 0 || tracks.iter().any(|t| t.id == id) {
            return Err(invalid("invalid or duplicate track id"));
        }
        let (_, defaults) = trex
            .iter()
            .find(|(tid, _)| *tid == id)
            .ok_or_else(|| invalid("track without trex defaults"))?;
        tracks.push(Track {
            id,
            atom: *atom,
            trex: *defaults,
            samples: Vec::new(),
            chunks: Vec::new(),
            time: 0,
        });
    }
    Ok(tracks)
}

struct Tfhd {
    id: u32,
    base: Option<u64>,
    moof_base: bool,
    sdi: Option<u32>,
    duration: Option<u32>,
    size: Option<u32>,
    flags: Option<u32>,
}

fn parse_tfhd(d: &[u8]) -> io::Result<Tfhd> {
    let mut c = Cur(d);
    let flags = c.u32()?;
    if flags >> 24 != 0 {
        return Err(invalid("unsupported tfhd version"));
    }
    let id = c.u32()?;
    let base = if flags & 0x1 != 0 {
        Some(c.u64()?)
    } else {
        None
    };
    Ok(Tfhd {
        id,
        base,
        moof_base: flags & 0x2_0000 != 0,
        sdi: c.opt(flags & 0x2 != 0)?,
        duration: c.opt(flags & 0x8 != 0)?,
        size: c.opt(flags & 0x10 != 0)?,
        flags: c.opt(flags & 0x20 != 0)?,
    })
}

fn parse_tfdt(d: &[u8]) -> io::Result<u64> {
    let mut c = Cur(d);
    match c.u32()? >> 24 {
        0 => Ok(u64::from(c.u32()?)),
        1 => c.u64(),
        _ => Err(invalid("unsupported tfdt version")),
    }
}

/// Samples and the optional data offset of one trun; `defaults` is duration, size, flags.
fn parse_trun(d: &[u8], defaults: [u32; 3]) -> io::Result<(Vec<Sample>, Option<i32>)> {
    let mut c = Cur(d);
    let head = c.u32()?;
    let (version, flags) = (head >> 24, head & 0xFF_FFFF);
    if version > 1 {
        return Err(invalid("unsupported trun version"));
    }
    let count = c.u32()? as usize;
    if count > MAX_SAMPLES {
        return Err(invalid("too many samples"));
    }
    let offset = c.opt(flags & 0x1 != 0)?.map(|v| v as i32);
    let first = c.opt(flags & 0x4 != 0)?;
    let mut out = Vec::new();
    for i in 0..count {
        let duration = c.opt(flags & 0x100 != 0)?.unwrap_or(defaults[0]);
        let size = c.opt(flags & 0x200 != 0)?.unwrap_or(defaults[1]);
        let fallback = first.filter(|_| i == 0).unwrap_or(defaults[2]);
        let sample_flags = c.opt(flags & 0x400 != 0)?.unwrap_or(fallback);
        let cts = match c.opt(flags & 0x800 != 0)? {
            Some(v) if version == 1 => v as i32,
            Some(v) => i32::try_from(v).map_err(|_| invalid("composition offset overflow"))?,
            None => 0,
        };
        if duration == 0 || size == 0 {
            return Err(invalid("empty fragment sample"));
        }
        out.push(Sample {
            size,
            duration,
            cts,
            sync: sample_flags & NON_SYNC == 0,
        });
    }
    Ok((out, offset))
}

fn read_fragment<R: Read + Seek>(
    p: &mut Parser<R>,
    moof: Atom,
    moof_start: u64,
    file_len: u64,
    tracks: &mut [Track],
    layout: &mut Layout,
) -> io::Result<()> {
    for traf in p.children(moof.start, moof.end)? {
        if &traf.name != b"traf" {
            continue;
        }
        let kids = p.children(traf.start, traf.end)?;
        let tfhd = parse_tfhd(&payload(p, unique(&kids, b"tfhd")?)?)?;
        let track = tracks
            .iter_mut()
            .find(|t| t.id == tfhd.id)
            .ok_or_else(|| invalid("fragment references unknown track"))?;
        let base = match (tfhd.base, tfhd.moof_base) {
            (Some(base), _) => base,
            (None, true) => moof_start,
            _ => return Err(invalid("unsupported fragment base offset")),
        };
        if tfhd.sdi.unwrap_or(track.trex[0]) != 1 {
            return Err(invalid("unsupported sample description index"));
        }
        let defaults = [
            tfhd.duration.unwrap_or(track.trex[1]),
            tfhd.size.unwrap_or(track.trex[2]),
            tfhd.flags.unwrap_or(track.trex[3]),
        ];
        if let Some(tfdt) = kids.iter().find(|a| &a.name == b"tfdt")
            && parse_tfdt(&payload(p, *tfdt)?)? != track.time
        {
            return Err(invalid("unsupported non-contiguous fragment timeline"));
        }
        let mut next = base;
        for trun in kids.iter().filter(|a| &a.name == b"trun") {
            let (samples, offset) = parse_trun(&payload(p, *trun)?, defaults)?;
            if samples.is_empty() {
                continue;
            }
            layout.count += samples.len();
            if layout.count > MAX_SAMPLES {
                return Err(invalid("too many samples"));
            }
            let start = match offset {
                Some(o) => u64::try_from(i128::from(base) + i128::from(o))
                    .map_err(|_| invalid("negative sample data offset"))?,
                None => next,
            };
            let len: u64 = samples.iter().map(|s| u64::from(s.size)).sum();
            let end = start
                .checked_add(len)
                .filter(|&e| e <= file_len)
                .ok_or_else(|| invalid("sample data exceeds file"))?;
            // Each input byte may be referenced once, which bounds the output size.
            if len > file_len - layout.len {
                return Err(invalid("overlapping sample data"));
            }
            track.time += samples.iter().map(|s| u64::from(s.duration)).sum::<u64>();
            track.chunks.push((layout.len, samples.len() as u32));
            track.samples.extend(samples);
            layout.runs.push(Run { src: start, len });
            layout.len += len;
            next = end;
        }
    }
    Ok(())
}

fn runs<T: PartialEq + Copy>(items: impl Iterator<Item = T>) -> Vec<(u32, T)> {
    let mut out: Vec<(u32, T)> = Vec::new();
    for item in items {
        match out.last_mut() {
            Some((n, v)) if *v == item => *n += 1,
            _ => out.push((1, item)),
        }
    }
    out
}

/// Full box made of a version/flags word followed by 32-bit words.
fn table(name: &[u8; 4], head: u32, words: &[u32]) -> io::Result<Vec<u8>> {
    let body: Vec<u8> = std::iter::once(head)
        .chain(words.iter().copied())
        .flat_map(u32::to_be_bytes)
        .collect();
    boxed(name, &body)
}

fn entries(runs: &[(u32, u32)]) -> Vec<u32> {
    let mut words = vec![runs.len() as u32];
    words.extend(runs.iter().flat_map(|&(n, v)| [n, v]));
    words
}

/// stts, ctts, stss, stsc, stsz and stco/co64 for one track; `base` None writes zero offsets.
fn tables(t: &Track, base: Option<u64>, wide: bool) -> io::Result<Vec<u8>> {
    let s = &t.samples;
    let mut out = table(b"stts", 0, &entries(&runs(s.iter().map(|x| x.duration))))?;
    if s.iter().any(|x| x.cts != 0) {
        let version = u32::from(s.iter().any(|x| x.cts < 0));
        let cts = runs(s.iter().map(|x| x.cts as u32));
        out.extend(table(b"ctts", version << 24, &entries(&cts))?);
    }
    if s.iter().any(|x| !x.sync) {
        let mut words = vec![s.iter().filter(|x| x.sync).count() as u32];
        let sync = s.iter().enumerate().filter(|(_, x)| x.sync);
        words.extend(sync.map(|(i, _)| i as u32 + 1));
        out.extend(table(b"stss", 0, &words)?);
    }
    let per_chunk = runs(t.chunks.iter().map(|c| c.1));
    let mut words = vec![per_chunk.len() as u32];
    let mut first = 1u32;
    for (n, per) in per_chunk {
        words.extend([first, per, 1]);
        first += n;
    }
    out.extend(table(b"stsc", 0, &words)?);
    let mut words = vec![0, s.len() as u32];
    words.extend(s.iter().map(|x| x.size));
    out.extend(table(b"stsz", 0, &words)?);
    let mut body = Vec::new();
    body.extend_from_slice(&0u32.to_be_bytes());
    body.extend_from_slice(&(t.chunks.len() as u32).to_be_bytes());
    for &(offset, _) in &t.chunks {
        let pos = base.map_or(0, |b| b + offset);
        if wide {
            body.extend_from_slice(&pos.to_be_bytes());
        } else {
            let pos = u32::try_from(pos).map_err(|_| invalid("chunk offset overflow"))?;
            body.extend_from_slice(&pos.to_be_bytes());
        }
    }
    out.extend(boxed(if wide { b"co64" } else { b"stco" }, &body)?);
    Ok(out)
}

fn rebuild_stbl<R: Read + Seek>(
    p: &mut Parser<R>,
    stbl: Atom,
    tables: &[u8],
) -> io::Result<Vec<u8>> {
    let kids = p.children(stbl.start, stbl.end)?;
    let stsd = unique(&kids, b"stsd")?;
    // (box, offset of its entry count): initial movie samples are unsupported.
    for (name, off) in [(b"stts", 4), (b"stsz", 8)] {
        if let Some(a) = kids.iter().find(|a| &a.name == name)
            && u32::from_be_bytes(p.field::<4>(*a, off)?) != 0
        {
            return Err(invalid("movie header already contains samples"));
        }
    }
    let mut body = copy(p, stsd)?;
    body.extend_from_slice(tables);
    boxed(b"stbl", &body)
}

/// Returns the new trak and its duration in movie timescale units.
fn rebuild_trak<R: Read + Seek>(
    p: &mut Parser<R>,
    trak: Atom,
    t: &Track,
    movie_scale: u32,
    base: Option<u64>,
    wide: bool,
) -> io::Result<(Vec<u8>, u64)> {
    let mdia = unique(&p.children(trak.start, trak.end)?, b"mdia")?;
    let mdia_kids = p.children(mdia.start, mdia.end)?;
    let mut mdhd = payload(p, unique(&mdia_kids, b"mdhd")?)?;
    let minf = unique(&mdia_kids, b"minf")?;
    unique(&p.children(minf.start, minf.end)?, b"stbl")?;
    let (scale, off, is_wide) = timing(&mdhd)?;
    let media: u64 = t.samples.iter().map(|s| u64::from(s.duration)).sum();
    set_duration(&mut mdhd, off, is_wide, media)?;
    let movie = u64::try_from(u128::from(media) * u128::from(movie_scale) / u128::from(scale))
        .map_err(|_| invalid("track duration overflow"))?;
    let tables = tables(t, base, wide)?;
    let bytes = rebuild(p, trak, |p, k| match &k.name {
        b"tkhd" => {
            let mut d = payload(p, k)?;
            let (off, w) = if d.first() == Some(&1) {
                (28, true)
            } else {
                (20, false)
            };
            set_duration(&mut d, off, w, movie)?;
            boxed(b"tkhd", &d).map(Some)
        }
        b"edts" => Ok(None),
        b"mdia" => rebuild(p, k, |p, m| match &m.name {
            b"mdhd" => boxed(b"mdhd", &mdhd).map(Some),
            b"minf" => rebuild(p, m, |p, n| match &n.name {
                b"stbl" => rebuild_stbl(p, n, &tables).map(Some),
                _ => copy(p, n).map(Some),
            })
            .map(Some),
            _ => copy(p, m).map(Some),
        })
        .map(Some),
        _ => copy(p, k).map(Some),
    })?;
    Ok((bytes, movie))
}

fn build_moov<R: Read + Seek>(
    p: &mut Parser<R>,
    moov: Atom,
    tracks: &[Track],
    base: Option<u64>,
    wide: bool,
) -> io::Result<Vec<u8>> {
    let kids = p.children(moov.start, moov.end)?;
    let mut mvhd = payload(p, unique(&kids, b"mvhd")?)?;
    let (scale, off, is_wide) = timing(&mvhd)?;
    let (mut parts, mut duration, mut slot) = (Vec::new(), 0u64, 0);
    for kid in kids {
        match &kid.name {
            b"mvex" => {}
            b"mvhd" => {
                slot = parts.len();
                parts.push(Vec::new());
            }
            b"trak" => {
                let t = tracks
                    .iter()
                    .find(|t| t.atom.start == kid.start)
                    .ok_or_else(|| invalid("unknown track"))?;
                let (bytes, movie) = rebuild_trak(p, kid, t, scale, base, wide)?;
                duration = duration.max(movie);
                parts.push(bytes);
            }
            _ => parts.push(copy(p, kid)?),
        }
    }
    set_duration(&mut mvhd, off, is_wide, duration)?;
    parts[slot] = boxed(b"mvhd", &mvhd)?;
    boxed(b"moov", &parts.concat())
}

/// Converts a fragmented MP4 into a regular MP4 without re-encoding.
/// The input must have an mvex in its moov and no samples in the initial movie.
pub fn flatten(input: impl Read + Seek, mut output: impl Write + Seek) -> io::Result<()> {
    let mut p = Parser { input, boxes: 0 };
    let file_len = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, file_len)?;
    let moov = unique(&top, b"moov")?;
    let kids = p.children(moov.start, moov.end)?;
    if !kids.iter().any(|a| &a.name == b"mvex") {
        return Err(invalid("not a fragmented MP4"));
    }
    let mvex = unique(&kids, b"mvex")?;
    if moov.end - moov.start > 64 << 20 || kids.iter().filter(|a| &a.name == b"trak").count() > 64 {
        return Err(invalid("fragment metadata limit"));
    }
    let mut tracks = read_tracks(&mut p, &kids, mvex)?;
    let mut layout = Layout::default();
    let mut start = 0;
    for atom in &top {
        if &atom.name == b"moof" {
            read_fragment(&mut p, *atom, start, file_len, &mut tracks, &mut layout)?;
        }
        start = atom.end;
    }
    if layout.runs.is_empty() {
        return Err(invalid("fragmented MP4 has no samples"));
    }
    let mut ranges: Vec<_> = layout.runs.iter().map(|r| (r.src, r.src + r.len)).collect();
    ranges.sort_unstable();
    let mut previous = 0;
    for (start, end) in ranges {
        let index = top.partition_point(|a| a.end <= start);
        if start < previous
            || top
                .get(index)
                .is_none_or(|a| &a.name != b"mdat" || start < a.start || end > a.end)
        {
            return Err(invalid("overlapping or out-of-bounds fragment data"));
        }
        previous = end;
    }
    let small = u32::try_from(layout.len + 8).ok();
    let header: u64 = if small.is_some() { 8 } else { 16 };
    let ftyp = FTYP.len() as u64;
    let narrow = build_moov(&mut p, moov, &tracks, None, false)?.len() as u64;
    let wide = ftyp + narrow + header + layout.len > u64::from(u32::MAX);
    let moov_len = if wide {
        build_moov(&mut p, moov, &tracks, None, true)?.len() as u64
    } else {
        narrow
    };
    let base = ftyp + moov_len + header;
    let moov_bytes = build_moov(&mut p, moov, &tracks, Some(base), wide)?;
    output.write_all(&FTYP)?;
    output.write_all(&moov_bytes)?;
    match small {
        Some(size) => output.write_all(&size.to_be_bytes())?,
        None => output.write_all(&1u32.to_be_bytes())?,
    }
    output.write_all(b"mdat")?;
    if small.is_none() {
        output.write_all(&(layout.len + 16).to_be_bytes())?;
    }
    for run in &layout.runs {
        p.input.seek(SeekFrom::Start(run.src))?;
        let copied = io::copy(&mut (&mut p.input).take(run.len), &mut output)?;
        if copied != run.len {
            return Err(invalid("truncated media data"));
        }
    }
    output.flush()
}

#[cfg(test)]
mod tests;
