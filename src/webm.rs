//! Native AV1/Opus WebM export.

use crate::mp4::Rate;
use rav1e::prelude::*;
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
};

fn err(message: impl std::fmt::Display) -> io::Error {
    io::Error::other(message.to_string())
}

fn size(n: usize) -> io::Result<Vec<u8>> {
    let n = n as u64;
    for width in 1..=8 {
        if n < (1u64 << (7 * width)) - 1 {
            let value = n | (1u64 << (7 * width));
            return Ok(value.to_be_bytes()[8 - width..].to_vec());
        }
    }
    Err(err("EBML element too large"))
}

fn element(out: &mut impl Write, id: &[u8], payload: &[u8]) -> io::Result<()> {
    out.write_all(id)?;
    out.write_all(&size(payload.len())?)?;
    out.write_all(payload)
}
fn uint(out: &mut impl Write, id: &[u8], value: u64) -> io::Result<()> {
    let b = value.to_be_bytes();
    let start = b.iter().position(|&x| x != 0).unwrap_or(7);
    element(out, id, &b[start..])
}
fn nested(
    id: &[u8],
    f: impl FnOnce(&mut Vec<u8>) -> io::Result<()>,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut data = Vec::new();
    f(&mut data)?;
    element(out, id, &data)
}
fn frame_ms(frame: u64, rate: Rate) -> u64 {
    ((u128::from(frame) * 1000 * u128::from(rate.den)) / u128::from(rate.num)) as u64
}
fn block(out: &mut impl Write, track: u8, relative: i16, key: bool, data: &[u8]) -> io::Result<()> {
    out.write_all(&[0xa3])?;
    out.write_all(&size(data.len() + 4)?)?;
    out.write_all(&[0x80 | track])?;
    out.write_all(&relative.to_be_bytes())?;
    out.write_all(&[if key { 0x80 } else { 0 }])?;
    out.write_all(data)
}

fn header(
    out: &mut impl Write,
    width: usize,
    height: usize,
    av1: &[u8],
    audio: Option<u16>,
    duration: f64,
) -> io::Result<()> {
    nested(
        &[0x1a, 0x45, 0xdf, 0xa3],
        |b| {
            uint(b, &[0x42, 0x86], 1)?;
            uint(b, &[0x42, 0xf7], 1)?;
            uint(b, &[0x42, 0xf2], 4)?;
            uint(b, &[0x42, 0xf3], 8)?;
            element(b, &[0x42, 0x82], b"webm")?;
            uint(b, &[0x42, 0x87], 4)?;
            uint(b, &[0x42, 0x85], 2)
        },
        out,
    )?;
    out.write_all(&[
        0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
    ])?;
    nested(
        &[0x15, 0x49, 0xa9, 0x66],
        |b| {
            uint(b, &[0x2a, 0xd7, 0xb1], 1_000_000)?;
            element(b, &[0x44, 0x89], &duration.to_be_bytes())?;
            element(b, &[0x4d, 0x80], b"ff")?;
            element(b, &[0x57, 0x41], b"ff")
        },
        out,
    )?;
    nested(
        &[0x16, 0x54, 0xae, 0x6b],
        |tracks| {
            nested(
                &[0xae],
                |b| {
                    uint(b, &[0xd7], 1)?;
                    uint(b, &[0x73, 0xc5], 1)?;
                    uint(b, &[0x83], 1)?;
                    element(b, &[0x86], b"V_AV1")?;
                    element(b, &[0x63, 0xa2], av1)?;
                    nested(
                        &[0xe0],
                        |v| {
                            uint(v, &[0xb0], width as u64)?;
                            uint(v, &[0xba], height as u64)
                        },
                        b,
                    )
                },
                tracks,
            )?;
            if let Some(delay) = audio {
                nested(
                    &[0xae],
                    |b| {
                        uint(b, &[0xd7], 2)?;
                        uint(b, &[0x73, 0xc5], 2)?;
                        uint(b, &[0x83], 2)?;
                        element(b, &[0x86], b"A_OPUS")?;
                        let mut head = b"OpusHead\x01\x02".to_vec();
                        head.extend_from_slice(&delay.to_le_bytes());
                        head.extend_from_slice(&48000u32.to_le_bytes());
                        head.extend_from_slice(&[0, 0, 0]);
                        element(b, &[0x63, 0xa2], &head)?;
                        uint(b, &[0x56, 0xaa], u64::from(delay) * 1_000_000_000 / 48000)?;
                        uint(b, &[0x56, 0xbb], 80_000_000)?;
                        nested(
                            &[0xe1],
                            |a| {
                                element(a, &[0xb5], &48000f64.to_be_bytes())?;
                                uint(a, &[0x9f], 2)
                            },
                            b,
                        )
                    },
                    tracks,
                )?;
            }
            Ok(())
        },
        out,
    )
}

fn cluster(
    out: &mut impl Write,
    time: u64,
    track: u8,
    key: bool,
    data: &[u8],
    discard_ns: u64,
) -> io::Result<()> {
    // A cluster per packet keeps timecodes bounded and avoids buffering packet lists.
    let mut prefix = Vec::new();
    uint(&mut prefix, &[0xe7], time)?;
    if discard_ns == 0 {
        block(&mut prefix, track, 0, key, data)?;
    } else {
        nested(
            &[0xa0],
            |g| {
                let mut b = vec![0x80 | track, 0, 0, 0];
                b.extend_from_slice(data);
                element(g, &[0xa1], &b)?;
                element(g, &[0x75, 0xa2], &(discard_ns as i64).to_be_bytes())
            },
            &mut prefix,
        )?;
    }
    element(out, &[0x1f, 0x43, 0xb6, 0x75], &prefix)
}

struct Audio {
    input: BufReader<File>,
    encoder: opus::Encoder,
    samples: u64,
    written: u64,
    delay: u16,
}
impl Audio {
    fn new(file: File) -> io::Result<Self> {
        let bytes = file.metadata()?.len();
        if bytes % 4 != 0 {
            return Err(err("unaligned PCM"));
        }
        let mut encoder =
            opus::Encoder::new(48000, opus::Channels::Stereo, opus::Application::Audio)
                .map_err(err)?;
        let delay = u16::try_from(encoder.get_lookahead().map_err(err)?).map_err(err)?;
        Ok(Self {
            input: BufReader::new(file),
            encoder,
            samples: bytes / 4,
            written: 0,
            delay,
        })
    }
    fn done(&self) -> bool {
        self.written >= self.samples + u64::from(self.delay)
    }
    fn time(&self) -> u64 {
        self.written / 48
    }
    fn write(&mut self, out: &mut impl Write) -> io::Result<()> {
        let remaining = self.samples.saturating_sub(self.written).min(960) as usize;
        let mut bytes = [0u8; 3840];
        self.input.read_exact(&mut bytes[..remaining * 4])?;
        let mut pcm = [0i16; 1920];
        for (sample, pair) in pcm.iter_mut().zip(bytes.as_chunks::<2>().0.iter()) {
            *sample = i16::from_le_bytes([pair[0], pair[1]]);
        }
        let mut packet = [0u8; 4000];
        let len = self.encoder.encode(&pcm, &mut packet).map_err(err)?;
        let end = self.written + 960;
        let padding = end.saturating_sub(self.samples + u64::from(self.delay));
        cluster(
            out,
            self.time(),
            2,
            true,
            &packet[..len],
            padding * 1_000_000_000 / 48000,
        )?;
        self.written = end;
        Ok(())
    }
}

struct Session {
    encoder: Context<u8>,
    out: BufWriter<File>,
    audio: Option<Audio>,
    rate: Rate,
}
impl Session {
    fn new(
        file: File,
        width: usize,
        height: usize,
        rate: Rate,
        audio: Option<Audio>,
        expected: u32,
        threads: usize,
    ) -> io::Result<Self> {
        let mut config = EncoderConfig::with_speed_preset(10);
        config.width = width;
        config.height = height;
        config.time_base = Rational {
            num: u64::from(rate.den),
            den: u64::from(rate.num),
        };
        config.low_latency = true;
        if threads > 1 {
            config.tiles = threads.min((width / 256).max(1) * (height / 256).max(1));
        }
        let encoder = Config::new()
            .with_encoder_config(config)
            .with_threads(threads)
            .new_context()
            .map_err(err)?;
        let mut out = BufWriter::new(file);
        header(
            &mut out,
            width,
            height,
            &encoder.container_sequence_header(),
            audio.as_ref().map(|a| a.delay),
            f64::from(expected) * 1000.0 * f64::from(rate.den) / f64::from(rate.num),
        )?;
        Ok(Self {
            encoder,
            out,
            audio,
            rate,
        })
    }
    fn frame(&mut self, width: usize, height: usize, data: &[u8]) -> io::Result<()> {
        let y = width * height;
        let c = y / 4;
        let mut frame = self.encoder.new_frame();
        frame.planes[0].copy_from_raw_u8(&data[..y], width, 1);
        frame.planes[1].copy_from_raw_u8(&data[y..y + c], width / 2, 1);
        frame.planes[2].copy_from_raw_u8(&data[y + c..], width / 2, 1);
        self.encoder.send_frame(frame).map_err(err)?;
        self.drain(false)
    }
    fn drain(&mut self, flushing: bool) -> io::Result<()> {
        loop {
            match self.encoder.receive_packet() {
                Ok(packet) => {
                    let time = frame_ms(packet.input_frameno, self.rate);
                    if let Some(a) = &mut self.audio {
                        while !a.done() && a.time() <= time {
                            a.write(&mut self.out)?;
                        }
                    }
                    cluster(
                        &mut self.out,
                        time,
                        1,
                        packet.frame_type == FrameType::KEY,
                        &packet.data,
                        0,
                    )?;
                }
                Err(EncoderStatus::Encoded) => continue,
                Err(EncoderStatus::NeedMoreData) if !flushing => return Ok(()),
                Err(EncoderStatus::LimitReached) if flushing => break,
                Err(e) => return Err(err(e)),
            }
        }
        if let Some(a) = &mut self.audio {
            while !a.done() {
                a.write(&mut self.out)?;
            }
        }
        self.out.flush()
    }
}

/// Export the first AVC video and optional AAC audio track as AV1/Opus WebM.
pub fn export(input: &Path, output: &Path) -> io::Result<()> {
    export_threads(input, output, 1)
}
/// Encode AV1 with a bounded worker pool and resolution-aware tiles.
pub fn export_threads(input: &Path, output: &Path, threads: usize) -> io::Result<()> {
    if !(1..=8).contains(&threads) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected 1..8 AV1 threads",
        ));
    }
    let input = input.canonicalize()?;
    crate::video::publish(output, |partial| {
        let mut source = BufReader::new(File::open(&input)?);
        if crate::mp4::demux::timeline::read(&mut source, None, true)?.rotation != 0 {
            return Err(err("normalize rotation with convert before WebM export"));
        }
        let (track, rate, expected, audio) = crate::mp4::demux::native::inspect(&mut source)?;
        let audio = if audio.is_some() {
            let path = partial.with_file_name("audio.pcm");
            let mut pcm = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(path)?;
            crate::audio::decode(File::open(&input)?, &mut pcm)?;
            pcm.seek(SeekFrom::Start(0))?;
            Some(Audio::new(pcm)?)
        } else {
            None
        };
        let mut output = Some(File::create(partial)?);
        let mut audio = audio;
        let mut session: Option<Session> = None;
        let mut count = 0u32;
        crate::decode::decode_frames(&mut source, track, |width, height, data| {
            if session.is_none() {
                session = Some(Session::new(
                    output.take().ok_or_else(|| err("missing output"))?,
                    width,
                    height,
                    rate,
                    audio.take(),
                    expected,
                    threads,
                )?);
            }
            session
                .as_mut()
                .ok_or_else(|| err("missing encoder"))?
                .frame(width, height, data)?;
            count = count
                .checked_add(1)
                .ok_or_else(|| err("frame count overflow"))?;
            Ok(())
        })?;
        if count != expected {
            return Err(err("decoded frame count mismatch"));
        }
        let mut session = session.ok_or_else(|| err("no video frames"))?;
        session.encoder.send_frame(None).map_err(err)?;
        session.drain(true)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebml_sizes_reserve_unknown_values() {
        assert_eq!(size(0).unwrap(), vec![0x80]);
        assert_eq!(size(126).unwrap(), vec![0xfe]);
        assert_eq!(size(127).unwrap(), vec![0x40, 0x7f]);
        assert_eq!(size(16383).unwrap(), vec![0x20, 0x3f, 0xff]);
    }

    #[test]
    fn fractional_frame_timestamps_do_not_drift() {
        let rate = crate::mp4::Rate {
            num: 30000,
            den: 1001,
        };
        assert_eq!(frame_ms(30000, rate), 1_001_000);
        assert_eq!(frame_ms(1, rate), 33);
    }

    #[test]
    fn blocks_use_signed_relative_time_and_keyframe_flag() {
        let mut out = Vec::new();
        block(&mut out, 1, 42, true, &[1, 2]).unwrap();
        assert_eq!(out, [0xa3, 0x86, 0x81, 0, 42, 0x80, 1, 2]);
    }

    #[test]
    fn final_audio_packet_contains_discard_padding() {
        let mut out = Vec::new();
        cluster(&mut out, 20, 2, true, &[0x42], 1_000_000).unwrap();
        assert!(out.windows(2).any(|bytes| bytes == [0x75, 0xa2]));
        assert!(out.ends_with(&1_000_000i64.to_be_bytes()));
    }

    #[test]
    fn video_track_contains_av1_configuration() {
        let mut out = Vec::new();
        header(&mut out, 64, 48, &[0x81, 0x1f, 0x0c, 0], None, 1000.0).unwrap();
        assert!(
            out.windows(7)
                .any(|b| b == [0x63, 0xa2, 0x84, 0x81, 0x1f, 0x0c, 0])
        );
    }
}
