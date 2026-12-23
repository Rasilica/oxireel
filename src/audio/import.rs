//! Re-encodes a Matroska soundtrack so that it starts and ends with the video.
use super::{FIT_KBPS, aac, resample::Resampler};
use crate::{
    encode::container::{MAX_DRIFT_NS, bad, packet},
    matroska::Track,
    mp4::Audio,
};
use std::{
    f32::consts::FRAC_1_SQRT_2,
    io::{self, Read, Seek, Write},
};

const SECOND: i128 = 1_000_000_000;

/// Encodes `frames` frames of 48 kHz stereo from the video's first picture, shown at `start`, on.
/// Sound outside the video is cut and missing sound is silent. The returned track indexes the
/// returned packets.
pub(crate) fn encode(
    r: &mut (impl Read + Seek),
    t: &Track,
    start: i64,
    frames: u64,
) -> io::Result<(Audio, Vec<u8>)> {
    match t.codec.as_str() {
        "A_AAC" => {
            let (track, lead) = aac_track(t, start)?;
            super::fit(r, &track, lead, frames)
        }
        "A_AC3" | "A_EAC3" => super::spool(|w| dolby(r, t, start, frames, w), 0, frames, FIT_KBPS),
        #[cfg(feature = "webm")]
        "A_OPUS" => super::spool(|w| opus(r, t, start, frames, w), 0, frames, OPUS_KBPS),
        #[cfg(not(feature = "webm"))]
        "A_OPUS" => Err(bad("Opus requires webm feature or mute")),
        _ => Err(bad("unsupported audio, use mute")),
    }
}

fn samples(ns: i128, rate: u32) -> i128 {
    (ns * i128::from(rate) + SECOND / 2).div_euclid(SECOND)
}

/// Describes all packets at the times the container gives, and the silence before them in 48 kHz
/// frames.
fn aac_track(t: &Track, start: i64) -> io::Result<(Audio, u64)> {
    let (scale, _) = aac::own_config(&t.private)?;
    let first = t.packets.first().ok_or_else(|| bad("empty AAC"))?.pts_ns;
    let stamp = |ns: i64| samples(i128::from(ns) - i128::from(first), scale);
    let runs = t
        .packets
        .windows(2)
        .map(|p| u32::try_from(stamp(p[1].pts_ns) - stamp(p[0].pts_ns)).map(|n| (1, n)))
        .chain([Ok((1, 1024))])
        .collect::<Result<_, _>>()
        .map_err(|_| bad("invalid AAC timing"))?;
    let offset = i128::from(first) - i128::from(t.delay_ns) - i128::from(start);
    let track = Audio {
        entry: vec![],
        asc: t.private.clone(),
        samples: t.packets.iter().map(|p| (p.offset, p.size)).collect(),
        runs,
        scale,
        priming: u32::try_from(samples(-offset, scale).max(0))
            .map_err(|_| bad("unsupported audio offset"))?,
    };
    Ok((track, samples(offset.max(0), 48_000) as u64))
}

/// Decodes AC-3 or E-AC-3, whose packets hold one or more frames.
fn dolby(
    r: &mut (impl Read + Seek),
    t: &Track,
    start: i64,
    frames: u64,
    w: impl Write,
) -> io::Result<()> {
    let error = |e| io::Error::new(io::ErrorKind::InvalidData, format!("AC-3 decoder: {e}"));
    let first = t.packets.first().ok_or_else(|| bad("empty AC-3"))?;
    let rate = filmcraft_ac3::parse_header(&packet(r, first)?)
        .map_err(error)?
        .sample_rate;
    let mut decoder = filmcraft_ac3::Decoder::new();
    let mut placer = Placer::new(w, rate, frames)?;
    let (mut previous, mut ns) = (None, 0);
    for p in &t.packets {
        // Laced packets share one time if the track does not state their duration.
        if previous != Some(p.pts_ns) {
            previous = Some(p.pts_ns);
            ns = i128::from(p.pts_ns) - i128::from(t.delay_ns) - i128::from(start);
        }
        let data = packet(r, p)?;
        let mut rest = &data[..];
        while !rest.is_empty() {
            let frame = decoder.decode(rest).map_err(error)?;
            rest = &rest[frame.header.frame_bytes..];
            // Other substreams extend 5.1 to more channels or hold other programs.
            if !frame.header.is_primary() {
                continue;
            }
            if frame.header.sample_rate != rate {
                return Err(bad("AC-3 sample rate changes"));
            }
            let sound = stereo(frame.header.acmod, frame.header.lfeon, &frame.channels);
            if !placer.push(ns, &sound)? {
                return placer.out.finish();
            }
            ns += sound.len() as i128 * SECOND / i128::from(rate);
        }
    }
    placer.out.finish()
}

/// Mixes AC-3 channels, ordered L R C LFE and surrounds, as A/52 section 7.8 does without the
/// bass channel. Loud passages may clip, as scaling for the worst case would halve the volume.
fn stereo(mode: u8, has_bass: bool, channels: &[Vec<f32>]) -> Vec<[f32; 2]> {
    const M: f32 = FRAC_1_SQRT_2;
    const LEFT: [f32; 2] = [1., 0.];
    const RIGHT: [f32; 2] = [0., 1.];
    const CENTRE: [f32; 2] = [M, M];
    const REAR: [f32; 2] = [0.5, 0.5];
    const REAR_LEFT: [f32; 2] = [M, 0.];
    const REAR_RIGHT: [f32; 2] = [0., M];
    let (front, rear): (&[_], &[_]) = match mode {
        1 => (&[CENTRE], &[]),
        3 => (&[LEFT, RIGHT, CENTRE], &[]),
        4 => (&[LEFT, RIGHT], &[REAR]),
        5 => (&[LEFT, RIGHT, CENTRE], &[REAR]),
        6 => (&[LEFT, RIGHT], &[REAR_LEFT, REAR_RIGHT]),
        7 => (&[LEFT, RIGHT, CENTRE], &[REAR_LEFT, REAR_RIGHT]),
        _ => (&[LEFT, RIGHT], &[]),
    };
    let bass: &[[f32; 2]] = if has_bass { &[[0.; 2]] } else { &[] };
    let mut out = vec![[0.; 2]; channels.first().map_or(0, Vec::len)];
    for (channel, gain) in channels.iter().zip([front, bass, rear].concat()) {
        for (sum, sample) in out.iter_mut().zip(channel) {
            sum[0] += sample * gain[0];
            sum[1] += sample * gain[1];
        }
    }
    out
}

#[cfg(feature = "webm")]
const OPUS_KBPS: u32 = 128;

#[cfg(feature = "webm")]
fn opus(
    r: &mut (impl Read + Seek),
    t: &Track,
    start: i64,
    frames: u64,
    w: impl Write,
) -> io::Result<()> {
    const RATE: u32 = 48_000;
    /// Offsets this small are left alone.
    const MAX_OFFSET_NS: u64 = 10_000_000;
    let h = &t.private;
    if h.len() < 19
        || !h.starts_with(b"OpusHead")
        || h[8] != 1
        || h[18] != 0
        || !matches!(h[9], 1 | 2)
        || h[16..18] != [0, 0]
    {
        return Err(bad("unsupported Opus header"));
    }
    let skip = i128::from(u16::from_le_bytes([h[10], h[11]])) * SECOND / i128::from(RATE);
    let first = t.packets.first().ok_or_else(|| bad("empty Opus"))?.pts_ns;
    let origin = if first.abs_diff(start) > MAX_OFFSET_NS {
        start
    } else {
        first
    };
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Stereo).map_err(io::Error::other)?;
    let mut placer = Placer::new(w, RATE, frames)?;
    let mut buf = [0i16; 11520];
    for p in &t.packets {
        let n = decoder
            .decode(&packet(r, p)?, &mut buf, false)
            .map_err(io::Error::other)?;
        let sound: Vec<_> = buf.as_chunks::<2>().0[..n]
            .iter()
            .map(|s| s.map(|v| f32::from(v) / 32768.))
            .collect();
        if !placer.push(i128::from(p.pts_ns) - i128::from(origin) - skip, &sound)? {
            break;
        }
    }
    placer.out.finish()
}

/// Lays decoded sound out from the start of the video, in samples of the source rate.
struct Placer<W: Write> {
    out: Resampler<W>,
    rate: u32,
    /// Where the sound so far ends. Negative before the video starts.
    at: i128,
    end: i128,
}

impl<W: Write> Placer<W> {
    /// `frames` is the length of the video at 48 kHz.
    fn new(w: W, rate: u32, frames: u64) -> io::Result<Self> {
        Ok(Self {
            out: Resampler::new(w, rate)?,
            rate,
            at: i128::MIN,
            end: i128::from((frames * u64::from(rate)).div_ceil(48_000)),
        })
    }

    /// Adds sound that plays `ns` after the video starts. Gaps become silence and overlaps are
    /// cut, unless they are too short to notice. Returns whether the video goes on after it.
    fn push(&mut self, ns: i128, sound: &[[f32; 2]]) -> io::Result<bool> {
        let stamp = samples(ns, self.rate);
        let drift = samples(MAX_DRIFT_NS, self.rate).unsigned_abs();
        let from = if stamp.abs_diff(self.at) > drift {
            stamp
        } else {
            self.at
        };
        let written = self.at.max(0);
        const SILENCE: [[f32; 2]; 1024] = [[0.; 2]; 1024];
        let mut gap = (from.min(self.end) - written).max(0) as usize;
        while gap > 0 {
            let n = gap.min(SILENCE.len());
            self.out.push(&SILENCE[..n])?;
            gap -= n;
        }
        let cut = (written - from).clamp(0, sound.len() as i128) as usize;
        self.out.push(&sound[cut..])?;
        self.at = self.at.max(from + sound.len() as i128);
        Ok(self.at < self.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Places blocks of `(ns, first value, length)` in a video of `frames` frames and returns
    /// the left channel.
    fn place(frames: u64, blocks: &[(i128, i16, i16)]) -> Vec<i16> {
        let mut pcm = Vec::new();
        let mut placer = Placer::new(&mut pcm, 48_000, frames).unwrap();
        for &(ns, first, len) in blocks {
            let sound: Vec<_> = (first..first + len)
                .map(|v| [f32::from(v) / 32768.; 2])
                .collect();
            if !placer.push(ns, &sound).unwrap() {
                break;
            }
        }
        placer.out.finish().unwrap();
        let samples = pcm.as_chunks::<4>().0.iter();
        samples.map(|s| i16::from_le_bytes([s[0], s[1]])).collect()
    }

    #[test]
    fn sound_starts_with_the_video() {
        const MS: i128 = 1_000_000;
        // One millisecond is 48 samples. Early sound is cut, late sound follows silence.
        assert_eq!(place(1000, &[(-MS, 1, 100)])[..3], [49, 50, 51]);
        let late = place(1000, &[(MS, 1, 100)]);
        assert_eq!(late[46..50], [0, 0, 1, 2]);
        // The second block follows the first, which ends 140 samples before the video starts.
        let split = place(1000, &[(-5 * MS, 1, 100), (-3 * MS, 101, 200)]);
        assert_eq!(split[..2], [241, 242]);
    }

    #[test]
    fn gaps_become_silence_and_overlaps_are_cut() {
        const MS: i128 = 1_000_000;
        // A block lasts 10 ms. Times 15 ms off are jitter, 30 ms off are real.
        let block = |ms: i128, first| (ms * MS, first, 480);
        let steady = place(9000, &[block(0, 1), block(25, 481), block(5, 961)]);
        assert_eq!(steady, (1..=1440).collect::<Vec<_>>());
        let gap = place(9000, &[block(0, 1), block(40, 481)]);
        assert_eq!(gap.len(), 50 * 48);
        assert_eq!(gap[478..482], [479, 480, 0, 0]);
        assert_eq!(gap[1918..1922], [0, 0, 481, 482]);
        let overlap = place(9000, &[(0, 1, 1920), (10 * MS, 2001, 1920)]);
        assert_eq!(overlap.len(), 50 * 48);
        assert_eq!(overlap[1918..1922], [1919, 1920, 3441, 3442]);
    }

    #[test]
    fn nothing_is_written_far_beyond_the_video() {
        let pcm = place(
            100,
            &[(0, 1, 10), (i128::from(i64::MAX), 11, 10), (0, 21, 10)],
        );
        assert!((100..200).contains(&pcm.len()), "{}", pcm.len());
        assert!(pcm[10..100].iter().all(|&v| v == 0));
    }

    #[test]
    fn surround_is_mixed_without_the_bass_channel() {
        let mix = |mode, bass, levels: &[f32]| {
            let channels: Vec<_> = levels.iter().map(|&v| vec![v]).collect();
            stereo(mode, bass, &channels)[0].map(|v| (v * 1000.).round() as i32)
        };
        assert_eq!(mix(7, true, &[0.1, 0.2, 0., 0.9, 0., 0.]), [100, 200]);
        assert_eq!(mix(7, true, &[0., 0., 0.1, 0.9, 0.2, 0.]), [212, 71]);
        assert_eq!(mix(7, false, &[0., 0., 0., 0., 0.1]), [0, 71]);
        assert_eq!(mix(6, true, &[0., 0., 0.9, 0.1, 0.]), [71, 0]);
        assert_eq!(mix(5, false, &[0., 0., 0., 0.1]), [50, 50]);
        assert_eq!(mix(4, true, &[0., 0., 0.9, 0.1]), [50, 50]);
        assert_eq!(mix(3, true, &[0., 0., 0.1, 0.9]), [71, 71]);
        assert_eq!(mix(2, false, &[0.1, 0.2]), [100, 200]);
        assert_eq!(mix(1, true, &[0.1, 0.9]), [71, 71]);
        assert_eq!(mix(0, false, &[0.1, 0.2]), [100, 200]);
    }
}
