//! Bounded Matroska/WebM packet index for seekable local files.
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    fn elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        assert!(payload.len() < 127);
        [id, &[0x80 | payload.len() as u8], payload].concat()
    }
    fn fixture(flags: u8) -> Vec<u8> {
        let simple = [0x81, 0xff, 0xfe, flags, 0xaa, 0xbb];
        let group = elem(&[0xa0], &elem(&[0xa1], &[0x81, 0, 3, 0, 0xcc]));
        file(&[elem(&[0xa3], &simple), group].concat())
    }
    fn laced(flags: u8, body: &[u8]) -> Vec<u8> {
        file(&elem(&[0xa3], &[&[0x81, 0xff, 0xfe, flags], body].concat()))
    }
    fn file(blocks: &[u8]) -> Vec<u8> {
        let header = elem(&[0x1a, 0x45, 0xdf, 0xa3], &elem(&[0x42, 0x82], b"webm"));
        let info = elem(
            &[0x15, 0x49, 0xa9, 0x66],
            &elem(&[0x2a, 0xd7, 0xb1], &[0x0f, 0x42, 0x40]),
        );
        let video = elem(
            &[0xe0],
            &[elem(&[0xb0], &[64]), elem(&[0xba], &[32])].concat(),
        );
        let track = elem(
            &[0xae],
            &[
                elem(&[0xd7], &[1]),
                elem(&[0x86], b"V_AV1"),
                elem(&[0x63, 0xa2], &[1, 2]),
                elem(&[0x23, 0xe3, 0x83], &[10]),
                video,
            ]
            .concat(),
        );
        let tracks = elem(&[0x16, 0x54, 0xae, 0x6b], &track);
        let cluster = elem(
            &[0x1f, 0x43, 0xb6, 0x75],
            &[&elem(&[0xe7], &[5]), blocks].concat(),
        );
        [
            header,
            vec![0x18, 0x53, 0x80, 0x67, 0xff],
            info,
            tracks,
            cluster,
        ]
        .concat()
    }
    #[test]
    fn indexes_unknown_segment_and_signed_blocks() {
        let data = fixture(0);
        let index = read(&mut Cursor::new(&data)).unwrap();
        assert_eq!(index.format, "webm");
        assert_eq!(index.tracks.len(), 1);
        let track = &index.tracks[0];
        assert_eq!(
            (track.number, track.codec.as_str(), track.private.as_slice()),
            (1, "V_AV1", &[1, 2][..])
        );
        assert_eq!((track.width, track.height, track.default_ns), (64, 32, 10));
        assert_eq!(track.packets.len(), 2);
        assert_eq!(
            (track.packets[0].pts_ns, track.packets[0].size),
            (3_000_000, 2)
        );
        assert_eq!(track.packets[1].pts_ns, 8_000_000);
        assert_eq!(
            &data[track.packets[0].offset as usize..][..2],
            &[0xaa, 0xbb]
        );
        assert_eq!(data[track.packets[1].offset as usize], 0xcc);
    }
    #[test]
    fn supports_negative_pts_and_all_ones_track_vint() {
        let mut data = fixture(0);
        let track = data.windows(3).position(|x| x == [0xd7, 0x81, 1]).unwrap();
        data[track + 2] = 127;
        let block = data
            .windows(6)
            .position(|x| x == [0x81, 0xff, 0xfe, 0, 0xaa, 0xbb])
            .unwrap();
        data[block] = 0xff;
        data[block + 1..block + 3].copy_from_slice(&(-7i16).to_be_bytes());
        let group = data
            .windows(5)
            .position(|x| x == [0x81, 0, 3, 0, 0xcc])
            .unwrap();
        data[group] = 0xff;
        let index = read(&mut Cursor::new(data)).unwrap();
        assert_eq!(index.tracks[0].packets[0].pts_ns, -2_000_000);
        assert_eq!(index.tracks[0].packets[1].pts_ns, 8_000_000);
    }
    #[test]
    fn rejects_truncated_elements() {
        let mut data = fixture(0);
        data.pop();
        assert!(read(&mut Cursor::new(data)).is_err());
    }
    #[test]
    fn splits_laced_blocks_into_timed_frames() {
        const XIPH: u8 = 2;
        const FIXED: u8 = 4;
        const EBML: u8 = 6;
        let frames = |lacing, body: &[u8]| {
            let index = read(&mut Cursor::new(laced(lacing, body)))?;
            let packets = &index.tracks[0].packets;
            let first = packets[0].offset;
            Ok::<_, io::Error>(
                packets
                    .iter()
                    .map(|p| (p.offset - first, p.size, p.pts_ns))
                    .collect::<Vec<_>>(),
            )
        };
        // Three frames of 1, 3 and 2 bytes, 10 ns apart from the block time on.
        let expected = [(0, 1, 3_000_000), (1, 3, 3_000_010), (4, 2, 3_000_020)];
        assert_eq!(
            frames(XIPH, &[2, 1, 3, 1, 2, 2, 2, 3, 3]).unwrap(),
            expected
        );
        // The second EBML size is stored as a difference of +2, biased by 63.
        let ebml = [2, 0x81, 0x80 | 65, 1, 2, 2, 2, 3, 3];
        assert_eq!(frames(EBML, &ebml).unwrap(), expected);
        assert_eq!(
            frames(FIXED, &[1, 1, 1, 2, 2]).unwrap(),
            [(0, 2, 3_000_000), (2, 2, 3_000_010)]
        );
        assert_eq!(frames(XIPH, &[0, 1]).unwrap(), [(0, 1, 3_000_000)]);
        let long = [&[1, 255, 0][..], &[7; 57]].concat();
        for (lacing, body) in [
            (XIPH, &[][..]),
            (XIPH, &[1]),
            (XIPH, &[1, 9, 1, 1]),
            (XIPH, &long),
            (FIXED, &[1, 1, 1, 1]),
            (EBML, &[2, 0x81, 0x80, 1, 1]),
        ] {
            assert!(frames(lacing, body).is_err(), "{lacing} {body:?}");
        }
    }
    #[test]
    fn rejects_bad_document_type_and_size() {
        let mut data = fixture(0);
        let offset = data.windows(4).position(|x| x == b"webm").unwrap();
        data[offset..offset + 4].copy_from_slice(b"nope");
        assert!(read(&mut Cursor::new(data)).is_err());
        assert!(read(&mut Cursor::new(vec![0x1a, 0x45, 0xdf, 0xa3, 0xff])).is_err());
    }
}
use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
#[derive(Debug)]
pub struct Index {
    pub format: String,
    pub tracks: Vec<Track>,
}
#[derive(Debug, Default)]
pub struct Track {
    pub number: u64,
    pub codec: String,
    pub private: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub default_ns: u64,
    /// Codec delay already included in the packet times.
    pub delay_ns: u64,
    pub packets: Vec<Packet>,
}
#[derive(Debug)]
pub struct Packet {
    pub offset: u64,
    pub size: u32,
    pub pts_ns: i64,
}
const MAX_ELEMENTS: usize = 4_000_000;
const MAX_PACKETS: usize = 1_000_000;
const MAX_TRACKS: usize = 256;
const MAX_PRIVATE: u64 = 1_048_576;
const MAX_STRING: u64 = 4096;
fn invalid(message: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, message)
}
struct Element {
    id: u64,
    start: u64,
    end: u64,
    unknown: bool,
}
struct RawPacket {
    track: u64,
    offset: u64,
    size: u32,
    relative: i16,
    /// Position within a laced block.
    lace: u8,
    cluster: u64,
}
struct Parser<'a, R> {
    input: &'a mut R,
    elements: usize,
    raw: Vec<RawPacket>,
    tracks: Vec<Track>,
    scale: u64,
}
impl<R: Read + Seek> Parser<'_, R> {
    fn pos(&mut self) -> io::Result<u64> {
        self.input.stream_position()
    }
    fn seek(&mut self, pos: u64) -> io::Result<()> {
        self.input.seek(SeekFrom::Start(pos))?;
        Ok(())
    }
    fn byte(&mut self, end: u64) -> io::Result<u8> {
        if self.pos()? >= end {
            return Err(invalid("truncated EBML value"));
        }
        let mut b = [0];
        self.input.read_exact(&mut b)?;
        Ok(b[0])
    }
    // IDs retain the marker; sizes and block track numbers discard it.
    fn vint(&mut self, end: u64, id: bool) -> io::Result<(u64, bool)> {
        let first = self.byte(end)?;
        if first == 0 {
            return Err(invalid("invalid EBML variable integer"));
        }
        let width = first.leading_zeros() as usize + 1;
        if width > if id { 4 } else { 8 } {
            return Err(invalid("EBML integer too wide"));
        }
        let marker = 0x80u8 >> (width - 1);
        let mut value = if id { first } else { first & (marker - 1) } as u64;
        for _ in 1..width {
            value = (value << 8) | u64::from(self.byte(end)?);
        }
        let unknown = !id && value == (1u64 << (7 * width)) - 1;
        Ok((value, unknown))
    }
    fn element(&mut self, limit: u64, allow_unknown: bool) -> io::Result<Element> {
        self.elements += 1;
        if self.elements > MAX_ELEMENTS {
            return Err(invalid("too many EBML elements"));
        }
        let (id, _) = self.vint(limit, true)?;
        let (size, unknown) = self.vint(limit, false)?;
        if unknown && !allow_unknown {
            return Err(invalid("unknown element size"));
        }
        let start = self.pos()?;
        let end = if unknown {
            limit
        } else {
            start
                .checked_add(size)
                .filter(|&n| n <= limit)
                .ok_or_else(|| invalid("element exceeds parent"))?
        };
        Ok(Element {
            id,
            start,
            end,
            unknown,
        })
    }
    fn uint(&mut self, e: &Element) -> io::Result<u64> {
        let len = e.end - e.start;
        if !(1..=8).contains(&len) {
            return Err(invalid("invalid unsigned integer size"));
        }
        let mut value = 0u64;
        for _ in 0..len {
            value = (value << 8) | u64::from(self.byte(e.end)?);
        }
        Ok(value)
    }
    fn bytes(&mut self, e: &Element, max: u64) -> io::Result<Vec<u8>> {
        let len = e.end - e.start;
        if len > max {
            return Err(invalid("metadata too large"));
        }
        let mut bytes = vec![0; len as usize];
        self.input.read_exact(&mut bytes)?;
        Ok(bytes)
    }
    fn string(&mut self, e: &Element) -> io::Result<String> {
        String::from_utf8(self.bytes(e, MAX_STRING)?).map_err(|_| invalid("invalid UTF-8 metadata"))
    }
    fn header(&mut self, end: u64) -> io::Result<String> {
        let mut format = None;
        while self.pos()? < end {
            let e = self.element(end, false)?;
            if e.id == 0x4282 {
                format = Some(self.string(&e)?);
            }
            self.seek(e.end)?;
        }
        match format.as_deref() {
            Some("webm" | "matroska") => Ok(format.unwrap()),
            _ => Err(invalid("unsupported EBML DocType")),
        }
    }
    fn info(&mut self, end: u64) -> io::Result<()> {
        while self.pos()? < end {
            let e = self.element(end, false)?;
            if e.id == 0x2ad7b1 {
                self.scale = self.uint(&e)?;
                if self.scale == 0 {
                    return Err(invalid("zero timestamp scale"));
                }
            }
            self.seek(e.end)?;
        }
        Ok(())
    }
    fn video(&mut self, end: u64, track: &mut Track) -> io::Result<()> {
        while self.pos()? < end {
            let e = self.element(end, false)?;
            match e.id {
                0xb0 => {
                    track.width =
                        u32::try_from(self.uint(&e)?).map_err(|_| invalid("width overflow"))?
                }
                0xba => {
                    track.height =
                        u32::try_from(self.uint(&e)?).map_err(|_| invalid("height overflow"))?
                }
                _ => (),
            }
            self.seek(e.end)?;
        }
        Ok(())
    }
    fn track(&mut self, end: u64) -> io::Result<Track> {
        let mut track = Track::default();
        while self.pos()? < end {
            let e = self.element(end, false)?;
            match e.id {
                0xd7 => track.number = self.uint(&e)?,
                0x86 => track.codec = self.string(&e)?,
                0x63a2 => track.private = self.bytes(&e, MAX_PRIVATE)?,
                0x23e383 => track.default_ns = self.uint(&e)?,
                0x56aa => track.delay_ns = self.uint(&e)?,
                0xe0 => self.video(e.end, &mut track)?,
                _ => (),
            }
            self.seek(e.end)?;
        }
        if track.number == 0 || track.codec.is_empty() {
            return Err(invalid("invalid track"));
        }
        Ok(track)
    }
    fn tracks(&mut self, end: u64) -> io::Result<()> {
        while self.pos()? < end {
            let e = self.element(end, false)?;
            if e.id == 0xae {
                if self.tracks.len() >= MAX_TRACKS {
                    return Err(invalid("too many tracks"));
                }
                let track = self.track(e.end)?;
                if self.tracks.iter().any(|t| t.number == track.number) {
                    return Err(invalid("duplicate track number"));
                }
                self.tracks.push(track);
            }
            self.seek(e.end)?;
        }
        Ok(())
    }
    fn block(&mut self, e: &Element) -> io::Result<()> {
        let (track, _) = self.vint(e.end, false)?;
        if track == 0 {
            return Err(invalid("invalid block track"));
        }
        let hi = self.byte(e.end)?;
        let lo = self.byte(e.end)?;
        let flags = self.byte(e.end)?;
        let sizes = self.frame_sizes(flags >> 1 & 3, e.end)?;
        let mut offset = self.pos()?;
        if self.raw.len() + sizes.len() > MAX_PACKETS {
            return Err(invalid("too many packets"));
        }
        for (lace, size) in (0..).zip(sizes) {
            self.raw.push(RawPacket {
                track,
                offset,
                size: u32::try_from(size).map_err(|_| invalid("block too large"))?,
                relative: i16::from_be_bytes([hi, lo]),
                lace,
                cluster: 0,
            });
            offset += size;
        }
        Ok(())
    }
    /// Reads the size table of a block, leaving the input at its first frame.
    fn frame_sizes(&mut self, lacing: u8, end: u64) -> io::Result<Vec<u64>> {
        if lacing == 0 {
            return Ok(vec![end - self.pos()?]);
        }
        let count = u64::from(self.byte(end)?) + 1;
        if lacing == 2 {
            let total = end - self.pos()?;
            if !total.is_multiple_of(count) {
                return Err(invalid("invalid lacing"));
            }
            return Ok(vec![total / count; count as usize]);
        }
        let mut sizes: Vec<u64> = Vec::with_capacity(count as usize);
        for _ in 1..count {
            let size = match sizes.last() {
                _ if lacing == 1 => {
                    let mut size = 0;
                    loop {
                        let byte = self.byte(end)?;
                        size += u64::from(byte);
                        if byte != 255 {
                            break size;
                        }
                    }
                }
                None => self.vint(end, false)?.0,
                Some(&previous) => {
                    // Later sizes are signed differences, stored with a width-dependent bias.
                    let start = self.pos()?;
                    let (value, _) = self.vint(end, false)?;
                    let width = self.pos()? - start;
                    let bias = (1u64 << (7 * width - 1)) - 1;
                    (previous + value)
                        .checked_sub(bias)
                        .ok_or_else(|| invalid("invalid lacing"))?
                }
            };
            sizes.push(size);
        }
        // The last frame takes the rest.
        let used: u128 = sizes.iter().map(|&n| u128::from(n)).sum();
        let last = u128::from(end - self.pos()?)
            .checked_sub(used)
            .ok_or_else(|| invalid("invalid lacing"))?;
        sizes.push(last as u64);
        Ok(sizes)
    }
    fn group(&mut self, end: u64) -> io::Result<()> {
        while self.pos()? < end {
            let e = self.element(end, false)?;
            if e.id == 0xa1 {
                self.block(&e)?;
            }
            self.seek(e.end)?;
        }
        Ok(())
    }
    fn cluster(&mut self, end: u64) -> io::Result<()> {
        let first = self.raw.len();
        let mut time = None;
        while self.pos()? < end {
            let e = self.element(end, false)?;
            match e.id {
                0xe7 => time = Some(self.uint(&e)?),
                0xa3 => self.block(&e)?,
                0xa0 => self.group(e.end)?,
                _ => (),
            }
            self.seek(e.end)?;
        }
        let time = time.ok_or_else(|| invalid("cluster lacks timestamp"))?;
        for packet in &mut self.raw[first..] {
            packet.cluster = time;
        }
        Ok(())
    }
    fn segment(&mut self, end: u64) -> io::Result<()> {
        while self.pos()? < end {
            let e = self.element(end, false)?;
            match e.id {
                0x1549a966 => self.info(e.end)?,
                0x1654ae6b => self.tracks(e.end)?,
                0x1f43b675 => self.cluster(e.end)?,
                _ => (),
            }
            self.seek(e.end)?;
        }
        Ok(())
    }
}
/// Read packet locations and timestamps without loading packet payloads.
pub fn read(input: &mut (impl Read + Seek)) -> io::Result<Index> {
    let end = input.seek(SeekFrom::End(0))?;
    input.seek(SeekFrom::Start(0))?;
    let mut parser = Parser {
        input,
        elements: 0,
        raw: Vec::new(),
        tracks: Vec::new(),
        scale: 1_000_000,
    };
    let header = parser.element(end, false)?;
    if header.id != 0x1a45dfa3 {
        return Err(invalid("missing EBML header"));
    }
    let format = parser.header(header.end)?;
    parser.seek(header.end)?;
    let mut found_segment = false;
    while parser.pos()? < end {
        let e = parser.element(end, true)?;
        if e.unknown && e.id != 0x18538067 {
            return Err(invalid("unknown top-level element size"));
        }
        if e.id == 0x18538067 {
            if found_segment {
                return Err(invalid("multiple segments unsupported"));
            }
            found_segment = true;
            parser.segment(e.end)?;
        }
        parser.seek(e.end)?;
    }
    if !found_segment || parser.tracks.is_empty() {
        return Err(invalid("missing segment or tracks"));
    }
    for packet in parser.raw {
        let track = parser
            .tracks
            .iter_mut()
            .find(|t| t.number == packet.track)
            .ok_or_else(|| invalid("block references unknown track"))?;
        let ticks = i128::from(packet.cluster) + i128::from(packet.relative);
        let lace = i128::from(packet.lace) * i128::from(track.default_ns);
        let ns = ticks
            .checked_mul(i128::from(parser.scale))
            .and_then(|n| i64::try_from(n.checked_add(lace)?).ok())
            .ok_or_else(|| invalid("timestamp overflow"))?;
        track.packets.push(Packet {
            offset: packet.offset,
            size: packet.size,
            pts_ns: ns,
        });
    }
    Ok(Index {
        format,
        tracks: parser.tracks,
    })
}
