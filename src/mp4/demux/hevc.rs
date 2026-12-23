use super::*;

fn decoder_error(err: rusty_h265::Error) -> io::Error {
    Error::new(ErrorKind::InvalidData, format!("HEVC decoder: {err}"))
}

fn nal_header(nal: &[u8]) -> io::Result<u8> {
    let header =
        rusty_h265::nal::NalHeader::parse(nal).ok_or_else(|| invalid("invalid HEVC NAL header"))?;
    if header.layer_id != 0 || nal.len() < 3 {
        return Err(invalid("unsupported HEVC NAL layer or empty payload"));
    }
    Ok(header.nal_type.id())
}

fn for_nals(
    data: &[u8],
    width: usize,
    mut visit: impl FnMut(&[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if !matches!(width, 1 | 2 | 4) || data.is_empty() {
        return Err(invalid("invalid HEVC NAL length width or empty sample"));
    }
    let mut cursor = 0usize;
    while cursor < data.len() {
        let end = cursor
            .checked_add(width)
            .filter(|&n| n <= data.len())
            .ok_or_else(|| invalid("truncated HEVC NAL length"))?;
        let len = data[cursor..end]
            .iter()
            .fold(0usize, |n, &b| (n << 8) | usize::from(b));
        cursor = end;
        let end = cursor
            .checked_add(len)
            .filter(|&n| n <= data.len())
            .ok_or_else(|| invalid("invalid HEVC NAL length"))?;
        let nal = &data[cursor..end];
        nal_header(nal)?;
        visit(nal)?;
        cursor = end;
    }
    Ok(())
}

fn hevc_config(data: &[u8]) -> io::Result<(usize, Vec<&[u8]>)> {
    if data.len() < 23
        || data[0] != 1
        || data[13] & 0xf0 != 0xf0
        || data[15] & 0xfc != 0xfc
        || data[16] & 0xfc != 0xfc
        || data[17] & 0xf8 != 0xf8
        || data[18] & 0xf8 != 0xf8
    {
        return Err(invalid("invalid HEVC configuration"));
    }
    let width = usize::from((data[21] & 3) + 1);
    if width == 3 {
        return Err(invalid("invalid HEVC NAL length width"));
    }
    let mut cursor = 23usize;
    let mut nals = Vec::new();
    for _ in 0..data[22] {
        let header = data
            .get(cursor..cursor + 3)
            .ok_or_else(|| invalid("truncated HEVC array"))?;
        if header[0] & 0x40 != 0 {
            return Err(invalid("invalid HEVC array header"));
        }
        let kind = header[0] & 0x3f;
        let count = u16::from_be_bytes([header[1], header[2]]);
        cursor += 3;
        for _ in 0..count {
            let length = data
                .get(cursor..cursor + 2)
                .ok_or_else(|| invalid("truncated HEVC parameter length"))?;
            let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
            cursor += 2;
            let end = cursor
                .checked_add(length)
                .filter(|&n| n <= data.len())
                .ok_or_else(|| invalid("truncated HEVC parameter set"))?;
            let nal = &data[cursor..end];
            if nal_header(nal)? != kind {
                return Err(invalid("HEVC array NAL type mismatch"));
            }
            nals.push(nal);
            cursor = end;
        }
    }
    if cursor != data.len() {
        return Err(invalid("trailing HEVC configuration data"));
    }
    Ok((width, nals))
}

fn push_nal(dec: &mut rusty_h265::Decoder, nal: &[u8], ten: bool) -> io::Result<()> {
    let kind = nal_header(nal)?;
    if kind == 33 {
        let rbsp = rusty_h265::nal::unescape(&nal[2..]);
        let sps = rusty_h265::ps::parse_sps(&rbsp.data).map_err(decoder_error)?;
        let depth = if ten { 10 } else { 8 };
        if sps.width == 0
            || sps.height == 0
            || sps.width > 4096
            || sps.height > 4096
            || u64::from(sps.width) * u64::from(sps.height) > 8_294_400
            || sps.chroma_format_idc != 1
            || sps.separate_colour_plane_flag
            || sps.bit_depth_luma != depth
            || sps.bit_depth_chroma != depth
        {
            return Err(invalid("unsupported HEVC dimensions, chroma, or bit depth"));
        }
    }
    dec.push_nal(nal, None).map_err(decoder_error)
}

fn drain(
    dec: &mut rusty_h265::Decoder,
    ten: bool,
    emit: &mut impl FnMut(usize, usize, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    loop {
        let frame = match dec.next_frame() {
            Ok(frame) => frame,
            Err(rusty_h265::Error::Again | rusty_h265::Error::Eof) => return Ok(()),
            Err(err) => return Err(decoder_error(err)),
        };
        let depth = if ten { 10 } else { 8 };
        if frame.width == 0
            || frame.height == 0
            || frame.width > 4096
            || frame.height > 4096
            || frame.width * frame.height > 8_294_400
            || frame.width % 2 != 0
            || frame.height % 2 != 0
            || frame.picture.chroma_format_idc != 1
            || frame.picture.bit_depth_luma != depth
            || frame.picture.bit_depth_chroma != depth
        {
            return Err(invalid("unsupported HEVC output format"));
        }
        let mut data = Vec::new();
        frame.write_yuv(&mut data);
        emit(frame.width, frame.height, &data)?;
    }
}

/// Sample format announced by an HEVC track.
pub(crate) struct Format {
    pub ten: bool,
    /// ISO 23091-2 transfer characteristics. 16 is PQ, 18 is HLG.
    pub transfer: u8,
}

/// Returns None when the first sample entry of the video track is not HEVC.
pub(crate) fn format(input: &mut (impl Read + Seek), track: u32) -> io::Result<Option<Format>> {
    let mut p = Parser { input, boxes: 0 };
    let (_, boxes, _, _) = track_tables(&mut p, track)?;
    let sd = unique(&boxes, b"stsd")?;
    let entries = p.children(sd.start + 8, sd.end)?;
    if !matches!(entries.first(), Some(e) if matches!(&e.name, b"hvc1" | b"hev1")) {
        return Ok(None);
    }
    let (data, children) = configuration(&mut p, entries[0])?;
    let (_, nals) = hevc_config(&data)?;
    let ten = match data[17] & 7 {
        0 => false,
        2 => true,
        _ => return Err(invalid("expected 8 or 10-bit HEVC")),
    };
    if let Some(&colour) = children.iter().find(|a| &a.name == b"colr")
        && matches!(&p.field::<4>(colour, 0)?, b"nclx" | b"nclc")
    {
        let [_, transfer] = p.field::<2>(colour, 6)?;
        return Ok(Some(Format { ten, transfer }));
    }
    let mut transfer = 2;
    for nal in nals {
        if nal_header(nal)? == 33 {
            let rbsp = rusty_h265::nal::unescape(&nal[2..]);
            let sps = rusty_h265::ps::parse_sps(&rbsp.data).map_err(decoder_error)?;
            transfer = sps.vui.map_or(transfer, |v| v.transfer_characteristics);
        }
    }
    Ok(Some(Format { ten, transfer }))
}

/// Reads the hvcC payload of a sample entry and lists the entry's child boxes.
fn configuration<R: Read + Seek>(
    p: &mut Parser<R>,
    entry: Atom,
) -> io::Result<(Vec<u8>, Vec<Atom>)> {
    if !matches!(&entry.name, b"hvc1" | b"hev1") || entry.end - entry.start < 78 {
        return Err(invalid("expected hvc1 or hev1 sample entry"));
    }
    let children = p.extensions(entry.start + 78, entry.end)?;
    let config = unique(&children, b"hvcC")?;
    let size = usize::try_from(config.end - config.start)
        .map_err(|_| invalid("HEVC configuration too large"))?;
    if size > MAX_SAMPLE_BYTES {
        return Err(invalid("HEVC configuration too large"));
    }
    let mut data = vec![0; size];
    p.input.seek(SeekFrom::Start(config.start))?;
    p.input.read_exact(&mut data)?;
    Ok((data, children))
}

/// Decodes a non-fragmented HEVC MP4 track to planar 4:2:0 frames in display order.
pub fn software_hevc(
    input: impl Read + Seek,
    track: u32,
    ten: bool,
    emit: impl FnMut(usize, usize, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    software_hevc_from(input, track, ten, 0, emit)
}

/// Like `software_hevc`, but emits only from display rank `first` and decodes only from the
/// keyframe before it.
pub(crate) fn software_hevc_from(
    input: impl Read + Seek,
    track: u32,
    ten: bool,
    first: usize,
    mut emit: impl FnMut(usize, usize, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut p = Parser { input, boxes: 0 };
    let (mdat, boxes, descriptions, handler) = track_tables(&mut p, track)?;
    if &handler != b"vide" || descriptions != 1 {
        return Err(invalid("expected a single HEVC video description"));
    }
    let sd = unique(&boxes, b"stsd")?;
    let entries = p.children(sd.start + 8, sd.end)?;
    let entry = *entries
        .first()
        .ok_or_else(|| invalid("missing HEVC entry"))?;
    let (data, _) = configuration(&mut p, entry)?;
    let (width, nals) = hevc_config(&data)?;
    let mut dec = rusty_h265::Decoder::new();
    dec.max_luma_samples = 8_294_400;
    for nal in nals {
        push_nal(&mut dec, nal, ten)?;
    }
    let layout = layout(&mut p, &boxes, descriptions)?;
    let ranks = if first > 0 {
        timing::display_ranks(&mut p, &boxes, layout.samples)?
    } else {
        vec![]
    };
    let mut locations = Vec::with_capacity(layout.samples as usize);
    walk(&mut p, mdat, layout, |_, pos, size| {
        if size == 0 || size as usize > MAX_SAMPLE_BYTES {
            return Err(invalid("invalid HEVC sample size"));
        }
        locations.push((pos, size));
        Ok(())
    })?;
    let start = restart(&ranks, first, |i| {
        is_key(&mut p.input, locations[i], width, |header| {
            match header >> 1 & 63 {
                16..=21 => Some(true),
                0..=31 => Some(false),
                _ => None,
            }
        })
    })?;
    let mut skip = first;
    if let Some(&base) = ranks.get(start)
        && base as usize <= first
    {
        // Pictures displayed before the keyframe may refer to samples before it. Nothing
        // displayed after it may refer to them.
        skip -= base as usize;
        locations = (start..locations.len())
            .filter(|&i| ranks[i] >= base)
            .map(|i| locations[i])
            .collect();
    }
    let expected = locations.len();
    let mut produced = 0;
    let mut dimensions = None;
    let mut checked = |w, h, data: &[u8]| {
        if produced >= expected || dimensions.is_some_and(|d| d != (w, h)) {
            return Err(invalid("unexpected HEVC frame or dimension change"));
        }
        dimensions = Some((w, h));
        produced += 1;
        if produced <= skip {
            return Ok(());
        }
        emit(w, h, data)
    };
    for (pos, size) in locations {
        let mut sample = vec![0; size as usize];
        p.input.seek(SeekFrom::Start(pos))?;
        p.input.read_exact(&mut sample)?;
        for_nals(&sample, width, |nal| {
            push_nal(&mut dec, nal, ten)?;
            drain(&mut dec, ten, &mut checked)
        })?;
    }
    dec.flush();
    drain(&mut dec, ten, &mut checked)?;
    if produced == 0 || produced != expected {
        return Err(invalid("incomplete HEVC video"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    mod reference {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/examples/rattle_hevc/src/lib.rs"
        ));
    }

    #[test]
    fn all_single_layer_nal_headers_match_reference() {
        let mut accepted = 0;
        for word in 0..=u16::MAX {
            let [hi, lo] = word.to_be_bytes();
            let expected = reference::classify(word);
            let parsed = nal_header(&[hi, lo, 0x80]).ok();
            assert_eq!(parsed, expected, "header {word:04x}");
            assert!(nal_header(&[hi, lo]).is_err());
            accepted += usize::from(parsed.is_some());
        }
        assert_eq!(accepted, 64 * 7);
        assert!(nal_header(&[]).is_err());
        assert!(nal_header(&[0]).is_err());
    }

    fn config() -> Vec<u8> {
        let mut data = vec![0; 23];
        data[0] = 1;
        data[13] = 0xf0;
        data[15] = 0xfc;
        data[16] = 0xfd;
        data[17] = 0xf8;
        data[18] = 0xf8;
        data[21] = 3;
        data[22] = 1;
        data.extend_from_slice(&[0xa0, 0, 1, 0, 3, 0x40, 1, 0x80]);
        data
    }

    #[test]
    fn config_rejects_truncation_and_trailing_bytes() {
        let data = config();
        assert_eq!(hevc_config(&data).unwrap().0, 4);
        for len in 0..data.len() {
            assert!(hevc_config(&data[..len]).is_err());
        }
        let mut extra = data;
        extra.push(0);
        assert!(hevc_config(&extra).is_err());
        let mut bad_type = config();
        bad_type[23] = 0xa1;
        assert!(hevc_config(&bad_type).is_err());
        let mut bad_width = config();
        bad_width[21] = 2;
        assert!(hevc_config(&bad_width).is_err());
    }

    #[test]
    fn packet_lengths_and_headers_are_checked() {
        let mut nals = Vec::new();
        for_nals(&[0, 0, 0, 3, 0x02, 1, 0x80], 4, |n| {
            nals.push(n.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(nals, [vec![2, 1, 0x80]]);
        assert!(for_nals(&[3, 2, 1, 0x80], 1, |_| Ok(())).is_ok());
        assert!(for_nals(&[0, 3, 2, 1, 0x80], 2, |_| Ok(())).is_ok());
        for data in [
            &[0, 0, 0][..],
            &[0, 0, 0, 3, 2, 1],
            &[0, 0, 0, 0],
            &[0, 0, 0, 2, 2, 0],
        ] {
            assert!(for_nals(data, 4, |_| Ok(())).is_err());
        }
    }
}
