use super::*;
use crate::mp4::Rate;

pub(crate) const MAX_FRAMES: u32 = 1_000_000;

pub(crate) struct Timeline {
    pub video: u32,
    pub rate: Rate,
    pub ends: Vec<u32>,
    pub rotation: u32,
    pub audio_count: u32,
}

fn rotation<R: Read + Seek>(p: &mut Parser<R>, tkhd: Atom) -> io::Result<u32> {
    let off = match p.field::<1>(tkhd, 0)?[0] {
        0 => 40,
        1 => 52,
        _ => return Err(invalid("invalid track version")),
    };
    let coeff = |x| x as i32;
    match [
        word(p, tkhd, off)?,
        word(p, tkhd, off + 4)?,
        word(p, tkhd, off + 12)?,
        word(p, tkhd, off + 16)?,
    ]
    .map(coeff)
    {
        [65536, 0, 0, 65536] => Ok(0),
        [0, 65536, -65536, 0] => Ok(90),
        [-65536, 0, 0, -65536] => Ok(180),
        [0, -65536, 65536, 0] => Ok(270),
        _ => Err(invalid("unsupported display matrix")),
    }
}

/// Which output frame shows a picture first if its time falls between two.
#[derive(Clone, Copy)]
enum Placement {
    Next,
    Nearest,
    /// The one after the previous picture's, until that is 3/4 of a frame off. Nearest frames
    /// would drop and repeat pictures wherever uneven times jitter around a half.
    Steady,
}

impl Placement {
    /// First frames of all pictures but the first, which starts at 0. `times` are sorted and
    /// count `tick` units per output frame.
    fn starts(self, times: impl Iterator<Item = i128>, tick: i128) -> impl Iterator<Item = i128> {
        let (bias, slack) = match self {
            Self::Next => (tick - 1, 0),
            Self::Nearest => (tick / 2, 0),
            Self::Steady => (tick / 2, tick * 3 / 4),
        };
        times.scan(0, move |start: &mut i128, at| {
            let next = *start + 1;
            *start = if (at - next * tick).abs() <= slack {
                next
            } else {
                (*start).max((at + bias) / tick)
            };
            Some(*start)
        })
    }
}

/// Output frame index at which each picture stops being shown. Pictures outside the edit get
/// no frames, and the first visible one also covers any time before it.
fn boundaries(source: &Source, rate: Rate, placement: Placement) -> io::Result<Vec<u32>> {
    let tick = i128::from(source.scale) * i128::from(rate.den);
    let total = (i128::from(source.duration) * i128::from(rate.num) + tick / 2) / tick;
    if !(1..=i128::from(MAX_FRAMES)).contains(&total) {
        return Err(invalid("invalid output frame count"));
    }
    let times = source.pts.iter().skip(1);
    let times = times.map(|&t| i128::from(t.max(0)) * i128::from(rate.num));
    let mut ends: Vec<u32> = placement
        .starts(times, tick)
        .map(|n| n.min(total) as u32)
        .collect();
    ends.push(total as u32);
    Ok(ends)
}

/// Common rate closest to the typical frame time, for sources without a constant one.
fn suggested_rate(runs: &[(u32, u32)], scale: u32) -> io::Result<Rate> {
    const COMMON: [(u32, u32); 9] = [
        (24000, 1001),
        (24, 1),
        (25, 1),
        (30000, 1001),
        (30, 1),
        (50, 1),
        (60000, 1001),
        (60, 1),
        (120, 1),
    ];
    let mut steps: Vec<_> = runs.iter().filter(|r| r.1 > 0).copied().collect();
    steps.sort_unstable_by_key(|r| r.1);
    let half = steps.iter().map(|r| u64::from(r.0)).sum::<u64>() / 2;
    let mut seen = 0;
    let median = steps
        .iter()
        .find(|r| {
            seen += u64::from(r.0);
            seen > half
        })
        .ok_or_else(|| invalid("missing frame times"))?
        .1;
    let near = |tolerance: u32| {
        let steps = steps.iter().filter(|r| r.1.abs_diff(median) <= tolerance);
        steps.fold((0u64, 0u64), |(n, t), r| {
            (n + u64::from(r.0), t + u64::from(r.0) * u64::from(r.1))
        })
    };
    // Averaging the steps around the median undoes rounding to a coarse clock. A step that
    // nearly every picture shares is exact already.
    let (exact, (count, ticks)) = (near(0), near(median / 4));
    let (count, ticks) = if exact.0 * 5 >= count * 4 {
        exact
    } else {
        (count, ticks)
    };
    let fps = f64::from(scale) * count as f64 / ticks as f64;
    if fps < 23. {
        return Ok((fps.round().max(1.) as u32).into());
    }
    let distance = |&(num, den): &(u32, u32)| (f64::from(num) / f64::from(den) / fps).ln().abs();
    COMMON
        .into_iter()
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .map(|(num, den)| Rate { num, den })
        .ok_or_else(|| invalid("unsupported frame rate"))
}

/// Shows pictures without a constant rate, taken at sorted `pts` nanoseconds, at a common one.
/// Returns that rate and the output frame index at which each picture stops being shown. The
/// last picture, whose duration is unknown, is held at least until `until`.
pub(crate) fn resample(pts: &[i64], until: i64) -> io::Result<(Rate, Vec<u32>)> {
    const SCALE: u32 = 1_000_000_000;
    let steps: Vec<_> = pts
        .windows(2)
        .map(|w| (1, w[1].abs_diff(w[0]).min(u64::from(u32::MAX)) as u32))
        .collect();
    if steps.iter().any(|s| s.1 == 0) {
        return Err(invalid("duplicate timestamp"));
    }
    let rate = suggested_rate(&steps, SCALE)?;
    let tick = i128::from(SCALE) * i128::from(rate.den);
    let time = |t: i64| (i128::from(t) - i128::from(pts[0])) * i128::from(rate.num);
    let times = pts.iter().skip(1).map(|&t| time(t));
    let mut ends: Vec<_> = Placement::Steady.starts(times, tick).collect();
    let held = (time(until) + tick - 1) / tick;
    let total = held.max(ends.last().map_or(1, |start| start + 1));
    if total > i128::from(MAX_FRAMES) {
        return Err(invalid("invalid output frame count"));
    }
    ends.push(total);
    let ends = ends.into_iter().map(|n| n as u32).collect();
    Ok((rate, ends))
}

/// `pts` are sorted and count from the start of the presentation, which lasts `duration`.
struct Source {
    video: u32,
    rotation: u32,
    audio_count: u32,
    pts: Vec<i64>,
    scale: u32,
    duration: u64,
    runs: Vec<(u32, u32)>,
    /// The presentation is the whole track, starting with its first picture.
    whole: bool,
}

fn source(input: &mut (impl Read + Seek), mute: bool) -> io::Result<Source> {
    let mut p = Parser { input, boxes: 0 };
    let end = p.input.seek(SeekFrom::End(0))?;
    let top = p.children(0, end)?;
    let moov = unique(&top, b"moov")?;
    let movie = p.children(moov.start, moov.end)?;
    if movie.iter().any(|a| &a.name == b"mvex") || top.iter().any(|a| &a.name == b"moof") {
        return Err(invalid("fragmented MP4, run ff flatten IN OUT first"));
    }
    let (movie_scale, _) = native::media_header(&mut p, unique(&movie, b"mvhd")?)?;
    let mut source = None;
    let mut audio_count = 0;
    for (i, track) in movie.iter().filter(|a| &a.name == b"trak").enumerate() {
        let children = p.children(track.start, track.end)?;
        let mdia = unique(&children, b"mdia")?;
        let media = p.children(mdia.start, mdia.end)?;
        match &p.field::<4>(unique(&media, b"hdlr")?, 8)? {
            b"soun" => audio_count += 1,
            b"vide" if source.is_none() => source = Some((i as u32, children, media)),
            b"vide" => return Err(invalid("several video tracks are unsupported")),
            // Phones and cameras add timecode, location and sensor tracks.
            _ => {}
        }
    }
    let (video, children, media) = source.ok_or_else(|| invalid("missing video"))?;
    let rotation = rotation(&mut p, unique(&children, b"tkhd")?)?;
    let (scale, _) = native::media_header(&mut p, unique(&media, b"mdhd")?)?;
    let (_, boxes, descriptions, _) = track_tables(&mut p, video)?;
    let count = layout(&mut p, &boxes, descriptions)?.samples;
    let mut pts = timing::presentation(&mut p, &boxes, count)?;
    // The tables decide the duration. Headers are often rounded or stale.
    let runs: Vec<_> = timing::runs(&mut p, unique(&boxes, b"stts")?, false)?
        .into_iter()
        .map(|(n, delta)| (n, delta as u32))
        .collect();
    let duration = runs
        .iter()
        .map(|&(n, d)| i64::from(n) * i64::from(d))
        .sum::<i64>();
    pts.sort_unstable();
    if pts.windows(2).any(|w| w[0] == w[1]) {
        return Err(invalid("duplicate timestamp"));
    }
    let (Some(&first), Some(&last)) = (pts.first(), pts.last()) else {
        return Err(invalid("missing timestamps"));
    };
    let mut end = first + duration;
    let open_end = last >= end;
    if open_end {
        // The last picture has no usable duration. Repeat the previous step.
        end = last + pts.len().checked_sub(2).map_or(1, |i| last - pts[i]);
    }
    let segment = native::segment(&mut p, &children)?;
    let clocked = segment.is_some() || (audio_count > 0 && !mute);
    let edit = segment.as_ref().map(|s| (s.duration, s.start));
    let whole = !clocked
        || (segment.as_ref().is_none_or(|s| s.delay == 0)
            && native::check_edit(edit, first, (end - first) as u64, scale, movie_scale).is_ok());
    let (start, stop, delay) = match segment {
        _ if whole => (first, end, 0),
        None => (0, end, 0),
        Some(s) => {
            let start = i64::from(s.start);
            let length = native::rescale(s.duration, movie_scale, scale)?;
            let stop = match i64::try_from(length) {
                Ok(n) if n > 0 => start.saturating_add(n).min(end),
                _ => end,
            };
            // An edit measured without the last picture's duration would hide that picture.
            let slack = native::rescale(1, movie_scale, scale)? as i64 + 1;
            let stop = if open_end && stop.abs_diff(last) <= slack as u64 {
                end
            } else {
                stop
            };
            (start, stop, native::rescale(s.delay, movie_scale, scale)?)
        }
    };
    let delay = i64::try_from(delay).map_err(|_| invalid("invalid edit list"))?;
    if start >= stop {
        return Err(invalid("edit list shows no video"));
    }
    let shift = |t: i64| t.checked_sub(start).and_then(|t| t.checked_add(delay));
    let pts = pts
        .into_iter()
        .map(shift)
        .collect::<Option<Vec<_>>>()
        .ok_or_else(|| invalid("timestamp overflow"))?;
    let duration = shift(stop).ok_or_else(|| invalid("timestamp overflow"))? as u64;
    Ok(Source {
        video,
        rotation,
        audio_count,
        pts,
        scale,
        duration,
        runs,
        whole,
    })
}

pub(crate) fn picture(input: &mut (impl Read + Seek), ms: u64) -> io::Result<(u32, u32, usize)> {
    let Source {
        video,
        rotation,
        pts,
        scale,
        duration,
        ..
    } = source(input, true)?;
    let time = u128::from(ms) * u128::from(scale);
    if time >= u128::from(duration) * 1000 {
        return Err(invalid("thumbnail time is past the end"));
    }
    let shown = pts.partition_point(|&p| u128::from(p.max(0) as u64) * 1000 <= time);
    Ok((video, rotation, shown.saturating_sub(1)))
}

pub(crate) fn read(
    input: &mut (impl Read + Seek),
    fps: Option<u32>,
    mute: bool,
) -> io::Result<Timeline> {
    let source = source(input, mute)?;
    let constant = native::constant_delta(&source.runs)
        .and_then(|delta| native::frame_rate(source.scale, delta));
    let placement = match (fps, &constant) {
        // The first release that took uneven times placed them this way.
        (Some(_), _) | (_, Ok(_)) if source.whole => Placement::Next,
        (_, Ok(_)) => Placement::Nearest,
        (_, Err(_)) => Placement::Steady,
    };
    let rate = match (fps, constant) {
        (Some(n @ 1..=120), _) => Rate::from(n),
        (Some(_), _) => return Err(invalid("expected fps=1..120")),
        (None, Ok(rate)) => rate,
        (None, Err(_)) => suggested_rate(&source.runs, source.scale)?,
    };
    let ends = boundaries(&source, rate, placement)?;
    Ok(Timeline {
        video: source.video,
        rate,
        ends,
        rotation: source.rotation,
        audio_count: source.audio_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(pts: &[i64], duration: u64) -> Source {
        Source {
            video: 0,
            rotation: 0,
            audio_count: 0,
            pts: pts.to_vec(),
            scale: 1000,
            duration,
            runs: vec![],
            whole: true,
        }
    }

    #[test]
    fn vfr_display_order() {
        let ends = boundaries(&source(&[0, 40, 120], 200), 25.into(), Placement::Next);
        assert_eq!(ends.unwrap(), [1, 3, 5]);
    }

    #[test]
    fn pictures_outside_the_edit_get_no_frames() {
        // Two pictures before the edit, one after it.
        let ends = boundaries(
            &source(&[-80, -40, 0, 40, 80], 80),
            25.into(),
            Placement::Nearest,
        );
        assert_eq!(ends.unwrap(), [0, 0, 1, 2, 2]);
        // The first visible picture also fills an initial delay.
        let ends = boundaries(&source(&[80, 120], 160), 25.into(), Placement::Nearest);
        assert_eq!(ends.unwrap(), [3, 4]);
    }

    #[test]
    fn uneven_times_keep_one_frame_each() {
        let ends = boundaries(
            &source(&[0, 34, 66, 101], 133),
            30.into(),
            Placement::Steady,
        );
        assert_eq!(ends.unwrap(), [1, 2, 3, 4]);
        // The edit starts and ends between pictures, so times jitter around half a frame.
        let pts = [-50, -16, 16, 51, 83, 116, 151];
        let ends = boundaries(&source(&pts, 133), 30.into(), Placement::Steady);
        assert_eq!(ends.unwrap(), [0, 1, 2, 3, 4, 4, 4]);
    }

    /// `resample` of pictures shown at whole milliseconds, as Matroska stores them. Returns the
    /// numerator of the rate and how many frames each picture lasts.
    fn lengths(times: impl IntoIterator<Item = f64>) -> io::Result<(u32, Vec<u32>)> {
        lengths_until(0, times)
    }
    fn lengths_until(
        until: i64,
        times: impl IntoIterator<Item = f64>,
    ) -> io::Result<(u32, Vec<u32>)> {
        let pts: Vec<_> = times
            .into_iter()
            .map(|ms| ms.round() as i64 * 1_000_000)
            .collect();
        let (rate, ends) = resample(&pts, until)?;
        let starts = [0].into_iter().chain(ends.iter().copied());
        Ok((rate.num, starts.zip(&ends).map(|(a, b)| b - a).collect()))
    }

    #[test]
    fn a_picture_lasts_until_the_next_one() {
        // Pictures 3 and 4 of a 25 fps video are missing, whose first one is shown at 7 ms.
        let at = |i: u32| 7. + f64::from(i) * 40.;
        let gap = lengths((0..8).filter(|i| !matches!(i, 3 | 4)).map(at));
        assert_eq!(gap.unwrap(), (25, vec![1, 1, 3, 1, 1, 1]));
        // Twice as many pictures as the highest rate shows.
        let fast = lengths((0..9).map(|i| f64::from(i) * 4.)).unwrap();
        assert_eq!((fast.0, fast.1.iter().sum()), (120, 5));
        // Sound goes on until 170 ms, which the fifth frame covers.
        let held = lengths_until(170_000_000, [0., 40., 80.]);
        assert_eq!(held.unwrap(), (25, vec![1, 1, 3]));
    }

    #[test]
    fn jitter_neither_drops_nor_repeats_pictures() {
        // After a pause, times are half a frame off the output grid.
        let half = |i: u32| (f64::from(i) + if i < 30 { 0. } else { 0.5 }) * 1000. / 30.;
        let (rate, frames) = lengths((0..3000).map(half)).unwrap();
        assert_eq!((rate, frames.len(), frames.iter().sum()), (30, 3000, 3000));
        // 24.0048 fps gains one picture in 208 seconds.
        let fast = (0..10_000).map(|i| f64::from(i) * 625_000. / 15003.);
        let (rate, frames) = lengths(fast).unwrap();
        assert_eq!((rate, frames.iter().filter(|&&n| n != 1).count()), (24, 2));
    }

    #[test]
    fn rejects_unusable_picture_times() {
        for times in [&[][..], &[0.], &[0., 40., 40.], &[0., 40., 1e9]] {
            assert!(lengths(times.iter().copied()).is_err(), "{times:?}");
        }
        assert!(resample(&[i64::MIN, 0, i64::MAX], 0).is_err());
        assert!(resample(&[0, 40_000_000], i64::MAX).is_err());
    }

    #[test]
    fn suggests_common_rates_from_the_median_step() {
        for (runs, scale, num, den) in [
            (&[(1, 19), (40, 20), (2, 21)][..], 600, 30, 1),
            (&[(20, 3003), (1, 9000)], 90000, 30000, 1001),
            (&[(20, 16), (40, 17)], 1000, 60, 1),
            (&[(40, 33), (20, 34), (9, 500)], 1000, 30, 1),
            (&[(633, 33), (367, 34)], 1000, 30000, 1001),
            (&[(3, 100), (1, 90)], 1000, 10, 1),
            (&[(3, 1)], 1000, 120, 1),
            (&[(3, 9000)], 1000, 1, 1),
        ] {
            assert_eq!(suggested_rate(runs, scale).unwrap(), Rate { num, den });
        }
        assert!(suggested_rate(&[(1, 0)], 1000).is_err());
    }
}
