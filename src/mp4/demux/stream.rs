use super::*;

pub(crate) mod packets;
pub mod vod;
const BATCH: usize = 4096;
const MAX_METADATA: u64 = 64 << 20;

#[derive(Clone, Copy)]
struct Sample {
    pos: u64,
    size: u32,
    duration: u32,
    cts: i32,
    sync: bool,
}
struct Track {
    scale: u32,
    id: u32,
    samples: Vec<Sample>,
}

fn boxed(name: &[u8; 4], data: &[u8]) -> io::Result<Vec<u8>> {
    let size = u32::try_from(
        data.len()
            .checked_add(8)
            .ok_or_else(|| invalid("box size overflow"))?,
    )
    .map_err(|_| invalid("box too large"))?;
    let mut out = Vec::with_capacity(size as usize);
    out.extend_from_slice(&size.to_be_bytes());
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    Ok(out)
}
fn push_word(out: &mut Vec<u8>, value: u32) {
    out.extend_from_slice(&value.to_be_bytes());
}
fn copy_box<R: Read + Seek>(p: &mut Parser<R>, atom: Atom) -> io::Result<Vec<u8>> {
    let len = atom.end - atom.start;
    if len > MAX_METADATA {
        return Err(invalid("metadata too large"));
    }
    p.input.seek(SeekFrom::Start(atom.start))?;
    let mut data = vec![0; len as usize];
    p.input.read_exact(&mut data)?;
    boxed(&atom.name, &data)
}
fn empty_table(name: &[u8; 4]) -> io::Result<Vec<u8>> {
    boxed(name, if name == b"stsz" { &[0; 12] } else { &[0; 8] })
}
fn init_box<R: Read + Seek>(
    p: &mut Parser<R>,
    atom: Atom,
    depth: u8,
    vod: bool,
) -> io::Result<Vec<u8>> {
    if depth > 3 {
        return Err(invalid("unexpected container depth"));
    }
    if vod && matches!(&atom.name, b"mvhd" | b"tkhd") {
        let mut bytes = copy_box(p, atom)?;
        let (base, len) = match bytes.get(8) {
            Some(0) => (16, 4),
            Some(1) => (24, 8),
            _ => return Err(invalid("unsupported header")),
        };
        let at = 8 + base + if &atom.name == b"tkhd" { 4 } else { 0 };
        bytes
            .get_mut(at..at + len)
            .ok_or_else(|| invalid("short duration"))?
            .fill(0);
        return Ok(bytes);
    }
    if &atom.name == b"stbl" {
        let children = p.children(atom.start, atom.end)?;
        let mut body = copy_box(p, unique(&children, b"stsd")?)?;
        for name in [b"stts", b"stsc", b"stsz", b"stco"] {
            body.extend(empty_table(name)?);
        }
        return boxed(b"stbl", &body);
    }
    if [&b"trak"[..], &b"mdia"[..], &b"minf"[..]].contains(&atom.name.as_slice()) {
        let mut body = Vec::new();
        for child in p.children(atom.start, atom.end)? {
            body.extend(init_box(p, child, depth + 1, vod)?);
        }
        return boxed(&atom.name, &body);
    }
    copy_box(p, atom)
}

fn read_track<R: Read + Seek>(p: &mut Parser<R>, index: u32, atom: Atom) -> io::Result<Track> {
    let children = p.children(atom.start, atom.end)?;
    let tkhd = unique(&children, b"tkhd")?;
    let media = unique(&children, b"mdia")?;
    let mdhd = unique(&p.children(media.start, media.end)?, b"mdhd")?;
    let (scale, _) = native::media_header(p, mdhd)?;
    let version = p.field::<1>(tkhd, 0)?[0];
    let id = word(
        p,
        tkhd,
        match version {
            0 => 12,
            1 => 20,
            _ => return Err(invalid("invalid track header")),
        },
    )?;
    if id == 0 {
        return Err(invalid("invalid track id"));
    }
    let (mdat, boxes, descriptions, handler) = track_tables(p, index)?;
    let stsd = unique(&boxes, b"stsd")?;
    let entries = p.children(stsd.start + 8, stsd.end)?;
    if descriptions != 1
        || entries.len() != 1
        || !matches!(
            (&handler, &entries[0].name),
            (b"vide", b"avc1" | b"avc3") | (b"soun", b"mp4a")
        )
    {
        return Err(invalid("unsupported sample description"));
    }
    let layout = layout(p, &boxes, descriptions)?;
    let sc = unique(&boxes, b"stsc")?;
    for i in 0..word(p, sc, 4)? {
        if word(p, sc, 16 + u64::from(i) * 12)? != 1 {
            return Err(invalid("unsupported sample description index"));
        }
    }
    let count = layout.samples;
    let runs = native::time_runs(p, unique(&boxes, b"stts")?, count)?;
    let presentation = timing::presentation(p, &boxes, count)?;
    let mut sync = vec![true; count as usize];
    let sync_tables: Vec<_> = boxes.iter().filter(|a| &a.name == b"stss").collect();
    if sync_tables.len() > 1 {
        return Err(invalid("duplicate sync table"));
    }
    if let Some(stss) = sync_tables.first() {
        let n = word(p, **stss, 4)?;
        table(p, **stss, 8, n, 4)?;
        sync.fill(false);
        let mut previous = 0;
        for i in 0..n {
            let sample = word(p, **stss, 8 + u64::from(i) * 4)?;
            if sample <= previous || sample > count {
                return Err(invalid("invalid sync sample"));
            }
            sync[(sample - 1) as usize] = true;
            previous = sample;
        }
    }
    let mut samples = Vec::with_capacity(count as usize);
    walk(p, mdat, layout, |_, pos, size| {
        if size == 0 {
            return Err(invalid("empty sample"));
        }
        samples.push(Sample {
            pos,
            size,
            duration: 0,
            cts: 0,
            sync: false,
        });
        Ok(())
    })?;
    let mut index = 0usize;
    let mut dts = 0i64;
    for (n, duration) in runs {
        for _ in 0..n {
            let cts = presentation[index]
                .checked_sub(dts)
                .and_then(|v| i32::try_from(v).ok())
                .ok_or_else(|| invalid("composition offset overflow"))?;
            samples[index].duration = duration;
            samples[index].cts = cts;
            samples[index].sync = sync[index];
            dts = dts
                .checked_add(i64::from(duration))
                .ok_or_else(|| invalid("decode time overflow"))?;
            index += 1;
        }
    }
    Ok(Track { id, samples, scale })
}

fn movie<R: Read + Seek>(
    p: &mut Parser<R>,
    moov: Atom,
    ids: impl IntoIterator<Item = u32>,
    only: Option<Atom>,
    vod: bool,
) -> io::Result<Vec<u8>> {
    let mut body = Vec::new();
    for child in p.children(moov.start, moov.end)? {
        if &child.name == b"mvex" {
            return Err(invalid("fragmented MP4 unsupported"));
        }
        if &child.name == b"trak" && only.is_some_and(|a| a.start != child.start) {
            continue;
        }
        body.extend(init_box(p, child, 0, vod)?);
    }
    let mut mvex = Vec::new();
    for id in ids {
        let mut trex = Vec::new();
        for value in [0, id, 1, 0, 0, 0] {
            push_word(&mut trex, value);
        }
        mvex.extend(boxed(b"trex", &trex)?);
    }
    body.extend(boxed(b"mvex", &mvex)?);
    boxed(b"moov", &body)
}

fn fragment(id: u32, sequence: u32, time: u64, samples: &[Sample]) -> io::Result<Vec<u8>> {
    let mut trun = Vec::with_capacity(12 + samples.len() * 16);
    push_word(&mut trun, 0x0100_0f01);
    push_word(&mut trun, samples.len() as u32);
    push_word(&mut trun, 0);
    for sample in samples {
        for value in [
            sample.duration,
            sample.size,
            if sample.sync {
                0x0200_0000
            } else {
                0x0101_0000
            },
            sample.cts as u32,
        ] {
            push_word(&mut trun, value);
        }
    }
    let mut tfhd = Vec::new();
    for v in [0x0002_0000, id] {
        push_word(&mut tfhd, v);
    }
    let mut tfdt = Vec::new();
    push_word(&mut tfdt, 0x0100_0000);
    tfdt.extend_from_slice(&time.to_be_bytes());
    let mut traf = boxed(b"tfhd", &tfhd)?;
    traf.extend(boxed(b"tfdt", &tfdt)?);
    let trun_offset = traf.len() + 8 + 8;
    traf.extend(boxed(b"trun", &trun)?);
    let mut mfhd = Vec::new();
    for v in [0, sequence] {
        push_word(&mut mfhd, v);
    }
    let header = boxed(b"mfhd", &mfhd)?;
    let mut body = header.clone();
    body.extend(boxed(b"traf", &traf)?);
    let size = body.len() + 8;
    let data_offset = i32::try_from(size + 8).map_err(|_| invalid("fragment too large"))?;
    let pos = header.len() + 8 + trun_offset;
    body[pos..pos + 4].copy_from_slice(&data_offset.to_be_bytes());
    boxed(b"moof", &body)
}

/// Writes a fragmented AVC/AAC MP4 while retaining source timing, edits and sample bytes.
pub fn stream(input: impl Read + Seek, output: impl Write) -> io::Result<()> {
    write_fragments(input, output, false)
}

/// Flush each fragment at its decode time relative to the first fragment.
pub fn live(input: impl Read + Seek, output: impl Write) -> io::Result<()> {
    write_fragments(input, output, true)
}
fn write_fragments(input: impl Read + Seek, mut output: impl Write, paced: bool) -> io::Result<()> {
    let mut p = Parser { input, boxes: 0 };
    let end = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, end)?;
    if top.iter().any(|a| &a.name == b"moof") {
        return Err(invalid("fragmented MP4 unsupported"));
    }
    let ftyp = unique(&top, b"ftyp")?;
    let moov = unique(&top, b"moov")?;
    if moov.end - moov.start > MAX_METADATA {
        return Err(invalid("metadata too large"));
    }
    let children = p.children(moov.start, moov.end)?;
    if children.iter().any(|a| &a.name == b"mvex") {
        return Err(invalid("fragmented MP4 unsupported"));
    }
    let atoms: Vec<_> = children
        .iter()
        .filter(|a| &a.name == b"trak")
        .copied()
        .collect();
    if atoms.is_empty() || atoms.len() > 64 {
        return Err(invalid("invalid track count"));
    }
    let mut tracks = Vec::new();
    let mut total = 0usize;
    for (index, atom) in atoms.into_iter().enumerate() {
        let track = read_track(&mut p, index as u32, atom)?;
        if tracks.iter().any(|t: &Track| t.id == track.id) {
            return Err(invalid("duplicate track id"));
        }
        total += track.samples.len();
        if total > MAX_SAMPLES as usize {
            return Err(invalid("too many samples"));
        }
        tracks.push(track);
    }
    let init = movie(&mut p, moov, tracks.iter().map(|t| t.id), None, false)?;
    output.write_all(&copy_box(&mut p, ftyp)?)?;
    output.write_all(&init)?;
    let mut positions = vec![0usize; tracks.len()];
    let mut times = vec![0u64; tracks.len()];
    let mut sequence = 1u32;
    let start_clock = std::time::Instant::now();
    // Pick the earliest decode clock, then stop at its next whole-second boundary.
    while let Some((i, track)) = tracks
        .iter()
        .enumerate()
        .filter(|(i, t)| positions[*i] < t.samples.len())
        .min_by_key(|(i, t)| u128::from(times[*i]) * 1_000_000 / u128::from(t.scale))
    {
        if paced {
            use std::time::Duration;
            let scale = u64::from(track.scale);
            let due = Duration::new(
                times[i] / scale,
                ((times[i] % scale) * 1_000_000_000 / scale) as u32,
            );
            let wait = due.saturating_sub(start_clock.elapsed());
            if wait > Duration::from_secs(10) {
                return Err(invalid("live timestamp gap exceeds 10 seconds"));
            }
            std::thread::sleep(wait);
        }
        let start = positions[i];
        let mut end = start;
        let mut ticks = times[i] % u64::from(track.scale);
        while end < track.samples.len() && end - start < BATCH && ticks < u64::from(track.scale) {
            ticks += u64::from(track.samples[end].duration);
            end += 1;
        }
        let samples = &track.samples[start..end];
        let len: u64 = samples.iter().map(|s| u64::from(s.size)).sum();
        let size = u32::try_from(len + 8).map_err(|_| invalid("fragment payload too large"))?;
        output.write_all(&fragment(track.id, sequence, times[i], samples)?)?;
        output.write_all(&size.to_be_bytes())?;
        output.write_all(b"mdat")?;
        for sample in samples {
            p.input.seek(SeekFrom::Start(sample.pos))?;
            if io::copy(
                &mut (&mut p.input).take(u64::from(sample.size)),
                &mut output,
            )? != u64::from(sample.size)
            {
                return Err(invalid("truncated sample"));
            }
            times[i] = times[i]
                .checked_add(u64::from(sample.duration))
                .ok_or_else(|| invalid("decode time overflow"))?;
        }
        if paced {
            output.flush()?;
        }
        positions[i] = end;
        sequence = sequence
            .checked_add(1)
            .ok_or_else(|| invalid("fragment count overflow"))?;
    }
    output.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn atom(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
        let mut out = ((data.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend(name);
        out.extend(data);
        out
    }
    fn words(w: &[u32]) -> Vec<u8> {
        w.iter().flat_map(|n| n.to_be_bytes()).collect()
    }
    fn fixture() -> Vec<u8> {
        let ftyp = atom(b"ftyp", b"isom\0\0\0\0isom");
        let mdat = atom(b"mdat", &[1, 2, 3, 4, 5]);
        let offset = (ftyp.len() + 8) as u32;
        let mut entry = vec![0; 78];
        entry[6..8].copy_from_slice(&1u16.to_be_bytes());
        let stbl = [
            atom(b"stsd", &[words(&[0, 1]), atom(b"avc1", &entry)].concat()),
            atom(b"stts", &words(&[0, 1, 2, 40])),
            atom(
                b"ctts",
                &words(&[0x0100_0000, 2, 1, 40, 1, (-40i32) as u32]),
            ),
            atom(b"stss", &words(&[0, 1, 1])),
            atom(b"stsc", &words(&[0, 1, 1, 2, 1])),
            atom(b"stsz", &words(&[0, 0, 2, 2, 3])),
            atom(b"stco", &words(&[0, 1, offset])),
        ]
        .concat();
        let dref = atom(
            b"dref",
            &[words(&[0, 1]), atom(b"url ", &words(&[1]))].concat(),
        );
        let minf = atom(
            b"minf",
            &[atom(b"dinf", &dref), atom(b"stbl", &stbl)].concat(),
        );
        let mut mvhd = vec![0; 100];
        mvhd[12..20].copy_from_slice(&words(&[1000, 80]));
        let mut tkhd = vec![0; 84];
        tkhd[12..16].copy_from_slice(&1u32.to_be_bytes());
        tkhd[20..24].copy_from_slice(&80u32.to_be_bytes());
        let mut mdhd = vec![0; 24];
        mdhd[12..20].copy_from_slice(&words(&[1000, 80]));
        let mut hdlr = vec![0; 12];
        hdlr[8..12].copy_from_slice(b"vide");
        let mdia = atom(
            b"mdia",
            &[atom(b"mdhd", &mdhd), atom(b"hdlr", &hdlr), minf].concat(),
        );
        let edts = atom(b"edts", &atom(b"elst", &words(&[0, 1, 80, 40, 0x10000])));
        let trak = atom(b"trak", &[atom(b"tkhd", &tkhd), edts, mdia].concat());
        [
            ftyp,
            mdat,
            atom(b"moov", &[atom(b"mvhd", &mvhd), trak].concat()),
        ]
        .concat()
    }
    #[test]
    fn retains_samples_timing_and_edit_in_fragmented_output() {
        let input = fixture();
        let mut out = Vec::new();
        stream(Cursor::new(&input), &mut out).unwrap();
        assert!(out.windows(4).any(|v| v == b"mvex"));
        let elst = atom(b"elst", &words(&[0, 1, 80, 40, 0x10000]));
        assert!(out.windows(elst.len()).any(|v| v == elst));
        let mut flat = Cursor::new(Vec::new());
        crate::mp4::flatten(Cursor::new(&out), &mut flat).unwrap();
        let flat = flat.into_inner();
        for i in 0..2 {
            let mut before = Vec::new();
            let mut after = Vec::new();
            super::super::extract(Cursor::new(&input), &mut before, 0, i).unwrap();
            super::super::extract(Cursor::new(&flat), &mut after, 0, i).unwrap();
            assert_eq!(before, after);
        }
        let mut p = Parser {
            input: Cursor::new(&flat),
            boxes: 0,
        };
        let (_, boxes, _, _) = track_tables(&mut p, 0).unwrap();
        assert_eq!(timing::presentation(&mut p, &boxes, 2).unwrap(), [40, 0]);
    }
    #[test]
    fn rejects_invalid_sample_description_mapping() {
        let mut file = fixture();
        let sc = file.windows(4).position(|w| w == b"stsc").unwrap();
        file[sc + 20..sc + 24].copy_from_slice(&2u32.to_be_bytes());
        assert!(stream(Cursor::new(file), Vec::new()).is_err());
    }
    #[test]
    fn rejects_truncated_and_fragmented_input() {
        let file = fixture();
        assert!(stream(Cursor::new(&file[..file.len() - 1]), Vec::new()).is_err());
        let mut out = Vec::new();
        stream(Cursor::new(file), &mut out).unwrap();
        assert!(stream(Cursor::new(out), Vec::new()).is_err());
    }
}
