//! Native CFR exports with optional AAC passthrough.
use crate::mp4::{Rate, mux::Muxer};
use nanocodec::{
    Codec, Encoder, EncoderConfig, FrameRate, RawFrame, StreamSignal, h264::H264Backend,
};
use std::io::{self, Error, Read, Seek, Write};

mod motion;
mod ranges;
mod score;

/// Maximum video bitrate accepted by the HEVC exporter, in decimal kbps.
pub const MAX_HEVC_KBPS: u32 = 200_000;

#[derive(Clone, Copy)]
pub enum Mode {
    Hevc(u8),
    /// Single-pass average video bitrate in 1..=MAX_HEVC_KBPS, excluding AAC and MP4 overhead.
    HevcBitrate(u32),
    HevcMotion(u8),
    HevcBalanced(u8),
    HevcAdaptive(u8),
    HevcEfficient(u8),
    HevcDense(u8),
    /// Overlap at most six closed GOPs with the same settings as HevcDense.
    HevcDenseParallel(u8),
    /// Archive-quality HEVC with bounded parallel GOP encoding.
    HevcArchive(u8),
    /// Content-adaptive HEVC compression with bounded parallel GOP encoding.
    HevcLean(u8),
    Crf(u8),
    Compact(u8),
    Motion(u8),
    Fast(u8),
    Quality(u8),
}

fn parallel_hevc(mode: Mode) -> bool {
    matches!(
        mode,
        Mode::HevcDenseParallel(_) | Mode::HevcArchive(_) | Mode::HevcLean(_)
    )
}

fn gop_period(mode: Mode, fps: FrameRate) -> u32 {
    let seconds = if matches!(
        mode,
        Mode::Compact(_)
            | Mode::HevcBitrate(_)
            | Mode::HevcBalanced(_)
            | Mode::HevcAdaptive(_)
            | Mode::HevcEfficient(_)
            | Mode::HevcDense(_)
            | Mode::HevcDenseParallel(_)
            | Mode::HevcArchive(_)
            | Mode::HevcLean(_)
            | Mode::Quality(_)
    ) {
        4
    } else {
        1
    };
    seconds * fps.num.div_ceil(fps.den)
}

// Per-GOP perceptual rate factor. Sample adjacent luma differences and
// inter-frame residuals. One doubling of activity adds two QP steps.
fn factor(base: u8, y: &[u8], prev: Option<&[u8]>) -> u8 {
    let mut sum = 0u64;
    let mut n = 0;
    for i in (1..y.len()).step_by(17) {
        sum += u64::from(y[i].abs_diff(y[i - 1]));
        if let Some(p) = prev {
            sum += u64::from(y[i].abs_diff(p[i]));
        }
        n += 1;
    }
    let offset = (2. * ((4. + sum as f64 / n.max(1) as f64) / 12.).log2()).round() as i32;
    (i32::from(base) + offset.clamp(-3, 6)).clamp(0, 51) as u8
}

#[derive(Default)]
struct Adaptive {
    encoder: Option<Encoder<H264Backend>>,
    previous: Vec<u8>,
    params: nanocodec::ParamOverrides,
}

impl Adaptive {
    fn prepare(
        &mut self,
        base: u8,
        size: (usize, usize),
        fps: FrameRate,
        period: u32,
        index: u32,
        data: &[u8],
    ) -> Option<EncoderConfig> {
        let (width, height) = size;
        let y = &data[..width * height];
        let second = fps.num.div_ceil(fps.den);
        // Extend the GOP only across quiet boundaries. Allow one luma
        // level of mean absolute difference for minor decoder noise.
        let restart = index.is_multiple_of(period)
            || (index.is_multiple_of(second)
                && y.iter()
                    .zip(&self.previous)
                    .step_by(17)
                    .map(|(a, b)| usize::from(a.abs_diff(*b)))
                    .sum::<usize>()
                    > y.len().div_ceil(17));
        let config = restart.then(|| {
            let previous = (!self.previous.is_empty()).then_some(self.previous.as_slice());
            EncoderConfig {
                codec: Codec::H264,
                width,
                height,
                frame_rate: fps,
                quantizer: factor(base, y, previous).into(),
                intra_period: period,
                block_log2: 4,
                temporal_layers: 1,
                key_qp_offset: None,
                signal: StreamSignal {
                    timing: nanocodec::encoder::TimingSignal::Constant,
                    ..Default::default()
                },
                params: self.params.clone(),
            }
        });
        if (index + 1).is_multiple_of(second) {
            self.previous.clear();
            self.previous.extend_from_slice(y);
        }
        config
    }

    fn encode(&mut self, config: Option<EncoderConfig>, raw: &RawFrame<'_>) -> io::Result<Vec<u8>> {
        if let Some(config) = config {
            self.encoder = Some(Encoder::new(config).map_err(codec_error)?);
        }
        let packet = self
            .encoder
            .as_mut()
            .ok_or_else(|| Error::other("missing AVC encoder"))?
            .encode_raw(raw)
            .map_err(codec_error)?;
        Ok(packet.data)
    }
}
fn codec_error(e: impl std::fmt::Display) -> Error {
    Error::other(e.to_string())
}

pub fn export(input: impl Read + Seek, output: impl Write + Seek, mode: Mode) -> io::Result<()> {
    if matches!(mode, Mode::Motion(_) | Mode::HevcMotion(_)) {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(3));
        return export_inner(input, output, mode, threads);
    }
    export_inner(input, output, mode, 1)
}

/// Encode independent motion candidates with one to three threads.
/// A single thread runs inline and requires no worker pool.
pub fn export_motion(
    input: impl Read + Seek,
    output: impl Write + Seek,
    quality: u8,
    threads: usize,
) -> io::Result<()> {
    export_inner(input, output, Mode::Motion(quality), threads)
}

/// Compare HEVC candidates in 30-frame groups with one to three threads.
pub fn export_hevc_motion(
    input: impl Read + Seek,
    output: impl Write + Seek,
    qp: u8,
    threads: usize,
) -> io::Result<()> {
    export_inner(input, output, Mode::HevcMotion(qp), threads)
}

fn check_threads(threads: usize) -> io::Result<()> {
    if !(1..=3).contains(&threads) {
        return Err(Error::new(
            io::ErrorKind::InvalidInput,
            "expected 1..3 motion threads",
        ));
    }
    Ok(())
}

fn export_inner(
    mut input: impl Read + Seek,
    output: impl Write + Seek,
    mode: Mode,
    threads: usize,
) -> io::Result<()> {
    check_threads(threads)?;
    if let Mode::HevcBitrate(kbps) = mode
        && !(1..=MAX_HEVC_KBPS).contains(&kbps)
    {
        return Err(Error::new(
            io::ErrorKind::InvalidInput,
            "expected bitrate 1..200000 kbps",
        ));
    }
    if matches!(
        mode,
        Mode::Hevc(52..)
            | Mode::HevcMotion(52..)
            | Mode::HevcBalanced(52..)
            | Mode::HevcAdaptive(52..)
            | Mode::HevcEfficient(52..)
            | Mode::HevcDense(52..)
            | Mode::HevcDenseParallel(52..)
            | Mode::HevcArchive(52..)
            | Mode::HevcLean(52..)
            | Mode::Crf(52..)
            | Mode::Compact(52..)
            | Mode::Motion(52..)
            | Mode::Fast(52..)
            | Mode::Quality(52..)
    ) {
        return Err(Error::new(
            io::ErrorKind::InvalidInput,
            "expected quality 0..51",
        ));
    }
    let (track, rate, count, audio) = crate::mp4::demux::native::inspect(&mut input)?;
    let fps = FrameRate {
        num: rate.num,
        den: rate.den,
    };
    let mut writer = Some(output);
    let mut state = None;
    if parallel_hevc(mode)
        && let Some(job) = ranges::prepare(&mut input, track, count, gop_period(mode, fps))?
    {
        job.run(&mut input, fps, mode, |size, packet| {
            if let Some(out) = writer.take() {
                state = Some((size, mux(out, size.0 as u32, size.1 as u32, rate, mode)?));
            }
            let (expected, muxer) = state.as_mut().unwrap();
            if size != *expected {
                return Err(Error::other("unexpected video frame"));
            }
            muxer.push_hevc(packet)
        })?;
        let (_, muxer) = state.ok_or_else(|| Error::other("empty video"))?;
        return match audio {
            Some(a) => muxer.finish_audio(&mut input, &a),
            None => muxer.finish(),
        };
    }
    let mut hevc = None;
    let mut avc = Adaptive::default();
    let mut search = None;
    let mut adaptive = match mode {
        Mode::HevcEfficient(_) => motion::Adaptive::efficient(),
        Mode::HevcArchive(_) if count > gop_period(mode, fps) => {
            motion::Adaptive::archive_parallel()
        }
        Mode::HevcArchive(_) => motion::Adaptive::archive(),
        Mode::HevcLean(_) => motion::Adaptive::lean(count > gop_period(mode, fps)),
        Mode::HevcDenseParallel(_) if count > gop_period(mode, fps) => {
            motion::Adaptive::dense_parallel()
        }
        Mode::HevcDense(_) | Mode::HevcDenseParallel(_) => motion::Adaptive::dense(),
        _ => motion::Adaptive::default(),
    };
    if matches!(mode, Mode::Fast(_)) {
        avc.params = nanocodec::preset_params(Codec::H264, 1, "veryfast").map_err(codec_error)?;
    }
    let mut seen = 0;
    let mut bytes = Vec::new();
    crate::decode::decode_owned(&mut input, track, |w, h, data| {
        if state.is_none() {
            let out = writer
                .take()
                .ok_or_else(|| Error::other("missing output"))?;
            state = Some(((w, h), mux(out, w as u32, h as u32, rate, mode)?));
        }
        let (size, muxer) = state.as_mut().unwrap();
        if *size != (w, h) || seen >= count {
            return Err(Error::other("unexpected video frame"));
        }
        match mode {
            Mode::HevcAdaptive(q)
            | Mode::HevcEfficient(q)
            | Mode::HevcDense(q)
            | Mode::HevcDenseParallel(q)
            | Mode::HevcArchive(q)
            | Mode::HevcLean(q) => {
                let last = seen + 1 == count || (seen + 1).is_multiple_of(gop_period(mode, fps));
                adaptive.push(data, last, *size, fps, q, muxer)?;
            }
            Mode::HevcMotion(q) => {
                // Retain all encoders so periodic CRA pictures share the
                // same picture order and key QP schedule as the baseline.
                if search.is_none() {
                    search = Some(motion::Search::hevc(
                        hevc_candidates(w, h, fps, q)?,
                        threads,
                    )?);
                }
                let last = seen + 1 == count
                    || (seen + 1).is_multiple_of(crate::hevc_encode::KEY_INTERVAL);
                search.as_mut().unwrap().push(data, last, muxer)?;
            }
            Mode::Hevc(_) | Mode::HevcBalanced(_) | Mode::Quality(_) | Mode::HevcBitrate(_) => {
                let q = match mode {
                    Mode::Hevc(q) | Mode::HevcBalanced(q) | Mode::Quality(q) => q,
                    Mode::HevcBitrate(_) => 28,
                    _ => unreachable!(),
                };
                if hevc.is_none() && matches!(mode, Mode::HevcBalanced(_) | Mode::HevcBitrate(_)) {
                    let config = balanced_config(w, h, fps, q)?;
                    let mut encoder = Encoder::<nanocodec::hevc::HevcBackend>::new(config)
                        .map_err(codec_error)?;
                    // Keep the controller's history across keyframes and preserve all frames.
                    if let Mode::HevcBitrate(kbps) = mode {
                        encoder
                            .set_rate_control(nanocodec::RateControlConfig::new(
                                u64::from(kbps) * 1000,
                            ))
                            .map_err(codec_error)?;
                    }
                    hevc = Some(encoder);
                } else if matches!(mode, Mode::Quality(_)) && hevc.is_none() {
                    let params =
                        nanocodec::preset_params(Codec::Hevc, 1, "slower").map_err(codec_error)?;
                    hevc = Some(crate::hevc_encode::new_encoder(
                        w,
                        h,
                        fps,
                        q,
                        params,
                        gop_period(mode, fps),
                    )?);
                }
                bytes.clear();
                crate::hevc_encode::write_frame(&mut hevc, &mut bytes, q, w, h, &data, fps)?;
                muxer.push_hevc(&bytes)?;
            }
            Mode::Crf(q) | Mode::Compact(q) | Mode::Fast(q) | Mode::Motion(q) => {
                let period = gop_period(mode, fps);
                let config = avc.prepare(q, *size, fps, period, seen, &data);
                if matches!(mode, Mode::Motion(_)) {
                    if let Some(config) = config {
                        search = Some(motion::Search::new(config, threads)?);
                    }
                    let last = seen + 1 == count || (seen + 1).is_multiple_of(period);
                    let trial = search
                        .as_mut()
                        .ok_or_else(|| Error::other("missing motion search"))?;
                    trial.push(data, last, muxer)?;
                    if last {
                        search = None;
                    }
                } else {
                    let raw = RawFrame::packed_i420(&data, w, h).map_err(codec_error)?;
                    muxer.push(&avc.encode(config, &raw)?)?;
                }
            }
        }
        seen += 1;
        Ok(())
    })?;
    if seen != count {
        return Err(Error::other("missing frames"));
    }
    let (_, mut muxer) = state.ok_or_else(|| Error::other("empty video"))?;
    if parallel_hevc(mode) {
        adaptive.finish(&mut muxer)?;
    }
    match audio {
        Some(a) => muxer.finish_audio(&mut input, &a),
        None => muxer.finish(),
    }
}

fn balanced_config(w: usize, h: usize, fps: FrameRate, qp: u8) -> io::Result<EncoderConfig> {
    preset_config(w, h, fps, qp, "slow")
}

fn preset_config(
    w: usize,
    h: usize,
    fps: FrameRate,
    qp: u8,
    preset: &str,
) -> io::Result<EncoderConfig> {
    let period = gop_period(Mode::HevcBalanced(qp), fps);
    let params = nanocodec::preset_params(Codec::Hevc, 1, preset).map_err(codec_error)?;
    // A long GOP otherwise gives the first picture a large QP discount,
    // even when the clip ends before that extra detail can pay off.
    Ok(EncoderConfig {
        key_qp_offset: Some(4),
        ..crate::hevc_encode::encoder_config(w, h, fps, qp, params, period)
    })
}

fn hevc_candidates(w: usize, h: usize, fps: FrameRate, qp: u8) -> io::Result<Vec<EncoderConfig>> {
    use crate::hevc_encode::{KEY_INTERVAL, encoder_config};

    // QP changes also change the PPS. Keep one hvcC and vary only the
    // encoder's cost model, with the unmodified preset as the fallback.
    let config = |params| encoder_config(w, h, fps, qp, params, KEY_INTERVAL);
    let mut perceptual = nanocodec::preset_params(Codec::Hevc, 1, "slower").map_err(codec_error)?;
    let mut uniform = perceptual.clone();
    perceptual.set("decision.lambda_scale", 1.25);
    perceptual.set("quant.trellis_lambda_scale", 1.25);
    uniform.set("decision.ssim_rd_strength", 0.0);
    uniform.set("quant.trellis_csf", 0.0);
    uniform.set("hevc.lambda_scale", 1.6);
    Ok(vec![
        config(Default::default()),
        config(perceptual),
        config(uniform),
    ])
}

fn mux<W: Write + Seek>(out: W, w: u32, h: u32, fps: Rate, mode: Mode) -> io::Result<Muxer<W>> {
    match mode {
        Mode::Hevc(_)
        | Mode::HevcBitrate(_)
        | Mode::Quality(_)
        | Mode::HevcMotion(_)
        | Mode::HevcBalanced(_)
        | Mode::HevcAdaptive(_)
        | Mode::HevcEfficient(_)
        | Mode::HevcDense(_)
        | Mode::HevcDenseParallel(_)
        | Mode::HevcArchive(_)
        | Mode::HevcLean(_) => Muxer::new_hevc(out, w, h, fps),
        Mode::Crf(_) | Mode::Compact(_) | Mode::Fast(_) | Mode::Motion(_) => {
            Muxer::new(out, w, h, fps)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hevc_bitrate_validates_before_inspection_and_uses_balanced_gop() {
        let fps = FrameRate { num: 25, den: 1 };
        assert_eq!(gop_period(Mode::HevcBitrate(1000), fps), 100);
        for kbps in [0, 200_001, u32::MAX] {
            let mut output = std::io::Cursor::new(Vec::new());
            let err = export(
                std::io::Cursor::new(Vec::new()),
                &mut output,
                Mode::HevcBitrate(kbps),
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(output.into_inner().is_empty());
        }
        let config = balanced_config(64, 64, fps, 28).unwrap();
        assert_eq!(config.quantizer, 28);
        assert_eq!(config.intra_period, 100);
        assert_eq!(config.key_qp_offset, Some(4));
    }
    #[test]
    fn hevc_efficient_and_dense_use_four_second_gop_and_reject_invalid_qp() {
        let integer = FrameRate { num: 25, den: 1 };
        let fractional = FrameRate {
            num: 30000,
            den: 1001,
        };
        for (valid, invalid) in [
            (Mode::HevcEfficient(28), Mode::HevcEfficient(52)),
            (Mode::HevcDense(28), Mode::HevcDense(52)),
            (Mode::HevcDenseParallel(28), Mode::HevcDenseParallel(52)),
            (Mode::HevcArchive(28), Mode::HevcArchive(52)),
            (Mode::HevcLean(28), Mode::HevcLean(52)),
        ] {
            assert_eq!(gop_period(valid, integer), 100);
            assert_eq!(gop_period(valid, fractional), 120);
            let input = std::io::Cursor::new(Vec::new());
            let mut output = std::io::Cursor::new(Vec::new());
            let err = export(input, &mut output, invalid).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(output.into_inner().is_empty());
        }
    }

    #[test]
    fn hevc_balanced_uses_four_second_gop_and_rejects_invalid_qp() {
        let integer = FrameRate { num: 25, den: 1 };
        let fractional = FrameRate {
            num: 30000,
            den: 1001,
        };
        let config = balanced_config(64, 64, integer, 28).unwrap();
        assert_eq!(config.quantizer, 28);
        assert_eq!(config.key_qp_offset, Some(4));
        assert_eq!(config.intra_period, 100);
        assert_eq!(gop_period(Mode::HevcBalanced(28), fractional), 120);
        let input = std::io::Cursor::new(Vec::new());
        let mut output = std::io::Cursor::new(Vec::new());
        let err = export(input, &mut output, Mode::HevcBalanced(52)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(output.into_inner().is_empty());
    }

    #[test]
    fn hevc_motion_candidates_share_one_parameter_set_at_every_qp() {
        let fps = FrameRate {
            num: 30000,
            den: 1001,
        };
        let data = [90; 64 * 64 * 3 / 2];
        let raw = RawFrame::packed_i420(&data, 64, 64).unwrap();
        for qp in 0..=51 {
            let rate = Rate {
                num: fps.num,
                den: fps.den,
            };
            let mut mux = Muxer::new_hevc(std::io::Cursor::new(Vec::new()), 64, 64, rate).unwrap();
            let configs = hevc_candidates(64, 64, fps, qp).unwrap();
            assert_eq!(configs.len(), 3);
            for config in configs {
                let mut encoder = Encoder::<nanocodec::hevc::HevcBackend>::new(config).unwrap();
                // Each initial IDR carries VPS/SPS/PPS. The muxer rejects changes.
                mux.push_hevc(&encoder.encode_raw(&raw).unwrap().data)
                    .unwrap();
            }
            mux.finish().unwrap();
        }
    }

    #[test]
    fn compact_gop_period() {
        let integer = FrameRate { num: 25, den: 1 };
        let fractional = FrameRate {
            num: 30000,
            den: 1001,
        };
        assert_eq!(gop_period(Mode::Compact(23), integer), 100);
        assert_eq!(gop_period(Mode::Compact(23), fractional), 120);
        assert_eq!(gop_period(Mode::Crf(23), fractional), 30);
        assert_eq!(gop_period(Mode::Fast(23), fractional), 30);
    }

    #[test]
    fn masking() {
        let flat = vec![96; 4096];
        let edges: Vec<_> = (0..4096)
            .map(|i| if i % 2 == 0 { 0 } else { 255 })
            .collect();
        assert!(factor(25, &flat, None) < factor(25, &edges, None));
        assert!(factor(25, &flat, None) < factor(25, &flat, Some(&edges)));
        assert_eq!(factor(0, &flat, None), 0);
        assert_eq!(factor(51, &edges, None), 51);
    }
}
