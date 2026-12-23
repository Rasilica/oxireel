//! Bounded independent GOPs for constant-rate AVC.
use super::*;
use std::{collections::VecDeque, thread};

const GROUP: usize = 12;
fn compress(
    frames: Vec<Vec<u8>>,
    w: usize,
    h: usize,
    fps: Rate,
    compact: bool,
) -> io::Result<Vec<Vec<u8>>> {
    let mut cfg = EncoderConfig::baseline(w, h);
    if compact {
        cfg.profile = rusty_h264_common::Profile::Main;
        cfg.cabac = true;
        cfg.qp = 30;
    }
    cfg.gop_size = GROUP as u32;
    cfg.framerate = fps.num as f32 / fps.den as f32;
    cfg.level_idc = level(w as u32, h as u32, fps.num.div_ceil(fps.den));
    let mut encoder = Encoder::new(cfg).map_err(encoder_error)?;
    let y = w * h;
    frames
        .into_iter()
        .map(|data| {
            if data.len() != y * 3 / 2 {
                return Err(Error::other("bad frame length"));
            }
            let (luma, chroma) = data.split_at(y);
            let (u, v) = chroma.split_at(y / 4);
            let planes =
                YuvPlanes::tight(w, h, luma, u, v).ok_or_else(|| Error::other("bad planes"))?;
            encoder.encode_planes(&planes).map_err(encoder_error)
        })
        .collect()
}
type Job<'a> = thread::ScopedJoinHandle<'a, io::Result<Vec<Vec<u8>>>>;
fn drain(job: Job<'_>, mux: &mut Muxer<impl Write + Seek>) -> io::Result<()> {
    for packet in job
        .join()
        .map_err(|_| Error::other("GOP worker failed"))??
    {
        mux.push(&packet)?;
    }
    Ok(())
}
/// Transcode fixed-rate MP4, keeping AAC packets. Use one to eight workers.
pub fn gop(input: impl Read + Seek, output: impl Write + Seek, jobs: usize) -> io::Result<()> {
    run(input, output, jobs, false)
}
/// Parallel GOP conversion at QP 30 with Main profile CABAC.
pub fn compact(input: impl Read + Seek, output: impl Write + Seek, jobs: usize) -> io::Result<()> {
    run(input, output, jobs, true)
}
fn run(
    mut input: impl Read + Seek,
    output: impl Write + Seek,
    jobs: usize,
    compact: bool,
) -> io::Result<()> {
    if !(1..=8).contains(&jobs) {
        return Err(Error::new(ErrorKind::InvalidInput, "expected 1..8 workers"));
    }
    let (track, fps, count, audio) = crate::mp4::demux::native::inspect(&mut input)?;
    let mut output = Some(output);
    let mut state = None;
    let mut frames = Vec::new();
    let mut seen = 0;
    thread::scope(|scope| {
        let mut pending = VecDeque::new();
        crate::decode::decode_owned(&mut input, track, |w, h, frame| {
            if state.is_none() {
                validate(w as u32, h as u32, fps)?;
                state = Some((
                    (w, h),
                    Muxer::new(output.take().unwrap(), w as u32, h as u32, fps)?,
                ));
            }
            let (size, mux) = state.as_mut().unwrap();
            if *size != (w, h) || seen >= count {
                return Err(Error::other("unexpected frame"));
            }
            let cap = jobs.min(((256 << 20) / (GROUP * w * h * 3 / 2)).max(1));
            if pending.len() >= cap {
                drain(pending.pop_front().unwrap(), mux)?;
            }
            frames.push(frame);
            seen += 1;
            if frames.len() == GROUP || seen == count {
                let group = std::mem::take(&mut frames);
                pending.push_back(
                    thread::Builder::new()
                        .spawn_scoped(scope, move || compress(group, w, h, fps, compact))?,
                );
            }
            Ok(())
        })?;
        if seen != count {
            return Err(Error::other("missing frames"));
        }
        let (_, mux) = state.as_mut().ok_or_else(|| Error::other("empty video"))?;
        for job in pending {
            drain(job, mux)?;
        }
        Ok::<_, Error>(())
    })?;
    let (_, mux) = state.unwrap();
    match audio {
        Some(a) => mux.finish_audio(&mut input, &a),
        None => mux.finish(),
    }
}
