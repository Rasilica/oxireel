use super::*;
use crate::mp4::{
    clip,
    demux::{native, timeline},
};

const FIT_RATE: u64 = 48_000;

/// A zero-based audio index selects one AAC stream. None uses the first if present.
/// AAC packets are copied when the stream spans the video. Otherwise it is re-encoded with
/// silence, and the last picture is held, so that neither track is cut short.
#[derive(Default, Debug, Clone, Copy)]
pub struct ConvertOptions {
    /// Output rate, 1..=120. None keeps a constant source rate, or picks a common rate
    /// near the median frame time.
    pub fps: Option<u32>,
    pub audio: Option<u32>,
    pub mute: bool,
    pub gray: bool,
    pub flip: bool,
    /// H.264 quantizer, 0..=51. None keeps the baseline default.
    pub qp: Option<u8>,
    /// Average video bitrate in kbps, mutually exclusive with qp.
    pub bitrate: Option<u32>,
    /// Motion estimation effort. None keeps the fast preset.
    pub preset: Option<Preset>,
    /// Encode Main profile with CABAC entropy coding.
    pub cabac: bool,
}

/// Stream frames in presentation order. The callback receives completed and total
/// output frames and can return an error to cancel. Discard partial streams on error.
pub fn convert(
    input: impl Read + Seek,
    output: impl Write + Seek,
    options: ConvertOptions,
    progress: impl FnMut(u32, u32) -> io::Result<()>,
) -> io::Result<()> {
    run(input, output, options, progress, None, serial)
}

/// Transform each display-oriented YUV420p output frame before encoding.
/// The callback receives milliseconds, width, height and mutable planes.
pub fn render(
    input: impl Read + Seek,
    output: impl Write + Seek,
    options: ConvertOptions,
    progress: impl FnMut(u32, u32) -> io::Result<()>,
    mut paint: impl FnMut(u64, u32, u32, &mut [u8]) -> io::Result<()>,
) -> io::Result<()> {
    run(input, output, options, progress, Some(&mut paint), serial)
}

type Painter<'a> = dyn FnMut(u64, u32, u32, &mut [u8]) -> io::Result<()> + 'a;
type Emit<'a> = dyn FnMut(usize, usize, &[u8]) -> io::Result<()> + 'a;
fn serial<R: Read + Seek>(input: &mut R, track: u32, emit: &mut Emit<'_>) -> io::Result<()> {
    crate::decode::decode_frames(input, track, emit)
}

/// Overlap decoding with encoding. At most one completed frame waits in the queue.
/// The progress callback remains on the caller's thread.
pub fn convert_parallel(
    input: impl Read + Seek + Send,
    output: impl Write + Seek,
    options: ConvertOptions,
    progress: impl FnMut(u32, u32) -> io::Result<()>,
) -> io::Result<()> {
    run(input, output, options, progress, None, parallel)
}

fn parallel<R: Read + Seek + Send>(
    input: &mut R,
    track: u32,
    emit: &mut Emit<'_>,
) -> io::Result<()> {
    std::thread::scope(|scope| {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let worker = std::thread::Builder::new().spawn_scoped(scope, move || {
            crate::decode::decode_owned(input, track, |w, h, data| {
                tx.send((w, h, data))
                    .map_err(|_| Error::other("encoding stopped"))
            })
        })?;
        // Drop the receiver before joining, including on cancellation.
        let result = rx
            .into_iter()
            .try_for_each(|(w, h, data)| emit(w, h, &data));
        let decoded = worker
            .join()
            .map_err(|_| Error::other("decoder worker failed"))?;
        result.and(decoded)
    })
}

fn run<R: Read + Seek>(
    mut input: R,
    output: impl Write + Seek,
    options: ConvertOptions,
    mut progress: impl FnMut(u32, u32) -> io::Result<()>,
    mut paint: Option<&mut Painter<'_>>,
    decode: fn(&mut R, u32, &mut Emit<'_>) -> io::Result<()>,
) -> io::Result<()> {
    let mut plan = timeline::read(&mut input, options.fps, options.mute)?;
    if options.audio.is_some() && options.mute {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "conflicting audio options",
        ));
    }
    let audio = if options.mute || (plan.audio_count == 0 && options.audio.is_none()) {
        None
    } else {
        Some(soundtrack(
            &mut input,
            options.audio.unwrap_or(0),
            &mut plan,
        )?)
    };
    let total = last_frame(&plan)?;
    progress(0, total)?;
    let mut sink = Some(output);
    let mut state = None;
    let mut ends = plan.ends.into_iter();
    let mut written = 0;
    let mut scratch = Vec::new();
    decode(&mut input, plan.video, &mut |w, h, frame| {
        let end = ends
            .next()
            .ok_or_else(|| Error::other("extra decoded frame"))?;
        if state.is_none() {
            let (width, height) = if plan.rotation.is_multiple_of(180) {
                (w, h)
            } else {
                (h, w)
            };
            let edit = Edit {
                start: 0,
                end: total,
                width: width as u32,
                height: height as u32,
                flip: options.flip,
                filters: crate::mp4::Filters {
                    rotate: plan.rotation,
                    ..Default::default()
                },
            };
            let writer = sink.take().ok_or_else(|| Error::other("missing output"))?;
            state = Some((
                Session::configured(writer, edit.width, edit.height, plan.rate, options)?,
                Pipeline::new((w, h), (width, height), Some(&edit))?,
            ));
        }
        let (session, pipeline) = state
            .as_mut()
            .ok_or_else(|| Error::other("missing session"))?;
        let frame = pipeline.apply(frame)?;
        while written < end {
            if let Some(paint) = paint.as_mut() {
                scratch.clear();
                scratch.extend_from_slice(frame);
                let ms =
                    u64::from(written) * 1000 * u64::from(plan.rate.den) / u64::from(plan.rate.num);
                paint(
                    ms,
                    session.width as u32,
                    session.height as u32,
                    &mut scratch,
                )?;
                session.push_frame(&scratch, options.gray)?;
            } else {
                session.push_frame(frame, options.gray)?;
            }
            written += 1;
            progress(written, total)?;
        }
        Ok(())
    })?;
    if written != total || ends.next().is_some() {
        return Err(Error::other("incomplete video"));
    }
    let mux = state
        .ok_or_else(|| Error::other("empty video"))?
        .0
        .finish()?;
    match audio {
        Some(Sound {
            track,
            ticks,
            packets: Some(packets),
        }) => mux.finish_timed_audio(&mut io::Cursor::new(packets), &track, ticks),
        Some(sound) => mux.finish_timed_audio(&mut input, &sound.track, sound.ticks),
        None => mux.finish(),
    }
}

fn last_frame(plan: &timeline::Timeline) -> io::Result<u32> {
    let last = plan.ends.last().copied();
    last.ok_or_else(|| Error::other("no output frames"))
}

struct Sound {
    track: crate::mp4::Audio,
    /// Presentation length in output movie ticks.
    ticks: u32,
    /// Re-encoded packets. None copies them from the input.
    packets: Option<Vec<u8>>,
}

/// Copies audio that spans the video to within one frame. Otherwise re-encodes it with silence
/// at either end, extending the last picture if the sound outlasts it.
fn soundtrack(
    input: &mut (impl Read + Seek),
    index: u32,
    plan: &mut timeline::Timeline,
) -> io::Result<Sound> {
    let (track, (delay, movie_scale)) = native::audio_track(input, index)?;
    let rate = plan.rate;
    let total = last_frame(plan)?;
    let ticks: u64 = track
        .runs
        .iter()
        .map(|&(n, d)| u64::from(n) * u64::from(d))
        .sum();
    let target = (u64::from(total) * u64::from(rate.den) * u64::from(track.scale)
        + u64::from(rate.num) / 2)
        / u64::from(rate.num);
    let audible = ticks - u64::from(track.priming);
    let frame = (u64::from(track.scale) * u64::from(rate.den)).div_ceil(u64::from(rate.num));
    if delay == 0 && target.abs_diff(audible) <= frame {
        let (track, ticks) = if target > audible {
            let end = ((u128::from(audible) * u128::from(rate.num) + u128::from(track.scale) / 2)
                / u128::from(track.scale)) as u32;
            (track, end)
        } else {
            (clip::clip(track, rate, 0, total)?, total * rate.den)
        };
        return Ok(Sound {
            track,
            ticks,
            packets: None,
        });
    }
    let samples = |ticks: u64, scale: u32| {
        u128::from(ticks) * u128::from(FIT_RATE) / u128::from(scale.max(1))
    };
    let lead = samples(delay, movie_scale);
    // Ignore a last millisecond that would otherwise add a whole picture.
    let end = (lead + samples(audible, track.scale)).saturating_sub(u128::from(FIT_RATE) / 1000);
    let needed = (end * u128::from(rate.num)).div_ceil(u128::from(FIT_RATE * u64::from(rate.den)));
    let total = u32::try_from(needed)
        .ok()
        .filter(|&n| n <= timeline::MAX_FRAMES)
        .ok_or_else(|| Error::new(ErrorKind::InvalidInput, "audio is too long"))?
        .max(total);
    if let Some(last) = plan.ends.last_mut() {
        *last = total;
    }
    let length = crate::audio::boundary(u64::from(total), rate);
    let (track, packets) = crate::audio::fit(input, &track, lead as u64, length)?;
    Ok(Sound {
        track,
        ticks: total * rate.den,
        packets: Some(packets),
    })
}
