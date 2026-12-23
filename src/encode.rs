//! Streaming planar YUV420p to AVC in MP4.
use std::io::{self, Error, ErrorKind, Read, Seek, Write};

use rusty_h264_common::types::YuvPlanes;
use rusty_h264_encoder::{Encoder, EncoderConfig};

use crate::mp4::mux::Muxer;
use crate::mp4::{Edit, Rate};

pub(crate) mod concat;
pub mod container;
mod convert;
mod gop;
pub use convert::{ConvertOptions, convert, convert_parallel, render};
pub use gop::{compact, gop};
pub use rusty_h264_encoder::Preset;
mod effects;
mod resample;
mod transform;
mod transition;
use crate::mp4::Sampling;
use transform::Transform;
pub use transition::transition;

enum Resize {
    Nearest(Transform),
    Interpolate(resample::Resampler),
}

struct Pipeline {
    effects: effects::Effects,
    resize: Resize,
}

impl Pipeline {
    fn new(src: (usize, usize), dst: (usize, usize), edit: Option<&Edit>) -> io::Result<Self> {
        let f = edit.map(|e| e.filters).unwrap_or_default();
        let flip = edit.is_some_and(|e| e.flip);
        let effects = effects::Effects::new(
            src,
            f.crop,
            f.rotate,
            f.brightness,
            f.contrast,
            f.saturation,
        )?;
        let dims = effects.dimensions();
        let resize = match f.sampling {
            Sampling::Nearest => Resize::Nearest(Transform::new(dims, dst, flip)),
            method => Resize::Interpolate(resample::Resampler::new(
                dims,
                dst,
                flip,
                method == Sampling::Bicubic,
                f.threads,
            )),
        };
        Ok(Self { effects, resize })
    }
    fn apply<'a>(&'a mut self, frame: &'a [u8]) -> io::Result<&'a [u8]> {
        let frame = self.effects.apply(frame)?;
        match &mut self.resize {
            Resize::Nearest(t) => t.apply(frame),
            Resize::Interpolate(t) => t.apply(frame),
        }
    }
}

/// Encodes a stream of tightly packed Y, U and V planes into an AVC MP4.
/// Dimensions must be even, between 16 and 4096, and at most 8,294,400
/// pixels; the frame rate must be between 1 and 120 inclusive. Empty input
/// and an incomplete final frame are errors.
pub fn encode(
    mut input: impl Read,
    output: impl Write + Seek,
    width: u32,
    height: u32,
    fps: u32,
) -> io::Result<()> {
    let mut session = Session::new(output, width, height, fps)?;
    let mut frame = vec![0; session.frame_len()];
    while read_frame(&mut input, &mut frame)? {
        session.push_frame(&frame, false)?;
    }
    session.finish()?.finish()
}

/// Private marker used to stop decoding once the last selected frame is out.
#[derive(Debug)]
struct Stop;

impl std::fmt::Display for Stop {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("decoding stopped after the last selected frame")
    }
}

impl std::error::Error for Stop {}

/// Decodes one AVC track and re-encodes it as an MP4 at `fps`, frame by frame.
/// Without `edit` the decoded dimensions are kept. With `edit`, only frames in
/// `[start, end)` are encoded, resized to `width` x `height` with the selected sampler and flipped horizontally after the resize if requested; decoding
/// stops after the last selected frame. `gray` neutralizes chroma (U = V =
/// 128). With `audio`, the muxer copies it from `input`.
pub(crate) fn transcode(
    input: &mut (impl Read + Seek),
    output: impl Write + Seek,
    track: u32,
    fps: impl Into<Rate>,
    gray: bool,
    audio: Option<&crate::mp4::Audio>,
    edit: Option<&Edit>,
) -> io::Result<()> {
    let fps = fps.into();
    let mut output = Some(output);
    let mut session: Option<Session<_>> = None;
    let mut transform: Option<Pipeline> = None;
    let mut index = 0u32;
    let decoded = crate::decode::decode_frames(&mut *input, track, |width, height, frame| {
        let current = index;
        index = index.saturating_add(1);
        if let Some(e) = edit {
            if current >= e.end {
                return Err(Error::other(Stop));
            }
            if current < e.start {
                return Ok(());
            }
        }
        if session.is_none() {
            let out = output
                .take()
                .ok_or_else(|| Error::other("transcode output already consumed"))?;
            let dst = edit.map_or((width, height), |e| (e.width as usize, e.height as usize));
            // Session::new validates the output size before Transform allocates for it.
            session = Some(Session::new(out, dst.0 as u32, dst.1 as u32, fps)?);
            transform = Some(Pipeline::new((width, height), dst, edit)?);
        }
        let (Some(active), Some(transform)) = (session.as_mut(), transform.as_mut()) else {
            return Err(Error::other("missing encoder session"));
        };
        active.push_frame(transform.apply(frame)?, gray)?;
        match edit {
            Some(e) if current + 1 >= e.end => Err(Error::other(Stop)),
            _ => Ok(()),
        }
    });
    if let Err(e) = decoded
        && !e.get_ref().is_some_and(|source| source.is::<Stop>())
    {
        return Err(e);
    }
    let muxer = session
        .ok_or_else(|| Error::new(ErrorKind::UnexpectedEof, "no decoded frames"))?
        .finish()?;
    match audio {
        Some(audio) => muxer.finish_audio(input, audio),
        None => muxer.finish(),
    }
}

/// One encoder feeding one muxer; frames are tightly packed YUV420p.
struct Session<W: Write + Seek> {
    encoder: Encoder,
    muxer: Muxer<W>,
    width: usize,
    height: usize,
    neutral: Vec<u8>,
    frames: usize,
}

impl<W: Write + Seek> Session<W> {
    fn new(output: W, width: u32, height: u32, fps: impl Into<Rate>) -> io::Result<Self> {
        Self::configured(output, width, height, fps.into(), ConvertOptions::default())
    }

    fn configured(
        output: W,
        width: u32,
        height: u32,
        fps: Rate,
        options: ConvertOptions,
    ) -> io::Result<Self> {
        validate(width, height, fps)?;
        let (w, h) = (width as usize, height as usize);
        let ceil_fps = fps.num.div_ceil(fps.den);
        let mut config = EncoderConfig::baseline(w, h);
        if let Some(kbps) = options.bitrate {
            if !(1..=200_000).contains(&kbps) || options.qp.is_some() {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    "bitrate requires 1..200000 kbps without qp",
                ));
            }
            config.bitrate = kbps * 1000;
        }
        if let Some(qp) = options.qp {
            if qp > 51 {
                return Err(Error::new(ErrorKind::InvalidInput, "qp must be 0..51"));
            }
            config.qp = qp;
        }
        if let Some(preset) = options.preset {
            config.preset = preset;
        }
        if options.cabac {
            config.profile = rusty_h264_common::Profile::Main;
            config.cabac = true;
        }
        config.gop_size = 2 * ceil_fps;
        config.framerate = fps.num as f32 / fps.den as f32;
        config.level_idc = level(width, height, ceil_fps);
        Ok(Self {
            encoder: Encoder::new(config).map_err(encoder_error)?,
            muxer: Muxer::new(output, width, height, fps)?,
            width: w,
            height: h,
            neutral: vec![128; w * h / 4],
            frames: 0,
        })
    }

    fn frame_len(&self) -> usize {
        self.width * self.height * 3 / 2
    }

    fn push_frame(&mut self, frame: &[u8], gray: bool) -> io::Result<()> {
        if frame.len() != self.frame_len() {
            return Err(Error::new(ErrorKind::InvalidData, "unexpected frame size"));
        }
        let y_len = self.width * self.height;
        let c_len = y_len / 4;
        let (u, v) = if gray {
            (&self.neutral[..], &self.neutral[..])
        } else {
            (&frame[y_len..y_len + c_len], &frame[y_len + c_len..])
        };
        let planes = YuvPlanes::tight(self.width, self.height, &frame[..y_len], u, v)
            .ok_or_else(|| Error::new(ErrorKind::InvalidData, "invalid YUV planes"))?;
        let access_unit = self.encoder.encode_planes(&planes).map_err(encoder_error)?;
        if access_unit.is_empty() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "encoder buffered a frame",
            ));
        }
        self.muxer.push(&access_unit)?;
        self.frames += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<Muxer<W>> {
        if self.frames == 0 {
            return Err(Error::new(ErrorKind::UnexpectedEof, "empty YUV input"));
        }
        if !self.encoder.try_flush().map_err(encoder_error)?.is_empty() {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "encoder returned unexpected buffered frames",
            ));
        }
        Ok(self.muxer)
    }
}

fn validate(width: u32, height: u32, fps: Rate) -> io::Result<()> {
    if !fps.supported() {
        return Err(Error::new(ErrorKind::InvalidInput, "invalid frame rate"));
    }
    validate_dimensions(width, height)
}

pub(crate) fn validate_dimensions(width: u32, height: u32) -> io::Result<()> {
    if !(16..=4096).contains(&width)
        || !(16..=4096).contains(&height)
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || u64::from(width) * u64::from(height) > 8_294_400
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid video dimensions",
        ));
    }

    Ok(())
}

fn read_frame(input: &mut impl Read, frame: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < frame.len() {
        match input.read(&mut frame[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    if filled == 0 {
        return Ok(false);
    }
    if filled != frame.len() {
        return Err(Error::new(ErrorKind::UnexpectedEof, "incomplete YUV frame"));
    }
    Ok(true)
}

fn encoder_error(error: rusty_h264_encoder::EncodeError) -> io::Error {
    Error::other(error)
}

// Annex A frame-size and macroblocks-per-second limits; width and height
// also have a per-axis limit of sqrt(8 * MaxFS) macroblocks.
fn level(width: u32, height: u32, fps: u32) -> u8 {
    let mb_w = width.div_ceil(16);
    let mb_h = height.div_ceil(16);
    let size = mb_w * mb_h;
    let rate = size * fps;
    for (id, max_size, max_rate) in [
        (30, 1620, 40500),
        (31, 3600, 108000),
        (32, 5120, 216000),
        (40, 8192, 245760),
        (42, 8704, 522240),
        (50, 22080, 589824),
        (51, 36864, 983040),
        (52, 36864, 2073600),
        (60, 139264, 4177920),
        (61, 139264, 8355840),
        (62, 139264, 16711680),
    ] {
        if size <= max_size
            && rate <= max_rate
            && mb_w * mb_w <= 8 * max_size
            && mb_h * mb_h <= 8 * max_size
        {
            return id;
        }
    }
    62
}

#[cfg(test)]
mod tests {
    use super::{Session, encode, transcode};
    use crate::mp4::{Edit, Rate};
    use std::io::{self, Cursor, Read};

    fn yuv(w: usize, h: usize, frames: usize, u: u8, v: u8) -> Vec<u8> {
        let mut data = Vec::new();
        for n in 0..frames {
            data.extend(std::iter::repeat_n(60 + n as u8 * 40, w * h));
            data.extend(std::iter::repeat_n(u, w * h / 4));
            data.extend(std::iter::repeat_n(v, w * h / 4));
        }
        data
    }

    fn mp4(w: usize, h: usize, frames: usize, u: u8, v: u8) -> Cursor<Vec<u8>> {
        let mut out = Cursor::new(Vec::new());
        encode(
            &yuv(w, h, frames, u, v)[..],
            &mut out,
            w as u32,
            h as u32,
            10,
        )
        .unwrap();
        out.set_position(0);
        out
    }

    fn decoded(mut input: Cursor<Vec<u8>>) -> Vec<u8> {
        input.set_position(0);
        let mut out = Vec::new();
        crate::decode::decode(input, &mut out, 0).unwrap();
        out
    }

    #[test]
    fn transcode_uses_decoded_dimensions_and_requested_fps() {
        let mut out = Cursor::new(Vec::new());
        transcode(
            &mut mp4(48, 32, 3, 100, 160),
            &mut out,
            0,
            30,
            false,
            None,
            None,
        )
        .unwrap();
        out.set_position(0);
        let info = crate::mp4::probe(out.clone()).unwrap();
        assert_eq!(info.duration_ms, 100);
        assert_eq!(info.tracks[0].width, Some(48));
        assert_eq!(info.tracks[0].height, Some(32));
        assert_eq!(decoded(out).len(), 48 * 32 * 3 / 2 * 3);
    }

    #[test]
    fn transcode_gray_neutralizes_chroma_and_keeps_luma() {
        let (w, h) = (32, 32);
        let mut color = Cursor::new(Vec::new());
        transcode(
            &mut mp4(w, h, 2, 220, 40),
            &mut color,
            0,
            10,
            false,
            None,
            None,
        )
        .unwrap();
        let mut gray = Cursor::new(Vec::new());
        transcode(
            &mut mp4(w, h, 2, 220, 40),
            &mut gray,
            0,
            10,
            true,
            None,
            None,
        )
        .unwrap();
        let (color, gray) = (decoded(color), decoded(gray));
        let frame = w * h * 3 / 2;
        assert_eq!(gray.len(), 2 * frame);
        for f in gray.chunks(frame) {
            assert!(f[w * h..].iter().all(|&c| c.abs_diff(128) <= 2));
        }
        assert!(color[w * h..frame].iter().any(|&c| c.abs_diff(128) > 20));
    }

    #[test]
    fn transcode_rejects_missing_track_and_invalid_fps() {
        let mut out = Cursor::new(Vec::new());
        assert!(
            transcode(
                &mut mp4(16, 16, 1, 128, 128),
                &mut out,
                99,
                10,
                false,
                None,
                None
            )
            .is_err()
        );
        let err = transcode(
            &mut mp4(16, 16, 1, 128, 128),
            &mut out,
            0,
            0,
            false,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    fn edit(start: u32, end: u32, width: u32, height: u32, flip: bool) -> Edit {
        Edit {
            filters: Default::default(),
            start,
            end,
            width,
            height,
            flip,
        }
    }

    fn probe(out: &Cursor<Vec<u8>>) -> crate::mp4::Info {
        crate::mp4::probe(Cursor::new(out.get_ref().clone())).unwrap()
    }

    #[test]
    fn transcode_edit_selects_frames_and_resizes() {
        let mut out = Cursor::new(Vec::new());
        let e = edit(1, 3, 32, 16, false);
        transcode(
            &mut mp4(48, 32, 4, 100, 160),
            &mut out,
            0,
            10,
            false,
            None,
            Some(&e),
        )
        .unwrap();
        let info = probe(&out);
        assert_eq!(info.duration_ms, 200);
        assert_eq!(
            (info.tracks[0].width, info.tracks[0].height),
            (Some(32), Some(16))
        );
        let frames = decoded(out);
        assert_eq!(frames.len(), 32 * 16 * 3 / 2 * 2);
        // Source luma is 60, 100, 140, 180; frames 1 and 2 remain.
        let frame = 32 * 16 * 3 / 2;
        assert!(frames[0].abs_diff(100) <= 4 && frames[frame].abs_diff(140) <= 4);
    }

    #[test]
    fn transcode_edit_flip_mirrors_output() {
        let (w, h) = (32, 16);
        let mut input = Vec::new();
        for _ in 0..h {
            input.extend((0..w).map(|x| if x < w / 2 { 40u8 } else { 200 }));
        }
        input.extend(std::iter::repeat_n(128, w * h / 2));
        let mut src = Cursor::new(Vec::new());
        encode(&input[..], &mut src, w as u32, h as u32, 10).unwrap();
        src.set_position(0);
        let mut out = Cursor::new(Vec::new());
        let e = edit(0, 1, w as u32, h as u32, true);
        transcode(&mut src, &mut out, 0, 10, false, None, Some(&e)).unwrap();
        let luma = decoded(out);
        assert!(luma[2].abs_diff(200) <= 8 && luma[w - 3].abs_diff(40) <= 8);
    }

    #[test]
    fn transcode_edit_stops_decoding_and_reports_empty_selection() {
        let mut out = Cursor::new(Vec::new());
        let e = edit(0, 1, 16, 16, false);
        transcode(
            &mut mp4(16, 16, 3, 128, 128),
            &mut out,
            0,
            10,
            false,
            None,
            Some(&e),
        )
        .unwrap();
        assert_eq!(probe(&out).duration_ms, 100);
        let e = edit(5, 6, 16, 16, false);
        let mut out = Cursor::new(Vec::new());
        let err = transcode(
            &mut mp4(16, 16, 3, 128, 128),
            &mut out,
            0,
            10,
            false,
            None,
            Some(&e),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn transcode_edit_does_not_hide_real_errors() {
        let mut out = Cursor::new(Vec::new());
        let e = edit(0, 1, 15, 16, false);
        let err = transcode(
            &mut mp4(16, 16, 2, 128, 128),
            &mut out,
            0,
            10,
            false,
            None,
            Some(&e),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn transcode_accepts_ntsc_rate() {
        let mut out = Cursor::new(Vec::new());
        let rate = Rate {
            num: 30000,
            den: 1001,
        };
        transcode(
            &mut mp4(16, 16, 2, 128, 128),
            &mut out,
            0,
            rate,
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(probe(&out).tracks.len(), 1);
        let bad = Rate {
            num: 30000,
            den: 1000,
        };
        let mut out = Cursor::new(Vec::new());
        let err = transcode(
            &mut mp4(16, 16, 1, 128, 128),
            &mut out,
            0,
            bad,
            false,
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn session_rejects_wrong_frame_size_and_empty_finish() {
        let mut s = Session::new(Cursor::new(Vec::new()), 16, 16, 1).unwrap();
        assert_eq!(
            s.push_frame(&[128; 383], false).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(s.push_frame(&[128; 384], true).is_ok());
        assert!(
            Session::new(Cursor::new(Vec::new()), 16, 16, 1)
                .unwrap()
                .finish()
                .is_err()
        );
    }

    #[test]
    fn rejects_invalid_parameters_and_incomplete_input() {
        for (w, h, fps) in [
            (15, 16, 1),
            (16, 17, 1),
            (4098, 16, 1),
            (4096, 4096, 1),
            (16, 16, 0),
            (16, 16, 121),
        ] {
            assert_eq!(
                encode(&[][..], Cursor::new(Vec::new()), w, h, fps)
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
        }
        for len in [0, 1, 383, 385] {
            let input = vec![128; len];
            assert!(
                encode(&input[..], Cursor::new(Vec::new()), 16, 16, 1).is_err(),
                "length {len}"
            );
        }
    }

    struct ShortReads<R>(R);
    impl<R: Read> Read for ShortReads<R> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let len = buf.len().min(7);
            self.0.read(&mut buf[..len])
        }
    }

    #[test]
    fn propagates_input_and_output_errors() {
        struct BrokenRead;
        impl Read for BrokenRead {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "read failed",
                ))
            }
        }
        struct BrokenWrite(Cursor<Vec<u8>>);
        impl std::io::Write for BrokenWrite {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "write failed",
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        impl std::io::Seek for BrokenWrite {
            fn seek(&mut self, pos: std::io::SeekFrom) -> io::Result<u64> {
                std::io::Seek::seek(&mut self.0, pos)
            }
        }
        assert_eq!(
            encode(BrokenRead, Cursor::new(Vec::new()), 16, 16, 1)
                .unwrap_err()
                .kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            encode(
                &[128; 384][..],
                BrokenWrite(Cursor::new(Vec::new())),
                16,
                16,
                1
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn encodes_multiple_frames_with_short_reads_and_cropped_dimensions() {
        for (w, h) in [(16, 16), (162, 98), (320, 180)] {
            let input = vec![128; w * h * 3 / 2 * 2];
            let mut output = Cursor::new(Vec::new());
            encode(ShortReads(&input[..]), &mut output, w as u32, h as u32, 30).unwrap();
            output.set_position(0);
            let info = crate::mp4::probe(output).unwrap();
            assert_eq!(info.duration_ms, 66);
            assert_eq!(info.tracks.len(), 1);
            assert_eq!(info.tracks[0].width, Some(w as u32));
            assert_eq!(info.tracks[0].height, Some(h as u32));
        }
    }
}
