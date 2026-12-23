//! Conservative, streaming faststart remuxer for self-contained MP4 files.
mod replace;
use super::{Atom, MAX_ENTRIES, MAX_TRACKS, Parser, invalid, unique};
pub(crate) use replace::replace_audio;
use std::fs::File;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::path::Path;
const MAX_MOOV: u64 = 64 * 1024 * 1024;
fn allowed(atoms: &[Atom], names: &[[u8; 4]]) -> io::Result<()> {
    if atoms.iter().any(|a| !names.contains(&a.name)) {
        return Err(invalid("unsupported MP4 box"));
    }
    Ok(())
}
fn children<R: Read + Seek>(p: &mut Parser<R>, a: Atom) -> io::Result<Vec<Atom>> {
    p.children(a.start, a.end)
}
fn patch_table(
    data: &mut [u8],
    atom: Atom,
    old_start: u64,
    old_end: u64,
    new_start: u64,
) -> io::Result<()> {
    let start = usize::try_from(atom.start).map_err(|_| invalid("chunk position overflow"))?;
    let end = usize::try_from(atom.end).map_err(|_| invalid("chunk position overflow"))?;
    let table = data
        .get_mut(start..end)
        .ok_or_else(|| invalid("invalid chunk table bounds"))?;
    if table.len() < 8 || table[..4] != [0; 4] {
        return Err(invalid("invalid chunk table header"));
    }
    let count = u32::from_be_bytes(table[4..8].try_into().unwrap()) as usize;
    let width = if &atom.name == b"stco" {
        4usize
    } else if &atom.name == b"co64" {
        8
    } else {
        return Err(invalid("invalid chunk offset box"));
    };
    let length = count
        .checked_mul(width)
        .and_then(|n| n.checked_add(8))
        .ok_or_else(|| invalid("chunk table overflow"))?;
    if length != table.len() {
        return Err(invalid("invalid chunk table size"));
    }
    for entry in table[8..].chunks_exact_mut(width) {
        let offset = if width == 4 {
            u64::from(u32::from_be_bytes((&*entry).try_into().unwrap()))
        } else {
            u64::from_be_bytes((&*entry).try_into().unwrap())
        };
        if offset < old_start || offset >= old_end {
            return Err(invalid("chunk offset outside media data"));
        }
        let relocated = new_start
            .checked_add(offset - old_start)
            .ok_or_else(|| invalid("chunk offset overflow"))?;
        if width == 4 {
            entry.copy_from_slice(
                &u32::try_from(relocated)
                    .map_err(|_| invalid("stco offset overflow"))?
                    .to_be_bytes(),
            );
        } else {
            entry.copy_from_slice(&relocated.to_be_bytes());
        }
    }
    Ok(())
}
fn check_moov_size(size: u64) -> io::Result<()> {
    if size > MAX_MOOV {
        return Err(invalid("movie metadata exceeds 64 MiB"));
    }
    Ok(())
}
fn data_references<R: Read + Seek>(p: &mut Parser<R>, dinf: Atom) -> io::Result<usize> {
    let boxes = children(p, dinf)?;
    allowed(&boxes, &[*b"dref"])?;
    let dref = unique(&boxes, b"dref")?;
    let header = p.field::<8>(dref, 0)?;
    if header[..4] != [0; 4] {
        return Err(invalid("unsupported data reference version"));
    }
    let count = u32::from_be_bytes(header[4..].try_into().unwrap()) as usize;
    if count == 0 || count > MAX_ENTRIES {
        return Err(invalid("invalid data reference count"));
    }
    let entries = p.children(dref.start + 8, dref.end)?;
    if entries.len() != count {
        return Err(invalid("data reference count mismatch"));
    }
    for entry in entries {
        if &entry.name != b"url "
            || entry.end - entry.start != 4
            || p.field::<4>(entry, 0)? != [0, 0, 0, 1]
        {
            return Err(invalid("external data reference is unsupported"));
        }
    }
    Ok(count)
}
fn sample_descriptions<R: Read + Seek>(
    p: &mut Parser<R>,
    stsd: Atom,
    handler: [u8; 4],
    refs: usize,
) -> io::Result<()> {
    let header = p.field::<8>(stsd, 0)?;
    if header[..4] != [0; 4] {
        return Err(invalid("unsupported sample description version"));
    }
    let count = u32::from_be_bytes(header[4..].try_into().unwrap()) as usize;
    if count == 0 || count > MAX_ENTRIES {
        return Err(invalid("invalid sample description count"));
    }
    let entries = p.children(stsd.start + 8, stsd.end)?;
    if entries.len() != count {
        return Err(invalid("sample description count mismatch"));
    }
    for entry in entries {
        let base = if &handler == b"vide" {
            if ![
                *b"avc1", *b"avc3", *b"hvc1", *b"hev1", *b"mp4v", *b"vp09", *b"av01",
            ]
            .contains(&entry.name)
            {
                return Err(invalid("unsupported video sample entry"));
            }
            78
        } else {
            if ![*b"mp4a", *b"ac-3", *b"ec-3", *b"Opus", *b"alac", *b"fLaC"].contains(&entry.name) {
                return Err(invalid("unsupported audio sample entry"));
            }
            if p.field::<2>(entry, 8)? != [0, 0] {
                return Err(invalid("unsupported audio sample entry version"));
            }
            28
        };
        let index = u16::from_be_bytes(p.field::<2>(entry, 6)?) as usize;
        if index == 0 || index > refs || entry.end - entry.start < base {
            return Err(invalid("invalid sample data reference"));
        }
        let extra = p.children(entry.start + base, entry.end)?;
        allowed(
            &extra,
            &[
                *b"avcC", *b"hvcC", *b"esds", *b"vpcC", *b"av1C", *b"pasp", *b"colr", *b"clap",
                *b"fiel", *b"btrt", *b"dac3", *b"dec3", *b"dOps", *b"alac", *b"dfLa", *b"chan",
            ],
        )?;
    }
    Ok(())
}
fn sample_groups<R: Read + Seek>(p: &mut Parser<R>, boxes: &[Atom]) -> io::Result<()> {
    for atom in boxes
        .iter()
        .filter(|a| &a.name == b"sgpd" || &a.name == b"sbgp")
    {
        let grouping_type = p.field::<4>(*atom, 4)?;
        if &grouping_type != b"roll" && &grouping_type != b"prol" {
            return Err(invalid("unsupported sample grouping type"));
        }
    }
    Ok(())
}
fn track_patches<R: Read + Seek>(p: &mut Parser<R>, track: Atom) -> io::Result<Atom> {
    let boxes = children(p, track)?;
    allowed(&boxes, &[*b"tkhd", *b"mdia", *b"edts", *b"free", *b"skip"])?;
    for edts in boxes.iter().filter(|a| &a.name == b"edts") {
        let inner = children(p, *edts)?;
        allowed(&inner, &[*b"elst"])?;
        unique(&inner, b"elst")?;
    }
    let mdia = unique(&boxes, b"mdia")?;
    let boxes = children(p, mdia)?;
    allowed(&boxes, &[*b"mdhd", *b"hdlr", *b"minf", *b"free", *b"skip"])?;
    let handler = p.field::<4>(unique(&boxes, b"hdlr")?, 8)?;
    if &handler != b"vide" && &handler != b"soun" {
        return Err(invalid("unsupported track type"));
    }
    let minf = unique(&boxes, b"minf")?;
    let boxes = children(p, minf)?;
    allowed(
        &boxes,
        &[*b"vmhd", *b"smhd", *b"dinf", *b"stbl", *b"free", *b"skip"],
    )?;
    let refs = data_references(p, unique(&boxes, b"dinf")?)?;
    let stbl = unique(&boxes, b"stbl")?;
    let boxes = children(p, stbl)?;
    allowed(
        &boxes,
        &[
            *b"stsd", *b"stts", *b"ctts", *b"stsc", *b"stsz", *b"stz2", *b"stco", *b"co64",
            *b"stss", *b"sdtp", *b"stdp", *b"padb", *b"free", *b"skip", *b"sgpd", *b"sbgp",
        ],
    )?;
    sample_groups(p, &boxes)?;
    sample_descriptions(p, unique(&boxes, b"stsd")?, handler, refs)?;
    let offsets: Vec<_> = boxes
        .iter()
        .filter(|a| &a.name == b"stco" || &a.name == b"co64")
        .collect();
    if offsets.len() != 1 {
        return Err(invalid("missing or duplicate chunk offset table"));
    }
    Ok(*offsets[0])
}
fn metadata<R: Read + Seek>(p: &mut Parser<R>, udta: Atom) -> io::Result<()> {
    let boxes = children(p, udta)?;
    allowed(&boxes, &[*b"meta", *b"free", *b"skip"])?;
    for meta in boxes.iter().filter(|a| &a.name == b"meta") {
        if p.field::<4>(*meta, 0)? != [0; 4] {
            return Err(invalid("unsupported metadata version"));
        }
        let boxes = p.children(meta.start + 4, meta.end)?;
        allowed(&boxes, &[*b"hdlr", *b"ilst", *b"free", *b"skip"])?;
        for ilst in boxes.iter().filter(|a| &a.name == b"ilst") {
            for item in children(p, *ilst)? {
                let boxes = children(p, item)?;
                allowed(&boxes, &[*b"data", *b"mean", *b"name"])?;
            }
        }
    }
    Ok(())
}
fn copy_range(input: &mut File, output: &mut File, start: u64, len: u64) -> io::Result<()> {
    input.seek(SeekFrom::Start(start))?;
    if io::copy(&mut input.take(len), output)? != len {
        return Err(invalid("truncated MP4 while copying"));
    }
    Ok(())
}
/// Moves the index of a self-contained MP4 to the front without re-encoding. Never overwrites
/// `output`.
pub fn remux(input: &Path, output: &Path) -> io::Result<()> {
    super::probe(io::BufReader::new(File::open(input)?))?;
    crate::publish::publish(output, |partial| write(input, partial))
}

/// Reorders a self-contained MP4 to ftyp, moov, mdat without buffering media.
fn write(input: &Path, output: &Path) -> io::Result<()> {
    let mut p = Parser {
        input: File::open(input)?,
        boxes: 0,
    };
    let end = p.input.seek(SeekFrom::End(0))?;
    let boxes = p.children(0, end)?;
    allowed(&boxes, &[*b"ftyp", *b"moov", *b"mdat", *b"free", *b"skip"])?;
    let ftyp = unique(&boxes, b"ftyp")?;
    let moov = unique(&boxes, b"moov")?;
    let mdat = unique(&boxes, b"mdat")?;
    let mut head = 0;
    let mut ftyp_head = 0;
    let mut moov_head = 0;
    let mut mdat_head = 0;
    for atom in &boxes {
        match &atom.name {
            b"ftyp" => ftyp_head = head,
            b"moov" => moov_head = head,
            b"mdat" => mdat_head = head,
            _ => {}
        }
        head = atom.end;
    }
    if p.read_at::<4>(ftyp_head, ftyp.end)? == [0; 4] {
        return Err(invalid("zero-sized ftyp is unsupported"));
    }
    let ftyp_size = ftyp.end - ftyp_head;
    let moov_size = moov.end - moov_head;
    check_moov_size(moov_size)?;
    let new_start = ftyp_size
        .checked_add(moov_size)
        .and_then(|n| n.checked_add(mdat.start - mdat_head))
        .ok_or_else(|| invalid("output offset overflow"))?;
    new_start
        .checked_add(mdat.end - mdat.start)
        .ok_or_else(|| invalid("output size overflow"))?;
    p.input.seek(SeekFrom::Start(moov_head))?;
    let mut data = vec![0; moov_size as usize];
    p.input.read_exact(&mut data)?;
    // A zero-sized moov originally consumed the rest of the file; make it explicit.
    if data[..4] == [0; 4] {
        data[..4].copy_from_slice(&(moov_size as u32).to_be_bytes());
    }
    let mut m = Parser {
        input: Cursor::new(data.as_slice()),
        boxes: 0,
    };
    let root = unique(&m.children(0, moov_size)?, b"moov")?;
    let boxes = children(&mut m, root)?;
    allowed(&boxes, &[*b"mvhd", *b"trak", *b"udta", *b"free", *b"skip"])?;
    unique(&boxes, b"mvhd")?;
    let tracks: Vec<_> = boxes.iter().filter(|a| &a.name == b"trak").collect();
    if tracks.is_empty() || tracks.len() > MAX_TRACKS {
        return Err(invalid("invalid track count"));
    }
    let mut tables = Vec::new();
    for track in tracks {
        tables.push(track_patches(&mut m, *track)?);
    }
    for udta in boxes.iter().filter(|a| &a.name == b"udta") {
        metadata(&mut m, *udta)?;
    }
    for table in tables {
        patch_table(&mut data, table, mdat.start, mdat.end, new_start)?;
    }
    let mut out = File::create(output)?;
    copy_range(&mut p.input, &mut out, ftyp_head, ftyp_size)?;
    out.write_all(&data)?;
    copy_range(&mut p.input, &mut out, mdat_head, mdat.end - mdat_head)?;
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    fn table(name: &[u8; 4], offsets: &[u64]) -> Vec<u8> {
        let width = if name == b"co64" { 8 } else { 4 };
        let mut data = Vec::new();
        data.extend_from_slice(&((16 + width * offsets.len()) as u32).to_be_bytes());
        data.extend_from_slice(name);
        data.extend_from_slice(&[0; 4]);
        data.extend_from_slice(&(offsets.len() as u32).to_be_bytes());
        for offset in offsets {
            if width == 8 {
                data.extend_from_slice(&offset.to_be_bytes());
            } else {
                data.extend_from_slice(&(*offset as u32).to_be_bytes());
            }
        }
        data
    }
    fn patch(data: &mut Vec<u8>, old_start: u64, old_end: u64, new_start: u64) -> io::Result<()> {
        let mut parser = Parser {
            input: Cursor::new(data.as_slice()),
            boxes: 0,
        };
        let atom = parser.children(0, data.len() as u64)?[0];
        patch_table(data, atom, old_start, old_end, new_start)
    }
    #[test]
    fn relocates_stco_and_co64_in_both_directions() {
        let mut stco = table(b"stco", &[100, 109]);
        patch(&mut stco, 100, 110, 200).unwrap();
        assert_eq!(&stco[16..24], &[0, 0, 0, 200, 0, 0, 0, 209]);
        let mut co64 = table(b"co64", &[u32::MAX as u64 + 5]);
        patch(&mut co64, u32::MAX as u64, u32::MAX as u64 + 10, 7).unwrap();
        assert_eq!(u64::from_be_bytes(co64[16..24].try_into().unwrap()), 12);
    }
    #[test]
    fn rejects_offsets_outside_payload_and_stco_overflow() {
        for offset in [99, 110] {
            assert!(patch(&mut table(b"stco", &[offset]), 100, 110, 0).is_err());
        }
        assert!(patch(&mut table(b"stco", &[109]), 100, 110, u32::MAX as u64).is_err());
        assert!(patch(&mut table(b"co64", &[109]), 100, 110, u64::MAX).is_err());
    }
    #[test]
    fn enforces_metadata_allocation_limit() {
        assert!(check_moov_size(MAX_MOOV).is_ok());
        assert!(check_moov_size(MAX_MOOV + 1).is_err());
    }
    fn boxed(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut data = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        data.extend_from_slice(name);
        data.extend_from_slice(body);
        data
    }
    #[test]
    fn accepts_only_supported_sample_group_types() {
        for name in [b"sgpd", b"sbgp"] {
            for (body, valid) in [
                (&b"\0\0\0\0roll"[..], true),
                (&b"\0\0\0\0prol"[..], true),
                (&b"\0\0\0\0junk"[..], false),
                (&b"\0\0\0\0rol"[..], false),
                (&b"\0\0\0"[..], false),
            ] {
                let mut data = boxed(name, body);
                data.extend(boxed(b"free", &[]));
                let original = data.clone();
                let mut parser = Parser {
                    input: Cursor::new(data.as_slice()),
                    boxes: 0,
                };
                let boxes = parser.children(0, data.len() as u64).unwrap();
                assert_eq!(sample_groups(&mut parser, &boxes).is_ok(), valid);
                assert_eq!(data, original);
            }
        }
    }
    #[test]
    fn rejects_external_data_references_and_encrypted_entries() {
        for (flags, valid) in [([0, 0, 0, 1], true), ([0, 0, 0, 0], false)] {
            let mut body = vec![0, 0, 0, 0, 0, 0, 0, 1];
            body.extend(boxed(b"url ", &flags));
            let data = boxed(b"dinf", &boxed(b"dref", &body));
            let mut parser = Parser {
                input: Cursor::new(data.as_slice()),
                boxes: 0,
            };
            let root = parser.children(0, data.len() as u64).unwrap()[0];
            assert_eq!(data_references(&mut parser, root).is_ok(), valid);
        }
        let mut entry = [0; 28];
        entry[7] = 1;
        let mut body = vec![0, 0, 0, 0, 0, 0, 0, 1];
        body.extend(boxed(b"enca", &entry));
        let data = boxed(b"stsd", &body);
        let mut parser = Parser {
            input: Cursor::new(data.as_slice()),
            boxes: 0,
        };
        let root = parser.children(0, data.len() as u64).unwrap()[0];
        assert!(sample_descriptions(&mut parser, root, *b"soun", 1).is_err());
    }
    #[test]
    fn rejects_truncated_and_malformed_tables() {
        let mut data = table(b"co64", &[100]);
        data[12..16].copy_from_slice(&2u32.to_be_bytes());
        assert!(patch(&mut data, 100, 110, 0).is_err());
        let mut data = table(b"stco", &[100]);
        data[8] = 1;
        assert!(patch(&mut data, 100, 110, 0).is_err());
        let mut data = table(b"stco", &[100]);
        data.pop();
        assert!(patch(&mut data, 100, 110, 0).is_err());
    }
}
