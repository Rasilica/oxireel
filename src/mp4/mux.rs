//! Streaming AVC/HEVC-in-MP4 writer for access units without frame reordering.
use crate::mp4::Rate;
use std::io::{self, Error, ErrorKind, Read, Seek, SeekFrom, Write};

pub(crate) mod audio;
mod hevc;

const MAX_SAMPLES: usize = 1_000_000;
const MAX_SAMPLE: usize = 16 * 1024 * 1024;

fn invalid(message: &'static str) -> Error {
    Error::new(ErrorKind::InvalidData, message)
}
fn u16be(out: &mut Vec<u8>, n: u16) {
    out.extend_from_slice(&n.to_be_bytes());
}
fn u32be(out: &mut Vec<u8>, n: u32) {
    out.extend_from_slice(&n.to_be_bytes());
}
fn u64be(out: &mut Vec<u8>, n: u64) {
    out.extend_from_slice(&n.to_be_bytes());
}
fn atom(name: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    u32be(&mut out, (data.len() + 8) as u32);
    out.extend_from_slice(name);
    out.extend_from_slice(data);
    out
}
fn full(name: &[u8; 4], flags: u32, data: &[u8]) -> Vec<u8> {
    let mut body = flags.to_be_bytes().to_vec();
    body.extend_from_slice(data);
    atom(name, &body)
}
fn matrix(out: &mut Vec<u8>) {
    for n in [0x10000, 0, 0, 0, 0x10000, 0, 0, 0, 0x40000000] {
        u32be(out, n);
    }
}

pub(crate) struct Muxer<W: Write + Seek> {
    output: W,
    width: u16,
    height: u16,
    fps: Rate,
    mdat: u64,
    data_start: u64,
    sizes: Vec<u32>,
    sync: Vec<u32>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    poisoned: bool,
    hevc: Option<hevc::State>,
}

impl<W: Write + Seek> Muxer<W> {
    pub(crate) fn new(
        output: W,
        width: u32,
        height: u32,
        fps: impl Into<Rate>,
    ) -> io::Result<Self> {
        Self::create(output, width, height, fps.into(), false)
    }

    fn create(mut output: W, width: u32, height: u32, fps: Rate, hevc: bool) -> io::Result<Self> {
        if width == 0
            || height == 0
            || width > u16::MAX as u32
            || height > u16::MAX as u32
            || !fps.supported()
        {
            return Err(invalid("invalid video dimensions or frame rate"));
        }
        if output.stream_position()? != 0 {
            return Err(invalid("output must start at offset zero"));
        }
        let brands: &[u8] = if hevc {
            b"isom\0\0\x02\0isomiso2hvc1mp41"
        } else {
            b"isom\0\0\x02\0isomiso2avc1mp41"
        };
        output.write_all(&atom(b"ftyp", brands))?;
        let mdat = output.stream_position()?;
        output.write_all(&1u32.to_be_bytes())?;
        output.write_all(b"mdat")?;
        output.write_all(&0u64.to_be_bytes())?;
        let data_start = output.stream_position()?;
        Ok(Self {
            output,
            width: width as u16,
            height: height as u16,
            fps,
            mdat,
            data_start,
            sizes: Vec::new(),
            sync: Vec::new(),
            sps: None,
            pps: None,
            poisoned: false,
            hevc: if hevc {
                Some(hevc::State::default())
            } else {
                None
            },
        })
    }

    pub(crate) fn push(&mut self, annex_b: &[u8]) -> io::Result<()> {
        if self.hevc.is_some() {
            return Err(invalid("AVC sample in HEVC muxer"));
        }
        if self.poisoned {
            return Err(invalid("muxer output failed"));
        }
        if self.sizes.len() >= MAX_SAMPLES || annex_b.len() > MAX_SAMPLE {
            return Err(invalid("access unit exceeds limit"));
        }
        let nals = split_annex_b(annex_b)?;
        let mut sps = self.sps.clone();
        let mut pps = self.pps.clone();
        let mut sample = Vec::new();
        let mut vcl = false;
        let mut idr = false;

        for nal in nals {
            if nal[0] & 0x80 != 0 {
                return Err(invalid("invalid NAL header"));
            }
            let kind = nal[0] & 31;
            if kind == 7 || kind == 8 {
                if self.sizes.is_empty() && vcl {
                    return Err(invalid("parameter set follows first picture"));
                }
                if nal.len() > u16::MAX as usize || (kind == 7 && nal.len() < 4) {
                    return Err(invalid("invalid parameter set size"));
                }
                let current = if kind == 7 { &mut sps } else { &mut pps };
                if let Some(existing) = current.as_ref() {
                    if existing.as_slice() != nal {
                        return Err(invalid("parameter set changed"));
                    }
                } else {
                    *current = Some(nal.to_vec());
                }
                continue;
            }
            if matches!(kind, 0 | 13 | 24..=31) {
                return Err(invalid("unsupported NAL type"));
            }
            if matches!(kind, 1..=5) {
                if !matches!(kind, 1 | 5) {
                    return Err(invalid("unsupported VCL NAL type"));
                }
                if self.sizes.is_empty() && (sps.is_none() || pps.is_none()) {
                    return Err(invalid("first picture requires SPS and PPS"));
                }
                if vcl {
                    return Err(invalid("expected a single slice per sample"));
                }
                vcl = true;
                idr = kind == 5;
            }
            let size = sample
                .len()
                .checked_add(4 + nal.len())
                .ok_or_else(|| invalid("sample size overflow"))?;
            if size > MAX_SAMPLE {
                return Err(invalid("sample exceeds limit"));
            }
            u32be(&mut sample, nal.len() as u32);
            sample.extend_from_slice(nal);
        }
        if !vcl || (self.sizes.is_empty() && !idr) {
            return Err(invalid(
                "access unit must contain one picture; first must be IDR",
            ));
        }
        self.poisoned = true;
        self.output.write_all(&sample)?;
        self.poisoned = false;
        self.sps = sps;
        self.pps = pps;
        self.sizes.push(sample.len() as u32);
        if idr {
            self.sync.push(self.sizes.len() as u32);
        }
        Ok(())
    }

    pub(crate) fn finish(self) -> io::Result<()> {
        self.finish_with_track(None, 0)
    }

    pub(crate) fn finish_audio(
        self,
        input: &mut (impl Read + Seek),
        audio: &crate::mp4::Audio,
    ) -> io::Result<()> {
        let ticks = self.sizes.len() as u32 * self.fps.den;
        let tolerance = if self.fps.den == 1 { 0 } else { self.fps.den };
        let (duration, end) = audio::timing(audio, ticks, self.fps.num, tolerance)?;
        self.write_audio(input, audio, duration, end)
    }
    pub(crate) fn finish_timed_audio(
        self,
        input: &mut (impl Read + Seek),
        audio: &crate::mp4::Audio,
        audio_ticks: u32,
    ) -> io::Result<()> {
        let duration = audio::validate(audio, audio_ticks, self.fps.num)?;
        self.write_audio(input, audio, duration, audio_ticks)
    }

    fn write_audio(
        mut self,
        input: &mut (impl Read + Seek),
        audio: &crate::mp4::Audio,
        duration: u64,
        audio_ticks: u32,
    ) -> io::Result<()> {
        if self.poisoned || self.sizes.is_empty() {
            return Err(invalid("no complete video samples"));
        }
        let offset = self.output.stream_position()?;
        for &(start, size) in &audio.samples {
            input.seek(SeekFrom::Start(start))?;
            if io::copy(&mut (&mut *input).take(u64::from(size)), &mut self.output)?
                != u64::from(size)
            {
                return Err(Error::new(
                    ErrorKind::UnexpectedEof,
                    "truncated audio sample",
                ));
            }
        }
        let track = audio::track(audio, offset, duration, audio_ticks);
        self.finish_with_track(Some(track), audio_ticks)
    }

    fn finish_with_track(
        mut self,
        audio_track: Option<Vec<u8>>,
        audio_ticks: u32,
    ) -> io::Result<()> {
        if self.poisoned || self.sizes.is_empty() {
            return Err(invalid("no complete video samples"));
        }
        let end = self.output.stream_position()?;
        let size = end
            .checked_sub(self.mdat)
            .ok_or_else(|| invalid("invalid mdat position"))?;
        self.output.seek(SeekFrom::Start(self.mdat + 8))?;
        self.output.write_all(&size.to_be_bytes())?;
        self.output.seek(SeekFrom::Start(end))?;
        let moov = self.moov(audio_track, audio_ticks);
        self.output.write_all(&moov)?;
        self.output.flush()
    }

    fn moov(&self, audio_track: Option<Vec<u8>>, audio_ticks: u32) -> Vec<u8> {
        let count = self.sizes.len() as u32;
        let duration = count * self.fps.den;
        let mut mvhd = vec![0; 8];
        u32be(&mut mvhd, self.fps.num);
        u32be(&mut mvhd, duration.max(audio_ticks));
        u32be(&mut mvhd, 0x10000);
        u16be(&mut mvhd, 0x100);
        mvhd.extend_from_slice(&[0; 10]);
        matrix(&mut mvhd);
        mvhd.extend_from_slice(&[0; 24]);
        u32be(&mut mvhd, if audio_track.is_some() { 3 } else { 2 });
        let mut tkhd = vec![0; 8];
        u32be(&mut tkhd, 1);
        u32be(&mut tkhd, 0);
        u32be(&mut tkhd, duration);
        tkhd.extend_from_slice(&[0; 16]);
        matrix(&mut tkhd);
        u32be(&mut tkhd, u32::from(self.width) << 16);
        u32be(&mut tkhd, u32::from(self.height) << 16);
        let mut mdhd = vec![0; 8];
        u32be(&mut mdhd, self.fps.num);
        u32be(&mut mdhd, duration);
        u16be(&mut mdhd, 0x55c4);
        u16be(&mut mdhd, 0);
        let mut hdlr = vec![0; 4];
        hdlr.extend_from_slice(b"vide");
        hdlr.extend_from_slice(&[0; 12]);
        hdlr.extend_from_slice(b"VideoHandler\0");
        let mut vmhd = Vec::new();
        vmhd.extend_from_slice(&[0; 8]);
        let url = full(b"url ", 1, &[]);
        let mut dref = 1u32.to_be_bytes().to_vec();
        dref.extend(url);
        let dinf = atom(b"dinf", &full(b"dref", 0, &dref));
        let stbl = self.sample_table(count);
        let mut minf = full(b"vmhd", 1, &vmhd);
        minf.extend(dinf);
        minf.extend(atom(b"stbl", &stbl));
        let mut mdia = full(b"mdhd", 0, &mdhd);
        mdia.extend(full(b"hdlr", 0, &hdlr));
        mdia.extend(atom(b"minf", &minf));
        let mut trak = full(b"tkhd", 7, &tkhd);
        trak.extend(atom(b"mdia", &mdia));
        let mut moov = full(b"mvhd", 0, &mvhd);
        moov.extend(atom(b"trak", &trak));
        if let Some(track) = audio_track {
            moov.extend(track);
        }
        atom(b"moov", &moov)
    }

    fn sample_description(&self) -> Vec<u8> {
        if let Some(state) = &self.hevc {
            return self.visual_description(b"hvc1", b"hvcC", &state.config());
        }
        let sps = self.sps.as_ref().unwrap();
        let pps = self.pps.as_ref().unwrap();
        let mut avcc = vec![1, sps[1], sps[2], sps[3], 0xff, 0xe1];
        u16be(&mut avcc, sps.len() as u16);
        avcc.extend_from_slice(sps);
        avcc.push(1);
        u16be(&mut avcc, pps.len() as u16);
        avcc.extend_from_slice(pps);
        self.visual_description(b"avc1", b"avcC", &avcc)
    }

    fn visual_description(&self, name: &[u8; 4], config_name: &[u8; 4], config: &[u8]) -> Vec<u8> {
        let mut avc1 = vec![0; 6];
        u16be(&mut avc1, 1);
        avc1.extend_from_slice(&[0; 16]);
        u16be(&mut avc1, self.width);
        u16be(&mut avc1, self.height);
        u32be(&mut avc1, 0x480000);
        u32be(&mut avc1, 0x480000);
        u32be(&mut avc1, 0);
        u16be(&mut avc1, 1);
        avc1.extend_from_slice(&[0; 32]);
        u16be(&mut avc1, 24);
        u16be(&mut avc1, 0xffff);
        avc1.extend(atom(config_name, config));
        let mut stsd = 1u32.to_be_bytes().to_vec();
        stsd.extend(atom(name, &avc1));
        full(b"stsd", 0, &stsd)
    }

    fn sample_table(&self, count: u32) -> Vec<u8> {
        let mut stbl = self.sample_description();
        let mut stts = Vec::new();
        for n in [1, count, self.fps.den] {
            u32be(&mut stts, n);
        }
        stbl.extend(full(b"stts", 0, &stts));
        let mut stsc = Vec::new();
        for n in [1, 1, count, 1] {
            u32be(&mut stsc, n);
        }
        stbl.extend(full(b"stsc", 0, &stsc));
        let mut stsz = Vec::new();
        u32be(&mut stsz, 0);
        u32be(&mut stsz, count);
        for &size in &self.sizes {
            u32be(&mut stsz, size);
        }
        stbl.extend(full(b"stsz", 0, &stsz));
        let mut co64 = Vec::new();
        u32be(&mut co64, 1);
        u64be(&mut co64, self.data_start);
        stbl.extend(full(b"co64", 0, &co64));
        let mut stss = Vec::new();
        u32be(&mut stss, self.sync.len() as u32);
        for &sample in &self.sync {
            u32be(&mut stss, sample);
        }
        stbl.extend(full(b"stss", 0, &stss));
        stbl
    }
}

fn split_annex_b(data: &[u8]) -> io::Result<Vec<&[u8]>> {
    fn start(data: &[u8], from: usize) -> Option<(usize, usize)> {
        let mut i = from;
        while i + 3 <= data.len() {
            if data[i..].starts_with(&[0, 0, 1]) {
                return Some((i, 3));
            }
            if data[i..].starts_with(&[0, 0, 0, 1]) {
                return Some((i, 4));
            }
            i += 1;
        }
        None
    }
    let (first, prefix) = start(data, 0).ok_or_else(|| invalid("missing Annex B start code"))?;
    if data[..first].iter().any(|&b| b != 0) {
        return Err(invalid("invalid Annex B prefix"));
    }
    let mut result = Vec::new();
    let mut pos = first + prefix;
    loop {
        let next = start(data, pos);
        let mut end = next.map_or(data.len(), |v| v.0);
        while end > pos && data[end - 1] == 0 {
            end -= 1;
        }
        if end == pos {
            return Err(invalid("empty Annex B NAL"));
        }
        result.push(&data[pos..end]);
        match next {
            Some((at, len)) => pos = at + len,
            None => break,
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    const FIRST: &[u8] = &[
        0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0xaa, 0, 0, 1, 0x68, 0xbb, 0, 0, 1, 0x65, 0xcc,
    ];
    const NEXT: &[u8] = &[0, 0, 1, 0x41, 0xdd];

    #[test]
    fn fractional_rate_sets_movie_and_sample_timing() {
        let mut bytes = Cursor::new(Vec::new());
        let mut mux = Muxer::new(
            &mut bytes,
            320,
            240,
            crate::mp4::Rate {
                num: 30000,
                den: 1001,
            },
        )
        .unwrap();
        mux.push(FIRST).unwrap();
        mux.push(NEXT).unwrap();
        mux.finish().unwrap();
        let data = bytes.into_inner();
        for name in [b"mvhd", b"mdhd"] {
            let at = data.windows(4).position(|v| v == name).unwrap();
            assert_eq!(&data[at + 16..at + 24], &[0, 0, 117, 48, 0, 0, 7, 210]);
        }
        let stts = data.windows(4).position(|v| v == b"stts").unwrap();
        assert_eq!(&data[stts + 16..stts + 20], &1001u32.to_be_bytes());
        assert_eq!(
            crate::mp4::probe(Cursor::new(&data)).unwrap().duration_ms,
            66
        );
        let (track, rate, frames, audio) =
            crate::mp4::demux::native::inspect(&mut Cursor::new(&data)).unwrap();
        assert_eq!(
            (track, rate, frames),
            (
                0,
                Rate {
                    num: 30000,
                    den: 1001
                },
                2
            )
        );
        assert!(audio.is_none());
    }

    #[test]
    fn fractional_audio_keeps_its_own_end_within_one_frame() {
        let rate = Rate {
            num: 30000,
            den: 1001,
        };
        for ticks in [1000u32, 1001, 1972, 2002, 2060, 3003, 3004] {
            let mut output = Cursor::new(Vec::new());
            let mut mux = Muxer::new(&mut output, 320, 240, rate).unwrap();
            mux.push(FIRST).unwrap();
            mux.push(NEXT).unwrap();
            let audio = crate::mp4::Audio {
                runs: vec![(1, 20), (1, ticks)],
                scale: rate.num,
                ..audio_fixture()
            };
            let result = mux.finish_audio(&mut Cursor::new(b"0123456789"), &audio);
            if ticks.abs_diff(2002) > 1001 {
                assert!(result.is_err());
                continue;
            }
            result.unwrap();
            let data = output.into_inner();
            let field = |name: &[u8], offset| {
                let at = data.windows(4).rposition(|v| v == name).unwrap() + offset;
                u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
            };
            let end = if ticks.abs_diff(2002) <= 30 {
                2002
            } else {
                ticks
            };
            assert_eq!(field(b"mvhd", 20usize), end.max(2002));
            assert_eq!(field(b"tkhd", 24usize), end);
            assert_eq!(field(b"elst", 12usize), end);
            assert_eq!(field(b"elst", 16usize), 20);
        }
    }

    #[test]
    fn fractional_audio_track_uses_movie_ticks() {
        let mut output = Cursor::new(Vec::new());
        let mut mux = Muxer::new(
            &mut output,
            320,
            240,
            Rate {
                num: 30000,
                den: 1001,
            },
        )
        .unwrap();
        mux.push(FIRST).unwrap();
        mux.push(NEXT).unwrap();
        let audio = crate::mp4::Audio {
            entry: atom(b"mp4a", &[0; 28]),
            asc: vec![],
            samples: vec![(0, 1), (1, 1)],
            runs: vec![(2, 1001)],
            scale: 30000,
            priming: 0,
        };
        mux.finish_audio(&mut Cursor::new(b"ab"), &audio).unwrap();
        let data = output.into_inner();
        let tracks: Vec<_> = data
            .windows(4)
            .enumerate()
            .filter(|(_, v)| *v == b"tkhd")
            .map(|(i, _)| i)
            .collect();
        assert_eq!(tracks.len(), 2);
        for at in tracks {
            assert_eq!(&data[at + 24..at + 28], &2002u32.to_be_bytes());
        }
        let elst = data.windows(4).position(|v| v == b"elst").unwrap();
        assert_eq!(&data[elst + 12..elst + 16], &2002u32.to_be_bytes());
    }

    #[test]
    fn writes_tables_and_round_trips_samples() {
        let mut bytes = Cursor::new(Vec::new());
        let mut mux = Muxer::new(&mut bytes, 320, 240, 25u32).unwrap();
        mux.push(FIRST).unwrap();
        mux.push(NEXT).unwrap();
        mux.finish().unwrap();
        let data = bytes.into_inner();
        assert_eq!(&data[4..8], b"ftyp");
        let mdat = data.windows(4).position(|b| b == b"mdat").unwrap();
        assert_eq!(&data[mdat - 4..mdat], &1u32.to_be_bytes());
        assert_eq!(
            u64::from_be_bytes(data[mdat + 4..mdat + 12].try_into().unwrap()),
            28
        );
        assert_eq!(
            &data[mdat + 12..mdat + 24],
            &[0, 0, 0, 2, 0x65, 0xcc, 0, 0, 0, 2, 0x41, 0xdd]
        );
        for name in [
            b"moov", b"avcC", b"stss", b"stts", b"stsc", b"stsz", b"co64",
        ] {
            assert!(data.windows(4).any(|b| b == name));
        }
        let info = crate::mp4::probe(Cursor::new(&data)).unwrap();
        assert_eq!(info.duration_ms, 80);
        assert_eq!(
            (info.tracks[0].width, info.tracks[0].height),
            (Some(320), Some(240))
        );
        let mut samples = Vec::new();
        crate::mp4::avc_samples(Cursor::new(data), 0, |au, rank| {
            samples.push((au.to_vec(), rank));
            Ok(())
        })
        .unwrap();
        assert_eq!(
            samples[0],
            (
                vec![
                    0, 0, 0, 1, 0x67, 0x42, 0, 0x1e, 0xaa, 0, 0, 0, 1, 0x68, 0xbb, 0, 0, 0, 1,
                    0x65, 0xcc
                ],
                0
            )
        );
        assert_eq!(samples[1], (vec![0, 0, 0, 1, 0x41, 0xdd], 1));
    }

    fn audio_fixture() -> crate::mp4::Audio {
        crate::mp4::Audio {
            entry: atom(b"mp4a", &[0; 28]),
            asc: vec![],
            samples: vec![(6, 3), (1, 2)],
            runs: vec![(1, 50), (1, 50)],
            scale: 1000,
            priming: 20,
        }
    }

    #[test]
    fn copies_audio_packets_and_writes_timing_and_chunk_offsets() {
        let mut output = Cursor::new(Vec::new());
        let mut mux = Muxer::new(&mut output, 320, 240, 25u32).unwrap();
        mux.push(FIRST).unwrap();
        mux.push(NEXT).unwrap();
        let audio = audio_fixture();
        mux.finish_audio(&mut Cursor::new(b"0123456789"), &audio)
            .unwrap();
        let data = output.into_inner();
        let mdat = data.windows(4).position(|v| v == b"mdat").unwrap();
        let audio_start = mdat + 24;
        assert_eq!(&data[audio_start..audio_start + 5], b"67812");
        assert_eq!(
            u64::from_be_bytes(data[mdat + 4..mdat + 12].try_into().unwrap()),
            33
        );
        let co64 = data
            .windows(4)
            .enumerate()
            .filter(|(_, v)| *v == b"co64")
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(co64.len(), 2);
        assert_eq!(
            u64::from_be_bytes(data[co64[1] + 12..co64[1] + 20].try_into().unwrap()),
            audio_start as u64
        );
        let stts = data
            .windows(4)
            .enumerate()
            .filter(|(_, v)| *v == b"stts")
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(&data[stts[1] + 8..stts[1] + 12], &2u32.to_be_bytes());
        assert_eq!(
            &data[stts[1] + 12..stts[1] + 28],
            &[0, 0, 0, 1, 0, 0, 0, 50, 0, 0, 0, 1, 0, 0, 0, 50]
        );
        let stsz = data
            .windows(4)
            .enumerate()
            .filter(|(_, v)| *v == b"stsz")
            .map(|(i, _)| i)
            .collect::<Vec<_>>();
        assert_eq!(
            &data[stsz[1] + 12..stsz[1] + 24],
            &[0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 2]
        );
        let elst = data.windows(4).position(|v| v == b"elst").unwrap();
        assert_eq!(&data[elst + 12..elst + 16], &2u32.to_be_bytes());
        assert_eq!(&data[elst + 16..elst + 20], &20u32.to_be_bytes());
        let info = crate::mp4::probe(Cursor::new(&data)).unwrap();
        assert_eq!(info.duration_ms, 80);
        assert_eq!(info.tracks.len(), 2);
        assert_eq!(info.tracks[1].codec, "mp4a");
    }

    #[test]
    fn rejects_truncated_audio_and_inconsistent_timing() {
        let make_mux = || {
            let mut mux = Muxer::new(Cursor::new(Vec::new()), 320, 240, 25u32).unwrap();
            mux.push(FIRST).unwrap();
            mux.push(NEXT).unwrap();
            mux
        };
        assert!(
            make_mux()
                .finish_audio(&mut Cursor::new(b"short"), &audio_fixture())
                .is_err()
        );
        let mut audio = audio_fixture();
        audio.runs = vec![(1, 100)];
        assert!(
            make_mux()
                .finish_audio(&mut Cursor::new(b"0123456789"), &audio)
                .is_err()
        );
        audio.runs = vec![(2, 51)];
        assert!(
            make_mux()
                .finish_audio(&mut Cursor::new(b"0123456789"), &audio)
                .is_err()
        );
    }

    #[test]
    fn rejects_bad_input_and_parameter_set_changes() {
        assert!(Muxer::new(Cursor::new(Vec::new()), 0, 240, 25u32).is_err());
        assert!(Muxer::new(Cursor::new(Vec::new()), 320, 240, 0u32).is_err());
        let mut mux = Muxer::new(Cursor::new(Vec::new()), 320, 240, 25u32).unwrap();
        assert!(mux.push(NEXT).is_err());
        assert!(mux.push(&[0, 0, 1, 0x65, 1]).is_err());
        mux.push(FIRST).unwrap();
        assert!(
            mux.push(&[0, 0, 1, 0x67, 0x42, 0, 0x1e, 0xab, 0, 0, 1, 0x41, 1])
                .is_err()
        );
        assert!(mux.push(&[0, 0, 1, 0x68, 0xbb]).is_err());
        assert!(mux.push(&[0, 0, 1, 0x80]).is_err());
        mux.push(NEXT).unwrap();
        mux.finish().unwrap();
    }

    #[test]
    fn strips_repeated_sets_and_rejects_oversized_samples() {
        let mut mux = Muxer::new(Cursor::new(Vec::new()), 16, 16, 30u32).unwrap();
        mux.push(FIRST).unwrap();
        mux.push(FIRST).unwrap();
        let mut huge = vec![1; 16 * 1024 * 1024];
        huge[..4].copy_from_slice(&[0, 0, 1, 0x41]);
        assert!(mux.push(&huge).is_err());
        mux.finish().unwrap();
    }

    #[test]
    fn rejects_multiple_pictures_in_a_single_sample() {
        let mut mux = Muxer::new(Cursor::new(Vec::new()), 16, 16, 30u32).unwrap();
        mux.push(FIRST).unwrap();
        assert!(mux.push(&[NEXT, NEXT].concat()).is_err());
        mux.push(NEXT).unwrap();
        mux.finish().unwrap();
    }

    #[test]
    fn rejects_more_than_one_million_frames() {
        let mut mux = Muxer::new(Cursor::new(Vec::new()), 16, 16, 30u32).unwrap();
        mux.push(FIRST).unwrap();
        mux.sizes.resize(MAX_SAMPLES, 6);
        assert!(mux.push(NEXT).is_err());
    }
}
