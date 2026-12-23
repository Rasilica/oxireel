//! Content-adaptive HEVC at a constant quality, with optional AAC passthrough.
use crate::mp4::{Rate, demux::native::inspect, mux::Muxer};
use gops::Gops;
use nanocodec::FrameRate;
use std::io::{self, Error, ErrorKind, Read, Seek, Write};

mod gops;
mod lean;
mod pattern;
mod ranges;
mod worker;

const MAX_QP: u8 = 51;
const GOP_SECONDS: u32 = 4;

type Size = (usize, usize);

fn gop_period(fps: FrameRate) -> u32 {
    GOP_SECONDS * fps.num.div_ceil(fps.den)
}

fn codec_error(e: impl std::fmt::Display) -> Error {
    Error::other(e.to_string())
}

/// Starts the MP4 at the first frame, because only then are the dimensions known.
struct Output<W: Write + Seek> {
    rate: Rate,
    writer: Option<W>,
    started: Option<(Size, Muxer<W>)>,
}

impl<W: Write + Seek> Output<W> {
    fn muxer(&mut self, size: Size) -> io::Result<&mut Muxer<W>> {
        if let Some(writer) = self.writer.take() {
            let muxer = Muxer::new_hevc(writer, size.0 as u32, size.1 as u32, self.rate)?;
            self.started = Some((size, muxer));
        }
        match &mut self.started {
            Some((expected, muxer)) if *expected == size => Ok(muxer),
            _ => Err(Error::other("unexpected video frame")),
        }
    }
}

/// Re-encode a constant-rate AVC MP4 as HEVC. `qp` is 0..=51 and a lower value keeps more
/// detail. Closed four-second GOPs are encoded in parallel. AAC packets are copied.
/// The output must be an empty stream; errors can leave it partially written.
pub fn compress(mut input: impl Read + Seek, output: impl Write + Seek, qp: u8) -> io::Result<()> {
    if qp > MAX_QP {
        return Err(Error::new(ErrorKind::InvalidInput, "qp must be 0..51"));
    }
    let (track, rate, count, audio) = inspect(&mut input)?;
    let fps = FrameRate {
        num: rate.num,
        den: rate.den,
    };
    let period = gop_period(fps);
    let mut output = Output {
        rate,
        writer: Some(output),
        started: None,
    };
    if let Some(job) = ranges::prepare(&mut input, track, count, period)? {
        job.run(&mut input, fps, qp, |size, packet| {
            output.muxer(size)?.push_hevc(packet)
        })?;
    } else {
        let mut gops = Gops::new(count > period);
        let mut seen = 0;
        crate::decode::decode_owned(&mut input, track, |w, h, data| {
            let muxer = output.muxer((w, h))?;
            if seen >= count {
                return Err(Error::other("unexpected video frame"));
            }
            seen += 1;
            let last = seen == count || seen.is_multiple_of(period);
            gops.push(data, last, (w, h), fps, qp, muxer)
        })?;
        if seen != count {
            return Err(Error::other("missing frames"));
        }
        if let Some((_, muxer)) = &mut output.started {
            gops.finish(muxer)?;
        }
    }
    let (_, muxer) = output.started.ok_or_else(|| Error::other("empty video"))?;
    match audio {
        Some(a) => muxer.finish_audio(&mut input, &a),
        None => muxer.finish(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn gops_last_four_seconds() {
        for (num, den, frames) in [(25, 1, 100), (30000, 1001, 120)] {
            assert_eq!(gop_period(FrameRate { num, den }), frames);
        }
    }

    #[test]
    fn rejects_an_invalid_qp_before_reading_or_writing() {
        let mut output = Cursor::new(Vec::new());
        let err = compress(Cursor::new(Vec::new()), &mut output, 52).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput);
        assert!(output.into_inner().is_empty());
    }
}
