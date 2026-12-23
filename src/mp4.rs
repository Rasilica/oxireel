//! Bounded metadata reader for non-fragmented MP4 files.
pub(crate) mod clip;
mod fragment;
pub use fragment::flatten;
pub(crate) mod demux;
pub use crate::encode::concat::concat_native;
pub(crate) mod mux;
pub(crate) mod remux;
pub(crate) use demux::avc_samples;
pub use demux::extract;
pub use demux::hevc::software_hevc;
pub use demux::stream::{live, stream, vod::package};
use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Rate {
    pub num: u32,
    pub den: u32,
}

impl Rate {
    pub(crate) fn supported(self) -> bool {
        (self.den == 1 && (1..=120).contains(&self.num))
            || (self.den == 1001 && matches!(self.num, 24000 | 30000 | 60000))
    }
}

impl From<u32> for Rate {
    fn from(num: u32) -> Self {
        Self { num, den: 1 }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Sampling {
    #[default]
    Nearest,
    Bilinear,
    Bicubic,
}

#[derive(Clone, Copy)]
pub struct Filters {
    /// Source x, y, width, height in even pixels.
    pub crop: Option<[u32; 4]>,
    pub rotate: u32,
    pub brightness: i32,
    pub contrast: u32,
    pub saturation: u32,
    pub sampling: Sampling,
    pub threads: usize,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            crop: None,
            rotate: 0,
            brightness: 0,
            contrast: 100,
            saturation: 100,
            sampling: Sampling::Nearest,
            threads: 1,
        }
    }
}

pub(crate) struct Edit {
    pub filters: Filters,
    pub start: u32,
    pub end: u32,
    pub width: u32,
    pub height: u32,
    pub flip: bool,
}

/// Native edit interval in milliseconds and output geometry.
pub struct EditOptions {
    pub start_ms: u64,
    pub end_ms: u64,
    pub width: u32,
    pub height: u32,
    pub flip: bool,
    pub gray: bool,
}

/// Validated AAC sample description, packet locations and media timing.
pub(crate) struct Audio {
    pub entry: Vec<u8>,
    pub asc: Vec<u8>,
    pub samples: Vec<(u64, u32)>,
    pub runs: Vec<(u32, u32)>,
    pub scale: u32,
    pub priming: u32,
}

/// Re-encode one constant-rate AVC track and copy optional AAC packets.
/// The caller supplies a new, empty output stream positioned at zero.
pub fn transcode_native(
    mut input: impl Read + Seek,
    output: impl io::Write + Seek,
    gray: bool,
) -> io::Result<()> {
    let (track, rate, count, audio) = demux::native::inspect(&mut input)?;
    let audio = match audio {
        Some(a) if rate.den != 1 => Some(clip::clip(a, rate, 0, count)?),
        other => other,
    };
    crate::encode::transcode(&mut input, output, track, rate, gray, audio.as_ref(), None)
}

/// Select frames by presentation time in [start_ms, end_ms), aligning AAC to the frames.
pub fn edit_native(
    input: impl Read + Seek,
    output: impl io::Write + Seek,
    options: EditOptions,
) -> io::Result<()> {
    edit_filtered(input, output, options, Filters::default())
}

/// Apply source-space cropping and rotation before resizing to the requested dimensions.
pub fn edit_filtered(
    mut input: impl Read + Seek,
    output: impl io::Write + Seek,
    options: EditOptions,
    filters: Filters,
) -> io::Result<()> {
    if !(1..=8).contains(&filters.threads)
        || (filters.threads > 1 && filters.sampling == Sampling::Nearest)
    {
        return Err(invalid(
            "use 1..8 threads with bilinear or bicubic sampling",
        ));
    }
    crate::encode::validate_dimensions(options.width, options.height)?;
    let (track, rate, count, audio) = demux::native::inspect(&mut input)?;
    let ticks = u128::from(rate.den) * 1_000;
    let num = u128::from(rate.num);
    let frame = |ms: u64| (u128::from(ms) * num).div_ceil(ticks);
    let start = frame(options.start_ms);
    let end = frame(options.end_ms).min(u128::from(count));
    let limit = (u128::from(count) * ticks).div_ceil(num);
    if start >= end || u128::from(options.end_ms) > limit {
        return Err(invalid("empty or out-of-bounds edit interval"));
    }
    let edit = Edit {
        filters,
        start: start as u32,
        end: end as u32,
        width: options.width,
        height: options.height,
        flip: options.flip,
    };
    let audio = audio
        .map(|a| clip::clip(a, rate, edit.start, edit.end))
        .transpose()?;
    crate::encode::transcode(
        &mut input,
        output,
        track,
        rate,
        options.gray,
        audio.as_ref(),
        Some(&edit),
    )
}

const MAX_BOXES: usize = 100_000;
const MAX_TRACKS: usize = 1_024;
const MAX_ENTRIES: usize = 1_024;

/// Movie duration and supported audio/video tracks.
#[derive(Debug)]
pub struct Info {
    pub duration_ms: u64,
    pub tracks: Vec<Track>,
}

/// A track's handler type, sample-entry fourcc, and video dimensions.
#[derive(Debug)]
pub struct Track {
    pub kind: &'static str,
    pub codec: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl Info {
    /// Returns a single-line JSON representation of the movie metadata.
    pub fn json(&self) -> String {
        let mut tracks = Vec::with_capacity(self.tracks.len());
        for track in &self.tracks {
            let escaped: Vec<String> = [track.kind, track.codec.as_str()]
                .iter()
                .map(|value| {
                    let mut out = String::new();
                    for c in value.chars() {
                        match c {
                            '"' => out.push_str("\\\""),
                            '\\' => out.push_str("\\\\"),
                            c if c.is_control() || c == '\u{2028}' || c == '\u{2029}' => {
                                out.push_str(&format!("\\u{:04x}", c as u32))
                            }
                            c => out.push(c),
                        }
                    }
                    out
                })
                .collect();
            let dimensions = match (track.width, track.height) {
                (Some(width), Some(height)) => format!(",\"width\":{width},\"height\":{height}"),
                _ => String::new(),
            };
            tracks.push(format!(
                "{{\"kind\":\"{}\",\"codec\":\"{}\"{dimensions}}}",
                escaped[0], escaped[1]
            ));
        }
        format!(
            "{{\"format\":\"mp4\",\"duration_ms\":{},\"tracks\":[{}]}}",
            self.duration_ms,
            tracks.join(",")
        )
    }
}

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, message)
}

#[derive(Clone, Copy)]
struct Atom {
    name: [u8; 4],
    start: u64,
    end: u64,
}

struct Parser<R> {
    input: R,
    boxes: usize,
}

impl<R: Read + Seek> Parser<R> {
    fn read_at<const N: usize>(&mut self, pos: u64, end: u64) -> io::Result<[u8; N]> {
        if pos.checked_add(N as u64).filter(|&n| n <= end).is_none() {
            return Err(invalid("truncated MP4 box"));
        }
        self.input.seek(SeekFrom::Start(pos))?;
        let mut data = [0; N];
        self.input.read_exact(&mut data)?;
        Ok(data)
    }

    fn field<const N: usize>(&mut self, atom: Atom, offset: u64) -> io::Result<[u8; N]> {
        let pos = atom
            .start
            .checked_add(offset)
            .ok_or_else(|| invalid("MP4 offset overflow"))?;
        self.read_at(pos, atom.end)
    }

    fn children(&mut self, mut pos: u64, end: u64) -> io::Result<Vec<Atom>> {
        let mut result = Vec::new();
        while pos < end {
            self.boxes += 1;
            if self.boxes > MAX_BOXES {
                return Err(invalid("too many MP4 boxes"));
            }
            let header = self.read_at::<8>(pos, end)?;
            let size = u32::from_be_bytes(header[..4].try_into().unwrap());
            let name = header[4..8].try_into().unwrap();
            let (length, header_len) = match size {
                0 => (end - pos, 8),
                1 => (u64::from_be_bytes(self.read_at::<8>(pos + 8, end)?), 16),
                n => (u64::from(n), 8),
            };
            if length < header_len {
                return Err(invalid("invalid MP4 box size"));
            }
            let box_end = pos
                .checked_add(length)
                .filter(|&n| n <= end)
                .ok_or_else(|| invalid("MP4 box exceeds parent"))?;
            result.push(Atom {
                name,
                start: pos + header_len,
                end: box_end,
            });
            pos = box_end;
        }
        Ok(result)
    }

    /// Child boxes of a sample entry, which QuickTime may end with a 32-bit zero.
    fn extensions(&mut self, pos: u64, end: u64) -> io::Result<Vec<Atom>> {
        let tail = end.saturating_sub(4);
        if tail >= pos && self.read_at::<4>(tail, end)? == [0; 4] {
            let boxes = self.boxes;
            if let Ok(children) = self.children(pos, tail) {
                return Ok(children);
            }
            self.boxes = boxes;
        }
        self.children(pos, end)
    }

    fn duration(&mut self, atom: Atom) -> io::Result<u64> {
        let version = self.field::<1>(atom, 0)?[0];
        let (timescale, duration) = match version {
            0 => {
                let fields = self.field::<8>(atom, 12)?;
                (
                    u32::from_be_bytes(fields[..4].try_into().unwrap()),
                    u64::from(u32::from_be_bytes(fields[4..].try_into().unwrap())),
                )
            }
            1 => {
                let fields = self.field::<12>(atom, 20)?;
                (
                    u32::from_be_bytes(fields[..4].try_into().unwrap()),
                    u64::from_be_bytes(fields[4..].try_into().unwrap()),
                )
            }
            _ => return Err(invalid("unsupported movie header version")),
        };
        if timescale == 0
            || (version == 0 && duration == u64::from(u32::MAX))
            || duration == u64::MAX
        {
            return Err(invalid("invalid movie duration"));
        }
        u64::try_from(u128::from(duration) * 1000 / u128::from(timescale))
            .map_err(|_| invalid("movie duration overflow"))
    }

    fn track(&mut self, atom: Atom) -> io::Result<Option<Track>> {
        let mdia = unique(&self.children(atom.start, atom.end)?, b"mdia")?;
        let children = self.children(mdia.start, mdia.end)?;
        let hdlr = unique(&children, b"hdlr")?;
        let handler = self.field::<4>(hdlr, 8)?;
        let kind = match &handler {
            b"vide" => "video",
            b"soun" => "audio",
            _ => return Ok(None),
        };
        let minf = unique(&children, b"minf")?;
        let stbl = unique(&self.children(minf.start, minf.end)?, b"stbl")?;
        let stsd = unique(&self.children(stbl.start, stbl.end)?, b"stsd")?;
        let header = self.field::<8>(stsd, 0)?;
        if header[..4] != [0; 4] {
            return Err(invalid("unsupported sample description version"));
        }
        let count = u32::from_be_bytes(header[4..].try_into().unwrap()) as usize;
        if count == 0 || count > MAX_ENTRIES {
            return Err(invalid("invalid sample entry count"));
        }
        let entries = self.children(stsd.start + 8, stsd.end)?;
        if entries.len() != count {
            return Err(invalid("sample entry count mismatch"));
        }
        let entry = entries[0];
        let codec = entry.name.iter().map(|&byte| char::from(byte)).collect();
        let (width, height) = if kind == "video" {
            self.field::<78>(entry, 0)?;
            let dimensions = self.field::<4>(entry, 24)?;
            let width = u16::from_be_bytes(dimensions[..2].try_into().unwrap());
            let height = u16::from_be_bytes(dimensions[2..].try_into().unwrap());
            if width == 0 || height == 0 {
                return Err(invalid("invalid video dimensions"));
            }
            (Some(u32::from(width)), Some(u32::from(height)))
        } else {
            self.field::<28>(entry, 0)?;
            (None, None)
        };
        Ok(Some(Track {
            kind,
            codec,
            width,
            height,
        }))
    }
}

fn unique(atoms: &[Atom], name: &[u8; 4]) -> io::Result<Atom> {
    let mut matches = atoms.iter().filter(|atom| &atom.name == name);
    let atom = *matches.next().ok_or_else(|| invalid("missing MP4 box"))?;
    if matches.next().is_some() {
        return Err(invalid("duplicate MP4 box"));
    }
    Ok(atom)
}

/// Reads metadata, skipping media payloads without buffering them.
pub fn probe(input: impl Read + Seek) -> io::Result<Info> {
    let mut parser = Parser { input, boxes: 0 };
    let end = parser.input.seek(SeekFrom::End(0))?;
    let atoms = parser.children(0, end)?;
    let ftyp = unique(&atoms, b"ftyp")?;
    let size = ftyp.end - ftyp.start;
    if size < 8 || size % 4 != 0 {
        return Err(invalid("invalid MP4 file type"));
    }
    if atoms.iter().any(|atom| &atom.name == b"moof") {
        return Err(invalid("fragmented MP4 is unsupported"));
    }
    let moov = unique(&atoms, b"moov")?;
    let children = parser.children(moov.start, moov.end)?;
    if children.iter().any(|atom| &atom.name == b"mvex") {
        return Err(invalid("fragmented MP4 is unsupported"));
    }
    let duration_ms = parser.duration(unique(&children, b"mvhd")?)?;
    let mut tracks = Vec::new();
    let mut track_count = 0;
    for atom in children.into_iter().filter(|atom| &atom.name == b"trak") {
        track_count += 1;
        if track_count > MAX_TRACKS {
            return Err(invalid("too many MP4 tracks"));
        }
        if let Some(track) = parser.track(atom)? {
            tracks.push(track);
        }
    }
    if tracks.is_empty() {
        return Err(invalid("missing audio or video track"));
    }
    Ok(Info {
        duration_ms,
        tracks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn edit_validates_geometry_before_reading_media() {
        let options = EditOptions {
            start_ms: 0,
            end_ms: 40,
            width: u32::MAX,
            height: 16,
            flip: false,
            gray: false,
        };
        let err = edit_native(Cursor::new([]), Cursor::new(Vec::new()), options).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
    }

    fn atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut out = ((body.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(name);
        out.extend_from_slice(body);
        out
    }

    fn track(handler: &[u8; 4], codec: &[u8; 4]) -> Vec<u8> {
        let mut hdlr = vec![0; 12];
        hdlr[8..12].copy_from_slice(handler);
        let mut entry = vec![0; if handler == b"vide" { 78 } else { 28 }];
        if handler == b"vide" {
            entry[24..26].copy_from_slice(&640u16.to_be_bytes());
            entry[26..28].copy_from_slice(&360u16.to_be_bytes());
        }
        let mut stsd = vec![0; 4];
        stsd.extend_from_slice(&1u32.to_be_bytes());
        stsd.extend(atom(codec, &entry));
        let stbl = atom(b"stbl", &atom(b"stsd", &stsd));
        let minf = atom(b"minf", &stbl);
        let mut mdia = atom(b"hdlr", &hdlr);
        mdia.extend(minf);
        atom(b"trak", &atom(b"mdia", &mdia))
    }

    fn movie(version: u8, tracks: &[Vec<u8>]) -> Vec<u8> {
        let mut mvhd = vec![0; if version == 0 { 20 } else { 32 }];
        mvhd[0] = version;
        if version == 0 {
            mvhd[12..16].copy_from_slice(&1000u32.to_be_bytes());
            mvhd[16..20].copy_from_slice(&2500u32.to_be_bytes());
        } else {
            mvhd[20..24].copy_from_slice(&1000u32.to_be_bytes());
            mvhd[24..32].copy_from_slice(&2500u64.to_be_bytes());
        }
        let mut moov = atom(b"mvhd", &mvhd);
        for track in tracks {
            moov.extend_from_slice(track);
        }
        let mut file = atom(b"ftyp", b"isom\0\0\0\0isom");
        file.extend(atom(b"mdat", &[0; 4]));
        file.extend(atom(b"moov", &moov));
        file
    }

    #[test]
    fn reads_video_audio_and_json() {
        let file = movie(0, &[track(b"vide", b"avc1"), track(b"soun", b"mp4a")]);
        let info = probe(Cursor::new(file)).unwrap();
        assert_eq!(info.duration_ms, 2500);
        assert_eq!(
            info.json(),
            "{\"format\":\"mp4\",\"duration_ms\":2500,\"tracks\":[{\"kind\":\"video\",\"codec\":\"avc1\",\"width\":640,\"height\":360},{\"kind\":\"audio\",\"codec\":\"mp4a\"}]}"
        );
    }

    #[test]
    fn accepts_v1_audio_only_extended_and_zero_size_boxes() {
        let mut file = movie(1, &[track(b"soun", b"mp4a")]);
        let mdat = 20;
        file.splice(
            mdat..mdat + 12,
            [0, 0, 0, 1, b'm', b'd', b'a', b't', 0, 0, 0, 0, 0, 0, 0, 16],
        );
        let moov = mdat + 16;
        file[moov..moov + 4].copy_from_slice(&0u32.to_be_bytes());
        assert_eq!(probe(Cursor::new(file)).unwrap().duration_ms, 2500);
    }

    #[test]
    fn rejects_truncation_invalid_sizes_and_missing_boxes() {
        let file = movie(0, &[track(b"vide", b"avc1")]);
        for len in 0..file.len() {
            assert!(
                probe(Cursor::new(&file[..len])).is_err(),
                "accepted truncation at {len}"
            );
        }
        let mut bad = file.clone();
        bad[..4].copy_from_slice(&7u32.to_be_bytes());
        assert!(probe(Cursor::new(bad)).is_err());
        assert!(probe(Cursor::new(atom(b"ftyp", b"isom\0\0\0\0"))).is_err());
        assert!(probe(Cursor::new(movie(0, &[]))).is_err());
    }

    #[test]
    fn escapes_untrusted_fourcc_in_json() {
        let info = probe(Cursor::new(movie(0, &[track(b"soun", b"a\"\\\n")]))).unwrap();
        assert!(info.json().contains("a\\\"\\\\\\u000a"));
        assert!(!info.json().contains('\n'));
    }

    #[test]
    fn rejects_invalid_duration_counts_and_fragments() {
        let file = movie(0, &[track(b"vide", b"avc1")]);
        let mut zero_timescale = file.clone();
        let mvhd = file.windows(4).position(|w| w == b"mvhd").unwrap();
        zero_timescale[mvhd + 16..mvhd + 20].fill(0);
        assert!(probe(Cursor::new(zero_timescale)).is_err());
        let mut wrong_count = file.clone();
        let stsd = file.windows(4).position(|w| w == b"stsd").unwrap();
        wrong_count[stsd + 8..stsd + 12].copy_from_slice(&2u32.to_be_bytes());
        assert!(probe(Cursor::new(wrong_count)).is_err());
        let mut fragmented = file.clone();
        fragmented.extend(atom(b"moof", &[]));
        assert!(probe(Cursor::new(fragmented)).is_err());
        assert_eq!(probe(Cursor::new(file)).unwrap().tracks[0].kind, "video");
    }
}
