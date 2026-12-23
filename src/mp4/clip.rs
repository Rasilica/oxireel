use super::{Audio, Rate, invalid};
use std::io;

/// Input timing and sample counts are bounded and checked by native::inspect.
pub(crate) fn clip(audio: Audio, rate: Rate, start: u32, end: u32) -> io::Result<Audio> {
    let boundary = |frame: u32| {
        let ticks = u128::from(frame) * u128::from(rate.den) * u128::from(audio.scale);
        let rounded = (ticks + u128::from(rate.num) / 2) / u128::from(rate.num);
        u64::try_from(rounded + u128::from(audio.priming))
            .map_err(|_| invalid("audio timestamp overflow"))
    };
    let (from, to) = (boundary(start)?, boundary(end)?);
    window(audio, from, to)
}

/// Keep media ticks `from..to`, dropping packets that cannot be heard.
pub(crate) fn window(audio: Audio, from: u64, to: u64) -> io::Result<Audio> {
    let mut edges = Vec::with_capacity(audio.samples.len() + 1);
    edges.push(0u64);
    for &(count, delta) in &audio.runs {
        for _ in 0..count {
            edges.push(edges[edges.len() - 1] + u64::from(delta));
        }
    }
    let count = audio.samples.len();
    if from >= to || from >= edges[count] {
        return Err(invalid("no audio in edit interval"));
    }
    // Keep one preceding AAC packet for the overlap with the first audible packet.
    let first = edges.partition_point(|&t| t <= from).saturating_sub(2);
    let last = edges.partition_point(|&t| t < to).min(count);
    let priming =
        u32::try_from(from - edges[first]).map_err(|_| invalid("audio priming overflow"))?;
    edges[last] = to;
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for pair in edges[first..=last].windows(2) {
        let delta =
            u32::try_from(pair[1] - pair[0]).map_err(|_| invalid("audio duration overflow"))?;
        match runs.last_mut() {
            Some((n, d)) if *d == delta => *n += 1,
            _ => runs.push((1, delta)),
        }
    }
    Ok(Audio {
        samples: audio.samples[first..last].to_vec(),
        priming,
        runs,
        ..audio
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn audio() -> Audio {
        Audio {
            entry: vec![],
            asc: vec![],
            samples: (0..95).map(|i| (i, 1)).collect(),
            runs: vec![(94, 1024), (1, 768)],
            scale: 48000,
            priming: 1024,
        }
    }
    #[test]
    fn cut_keeps_preroll_and_shortens_last_packet() {
        let a = clip(audio(), 25.into(), 10, 30).unwrap();
        assert_eq!(a.samples, (18..58).map(|i| (i, 1)).collect::<Vec<_>>());
        assert_eq!(a.priming, 1792);
        assert_eq!(a.runs, [(39, 1024), (1, 256)]);
    }
    #[test]
    fn cut_fractional_and_tail() {
        let rate = Rate {
            num: 30000,
            den: 1001,
        };
        let a = clip(audio(), rate, 1, 60).unwrap();
        assert_eq!(a.priming, 1602);
        assert_eq!(a.samples[0].0, 1);
        assert_eq!(a.runs, [(93, 1024), (1, 864)]);
        assert!(clip(audio(), rate, 60, 61).is_err());
    }
}
