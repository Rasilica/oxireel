//! Video-clocked stereo editing with native AAC decoding and native AAC encoding.
pub(crate) mod aac;
mod crossfade;
pub(crate) use crossfade::crossfade;
pub(crate) mod codec;
pub(crate) mod import;
mod pcm;
mod resample;

use crate::mp4::{Rate, demux::native::inspect};
use std::{
    fs::File,
    io::{self, BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub struct Effects {
    pub volume: u32,
    pub fade_in_ms: u32,
    pub fade_out_ms: u32,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

// Round absolute boundaries so fractional frame rates don't accumulate drift.
pub(crate) fn boundary(frames: u64, rate: Rate) -> u64 {
    (frames * 48000 * u64::from(rate.den) + u64::from(rate.num) / 2) / u64::from(rate.num)
}

/// Decode the first AAC-LC stream in MP4 or M4A to interleaved 48 kHz stereo s16le.
pub fn decode(mut input: impl io::Read + io::Seek, output: impl Write) -> io::Result<()> {
    decode_track(&mut input, output, 0)
}

/// Decode one zero-based audio stream, excluding non-audio tracks.
pub fn decode_track(
    mut input: impl io::Read + io::Seek,
    output: impl Write,
    index: u32,
) -> io::Result<()> {
    let (audio, (delay, _)) = crate::mp4::demux::native::audio_track(&mut input, index)?;
    if delay != 0 {
        return Err(invalid("delayed audio track, run ff convert first"));
    }
    aac::decode(&mut input, &audio, output)
}

const FIT_KBPS: u32 = 192;

/// Re-encode a track as 48 kHz stereo lasting exactly `frames`, after `lead` frames of silence.
/// The returned track indexes the returned packets.
pub(crate) fn fit(
    input: &mut (impl io::Read + io::Seek),
    audio: &crate::mp4::Audio,
    lead: u64,
    frames: u64,
) -> io::Result<(crate::mp4::Audio, Vec<u8>)> {
    spool(|w| aac::decode(input, audio, w), lead, frames, FIT_KBPS)
}

/// `fit` for any decoder that writes 48 kHz stereo s16le.
// shortcut: packets stay in memory at about 86 MB per hour, spool to a file for longer inputs.
fn spool(
    decode: impl FnOnce(BufWriter<io::PipeWriter>) -> io::Result<()>,
    lead: u64,
    frames: u64,
    kbps: u32,
) -> io::Result<(crate::mp4::Audio, Vec<u8>)> {
    use io::Read;
    const FRAME_BYTES: u64 = 4;
    let (mut reader, writer) = io::pipe()?;
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
            let mut packets = Vec::new();
            let mut pcm = io::repeat(0)
                .take(lead * FRAME_BYTES)
                .chain(BufReader::new(&mut reader))
                .chain(io::repeat(0))
                .take(frames * FRAME_BYTES);
            let audio = codec::encode_pcm(&mut pcm, &mut packets, kbps)?;
            drop(pcm);
            io::copy(&mut reader, &mut io::sink())?;
            Ok((audio, packets))
        })?;
        // The decoder flushes, then drops the writer, which ends the worker's input.
        let decoded = decode(BufWriter::new(writer));
        let encoded = worker
            .join()
            .map_err(|_| io::Error::other("audio worker panicked"))?;
        match decoded {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe || encoded.is_ok() => Err(e),
            _ => encoded,
        }
    })
}

// Dropping the reader before joining the producer unblocks writes on early failure.
fn pipe<T>(
    produce: impl FnOnce(io::PipeWriter) -> io::Result<()> + Send,
    consume: impl FnOnce(io::PipeReader) -> io::Result<T>,
) -> io::Result<T> {
    let (reader, writer) = io::pipe()?;
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new().spawn_scoped(scope, move || produce(writer))?;
        let result = consume(reader);
        let produced = worker
            .join()
            .map_err(|_| io::Error::other("audio worker panicked"))?;
        match produced {
            Err(e) if e.kind() != io::ErrorKind::BrokenPipe || result.is_ok() => Err(e),
            _ => result,
        }
    })
}
fn soundtrack(inputs: &[PathBuf], mut output: impl Write, fx: Effects) -> io::Result<()> {
    let mut fps = None;
    let mut frames = 0;
    for input in inputs {
        let mut reader = BufReader::new(File::open(input)?);
        let (_, rate, count, audio) = inspect(&mut reader)?;
        if fps.is_some_and(|r| r != rate) {
            return Err(invalid("frame rates differ"));
        }
        fps = Some(rate);
        let start = boundary(frames, rate);
        frames += u64::from(count);
        let len = boundary(frames, rate) - start;
        let fade_in = u64::from(fx.fade_in_ms) * 48;
        let fade_out = u64::from(fx.fade_out_ms) * 48;
        if fade_in + fade_out > len {
            return Err(invalid("fades exceed video duration"));
        }
        if let Some(audio) = audio {
            pipe(
                |w| aac::decode(&mut reader, &audio, &mut BufWriter::new(w)),
                |mut r| {
                    pcm::render(&mut r, &mut output, len, fx.volume, fade_in, fade_out)?;
                    io::copy(&mut r, &mut io::sink())?;
                    Ok(())
                },
            )?;
        } else if inputs.len() == 1 {
            return Err(invalid("audio-edit requires AAC audio"));
        } else {
            pcm::render(io::empty(), &mut output, len, 100, 0, 0)?;
        }
    }
    output.flush()
}

/// Copy one video's picture while editing audio, or join compatible clips.
pub fn process(inputs: &[PathBuf], output: &Path, effects: Option<Effects>) -> io::Result<()> {
    process_at(inputs, output, effects, 192)
}

/// Process compatible clips at a target AAC bitrate of 64 to 256 kbps.
pub fn process_at(
    inputs: &[PathBuf],
    output: &Path,
    effects: Option<Effects>,
    kbps: u32,
) -> io::Result<()> {
    if !(64..=256).contains(&kbps) {
        return Err(invalid("expected 64..256 kbps"));
    }
    let fx = match (inputs.len(), effects) {
        (1, Some(fx)) if fx.volume <= 400 => fx,
        (2..=64, None) => Effects {
            volume: 100,
            fade_in_ms: 0,
            fade_out_ms: 0,
        },
        _ => return Err(invalid("invalid audio options or input count")),
    };
    let paths = inputs
        .iter()
        .map(|p| p.canonicalize())
        .collect::<io::Result<Vec<_>>>()?;
    crate::video::publish(output, |partial| {
        let mux = |video: &Path| {
            pipe(
                |w| soundtrack(&paths, w, fx),
                |r| codec::mux(video, r, partial, kbps),
            )
        };
        if paths.len() == 1 {
            return mux(&paths[0]);
        }
        let video = partial.with_file_name("joined.mp4");
        let mut files = paths
            .iter()
            .map(|p| File::open(p).map(BufReader::new))
            .collect::<io::Result<Vec<_>>>()?;
        let mut writer = BufWriter::new(File::create_new(&video)?);
        crate::mp4::concat_native(&mut files, &mut writer, true)?;
        writer.flush()?;
        drop(writer);
        mux(&video)
    })
}

#[test]
fn pipe_closes_on_both_errors() {
    let result = pipe(
        |mut w| w.write_all(&[0; 200000]),
        |_| Err::<(), _>(io::Error::other("consumer")),
    );
    assert_eq!(result.unwrap_err().to_string(), "consumer");
    let result = pipe(
        |_| Err(io::Error::other("producer")),
        |mut r| io::copy(&mut r, &mut io::sink()),
    );
    assert_eq!(result.unwrap_err().to_string(), "producer");
}

#[test]
fn ntsc_boundaries_do_not_drift() {
    let rate = Rate {
        num: 30000,
        den: 1001,
    };
    assert_eq!(boundary(1, rate), 1602);
    assert_eq!(boundary(5, rate), 8008);
}
